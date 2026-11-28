// declares its own test-only-ness rather than inheriting it from the
// `#[cfg(test)] mod tests;` line that reaches it: the per-file path of
// `scripts/audit-god-files.sh` (and so the on-save hook) classifies a file
// by that file alone, and without this it reads a sibling test module as
// production code over the ceiling
#![cfg(test)]
// clippy before 1.94 reads the file-level gate and the one on the
// `#[cfg(test)] mod` declaration that reaches this file as the same
// attribute written twice; the file-level one is load-bearing for the
// reason directly above, so the report is answered where it is raised
#![allow(clippy::duplicated_attributes)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::events::UiEvent;
use crate::grid::registry::{GridId, GLOBAL_GRID};
use crate::hl::HlAttr;
use crate::model::{CmdlineState, MouseCapture, OverlayId, OverlayKind};
use crate::msg::{
    BufferHandle, ExitInfo, MouseInput, RegisterType, ReplyToken, ReplyValue, TabpageDestination,
};
use crate::native::ai_event::{
    AiCommand, PermissionOption, PermissionOptionKind, PermissionOutcome,
};
use crate::native::ai_panel::ReviewSync;
use crate::native::ext::Ext;
use crate::native::geometry::OverlayBox;
use crate::native::keys::{Action, Direction};
use crate::native::speculate::{CmdlineSpeculation, SpecStamp};
use crate::native::supervision::{
    ReconnectProgress, SinceStamp, SupervisionChoice, WedgeKind, AUTOMATIC_RECOVERY_ATTEMPTS,
    ENGINE_BUSY_MODAL_THRESHOLD, INTERRUPT_NOTATION, INTERRUPT_REACTION_WINDOW, QUIT_NOTATION,
    RESTART_NOTATION,
};
use crate::update::paste::{NO_TEXT_INPUT_NOTICE, PERMISSION_PASTE_NOTICE};
use std::time::Duration;

/// The banner's two lines for `kind` after `observed_for` of it, as
/// [`visible_texts`] reads them.
fn banner(kind: WedgeKind, observed_for: Duration) -> Vec<String> {
    kind.banner(SinceStamp::new(observed_for)).to_vec()
}

/// Every message line currently on screen, joined per row -- the same
/// selection `view-surface` paints from, so a test asserting on it is
/// asserting on what a user would read.
fn visible_texts(model: &Model) -> Vec<String> {
    model
        .engine
        .messages
        .visible_lines(40)
        .into_iter()
        .map(|spans| spans.into_iter().map(|s| s.text).collect::<String>())
        .collect()
}

fn model() -> Model {
    Model::new()
}

/// A model past its startup window, which is where all but the tests about
/// that window itself belong: a session parks foreign messages until the
/// claimant probe answers or the first key arrives (see
/// `crate::native::toast::StartupHold`), and a test that pushes a
/// `msg_show` without either would be reading the parked set, not the
/// stack.
fn started_model() -> Model {
    let mut model = Model::new();
    let _ = model
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    model
}

/// A model on an 80x24 terminal, so an overlay's share of it resolves to
/// a rect with cells both inside and outside to click on.
fn full_screen_model() -> Model {
    Model::with_term_size(80, 24)
}

/// A real `OverlayKind::Prompt`, built through the same `MsgShow` path
/// production uses. Stands in for "some open overlay" in tests that
/// only exercise the overlay stack's own behavior -- routing,
/// geometry, focus, stacking -- and do not care about prompt
/// semantics: `Prompt` is the only concrete overlay kind there is.
fn some_overlay_kind() -> OverlayKind {
    let mut throwaway = Model::new();
    let _ = update(
        &mut throwaway,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "confirm".into(),
            content: vec![(0, "test".into())],
            replace_last: false,
        }]),
    );
    throwaway
        .pop_focused_overlay()
        .expect("MsgShow opens a Prompt overlay")
        .kind
}

/// Opens a real, live confirm-style Prompt overlay: `learn_cmdline`
/// puts it in `Answer::Choices` and `model.engine.cmdline` is set the
/// same way a real `cmdline_show` would, together the exact end state
/// nvim leaves a `confirm()` dialog in once both halves of its paired
/// `msg_show`/`cmdline_show` batch have arrived (see
/// docs/prompt-overlay-wire-capture.md section 1). `MsgShow` alone
/// leaves `cmdline` at `None`, a state a live dialog is never actually
/// in: the lazy-dismiss check at the top of `Msg::Key` treats a Prompt
/// overlay open with the cmdline closed as already resolved and
/// awaiting its dismissal keystroke, which is correct for that case
/// and wrong to build by construction here. This stays a raw stack
/// push rather than replaying both events through `update`, so that
/// stacking several of these still creates distinct overlays: a
/// second `MsgShow` while one is already open replaces it in place
/// instead of pushing (see the `MsgShow` handler above). Covers rows
/// 6..18 and columns 20..60 of an 80x24 terminal.
fn open_overlay(model: &mut Model) -> OverlayId {
    let cmdline = CmdlineState {
        content: vec![],
        pos: 0,
        firstc: String::new(),
        prompt: "[Y]es, (N)o: ".into(),
        indent: 0,
        level: 1,
    };
    let mut kind = some_overlay_kind();
    let OverlayKind::Prompt(p) = &mut kind else {
        unreachable!("some_overlay_kind always returns OverlayKind::Prompt")
    };
    p.learn_cmdline(&cmdline);
    p.note_shown();
    model.engine.cmdline = Some(cmdline);
    model.push_overlay(OverlayBox::new(50, 50), kind)
}

/// [`open_overlay`]'s free-text counterpart: a prompt whose `cmdline_show`
/// carries no accelerator list, which is the `vim.fn.input()` shape the
/// tree's create and rename prompts arrive in. `inputlist()` is the same
/// wire shape carrying nvim's own fixed instruction, so both are built
/// here, from the one prompt string that tells them apart.
fn open_typed_prompt(model: &mut Model, prompt: &str) -> OverlayId {
    let cmdline = CmdlineState {
        content: vec![],
        pos: 0,
        firstc: String::new(),
        prompt: prompt.into(),
        indent: 0,
        level: 1,
    };
    let mut kind = some_overlay_kind();
    let OverlayKind::Prompt(p) = &mut kind else {
        unreachable!("some_overlay_kind always returns OverlayKind::Prompt")
    };
    p.learn_cmdline(&cmdline);
    p.note_shown();
    model.engine.cmdline = Some(cmdline);
    model.push_overlay(OverlayBox::new(50, 50), kind)
}

fn open_free_text_prompt(model: &mut Model) -> OverlayId {
    open_typed_prompt(model, "New file: ")
}

fn open_inputlist_prompt(model: &mut Model) -> OverlayId {
    open_typed_prompt(
        model,
        "Choose: \nType number and <Enter> (q or empty cancels): ",
    )
}

/// The ids on the stack, bottom first.
fn stack_ids(model: &Model) -> Vec<u64> {
    model.overlays().iter().map(|o| o.id.0).collect()
}

fn mouse(action: &str, row: u16, col: u16) -> Msg {
    Msg::Mouse(MouseInput {
        button: "left".into(),
        action: action.into(),
        modifier: String::new(),
        row,
        col,
    })
}

fn click(row: u16, col: u16) -> Msg {
    mouse("press", row, col)
}

/// A screen resize no spread follows drops the note nvim took of the sizes
/// ahead of it, and the first size nvim lays out drops nothing.
#[test]
fn a_resize_no_spread_follows_forgets_the_note_nvim_took() {
    let mut m = model();
    let resize = |width, height| {
        Msg::Redraw(vec![UiEvent::GridResize {
            grid: 1,
            width,
            height,
        }])
    };
    assert!(update(&mut m, resize(10, 3)).is_empty());
    let effects = update(&mut m, resize(12, 3));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ForgetResize {
                width: 12,
                height: 3
            })]
        ),
        "{effects:?}"
    );
}

#[test]
fn redraw_batch_applies_to_grid_and_sets_dirty_only_on_flush() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 10,
                height: 3,
            },
            UiEvent::GridLine {
                grid: 1,
                row: 0,
                col_start: 0,
                cells: vec![crate::events::GridCell {
                    text: "h".into(),
                    hl_id: 0,
                    repeat: 1,
                }],
            },
        ]),
    );
    assert!(effects.is_empty());
    assert!(!m.dirty, "no Flush yet: must not request paint");
    let effects = update(&mut m, Msg::Redraw(vec![UiEvent::Flush]));
    assert!(effects.is_empty());
    assert!(m.dirty);
    assert_eq!(m.engine.grid().row_text(0).trim_end(), "h");
}

#[test]
fn hl_group_set_records_the_name_to_hl_id_mapping() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::HlGroupSet {
            name: "StatusLine".to_string(),
            hl_id: 41,
        }]),
    );
    assert!(effects.is_empty());
    assert_eq!(m.engine.hl().group("StatusLine"), Some(41));
}

#[test]
fn hl_group_set_overwrites_a_prior_mapping_for_the_same_name() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::HlGroupSet {
            name: "StatusLine".to_string(),
            hl_id: 1,
        }]),
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::HlGroupSet {
            name: "StatusLine".to_string(),
            hl_id: 168,
        }]),
    );
    assert_eq!(m.engine.hl().group("StatusLine"), Some(168));
}

/// The `hl_attr_define` counterpart to the mapping test above: a
/// redefinition that changes exactly one attribute must land, for every
/// attribute a resolved style reads.
///
/// `HlTable::define_attr` drops a redefinition it judges identical to
/// what it already holds, so any field missing from `HlAttr`'s equality
/// turns that field's redefinition into a silent no-op: the stored
/// attributes keep the old value, every cell holding the id keeps
/// painting the old style, and nothing anywhere reports it. A state
/// assertion rather than a clipped-versus-full paint comparison,
/// because those composite both sides from one model and so read the
/// same dropped mutation twice, agreeing with each other about the
/// wrong screen.
#[test]
fn an_hl_attr_redefinition_lands_for_every_field_a_resolved_style_reads() {
    type AttrProbe = fn(&HlAttr) -> bool;
    type StyleProbe = fn(&crate::theme::ResolvedStyle) -> bool;
    const ID: u64 = 7;
    let base = UiEvent::HlAttrDefine {
        id: ID,
        fg: Some(0x111111),
        bg: Some(0x222222),
        bold: false,
        italic: false,
        underline: false,
        reverse: false,
    };
    // each case redefines the baseline with exactly one field moved, so
    // a field dropped from the equality can only be caught by its own
    // case and never masked by another field changing alongside it
    let cases: [(&str, UiEvent, AttrProbe, StyleProbe); 6] = [
        (
            "fg",
            UiEvent::HlAttrDefine {
                id: ID,
                fg: Some(0x999999),
                bg: Some(0x222222),
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            |a| a.fg == Some(0x999999),
            |s| s.fg == Some(0x999999),
        ),
        (
            "bg",
            UiEvent::HlAttrDefine {
                id: ID,
                fg: Some(0x111111),
                bg: Some(0x888888),
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            |a| a.bg == Some(0x888888),
            |s| s.bg == Some(0x888888),
        ),
        (
            "bold",
            UiEvent::HlAttrDefine {
                id: ID,
                fg: Some(0x111111),
                bg: Some(0x222222),
                bold: true,
                italic: false,
                underline: false,
                reverse: false,
            },
            |a| a.bold,
            |s| s.bold,
        ),
        (
            "italic",
            UiEvent::HlAttrDefine {
                id: ID,
                fg: Some(0x111111),
                bg: Some(0x222222),
                bold: false,
                italic: true,
                underline: false,
                reverse: false,
            },
            |a| a.italic,
            |s| s.italic,
        ),
        (
            "underline",
            UiEvent::HlAttrDefine {
                id: ID,
                fg: Some(0x111111),
                bg: Some(0x222222),
                bold: false,
                italic: false,
                underline: true,
                reverse: false,
            },
            |a| a.underline,
            |s| s.underline,
        ),
        (
            "reverse",
            UiEvent::HlAttrDefine {
                id: ID,
                fg: Some(0x111111),
                bg: Some(0x222222),
                bold: false,
                italic: false,
                underline: false,
                reverse: true,
            },
            |a| a.reverse,
            |s| s.reverse,
        ),
    ];

    for (field, redefine, attr_probe, style_probe) in cases {
        let mut m = model();
        let _ = update(&mut m, Msg::Redraw(vec![base.clone()]));
        let style_before = crate::theme::Theme::from_hl(m.engine.hl()).style_for(ID, m.engine.hl());
        // the baseline definition is itself a change, so its damage is
        // drained before the redefinition under test runs
        let _ = m.take_paint_damage();

        let _ = update(&mut m, Msg::Redraw(vec![redefine]));

        let stored = m.engine.hl().attr(ID).expect("the id stays defined");
        assert!(
            attr_probe(&stored),
            "{field}: the redefinition never reached the stored attributes ({stored:?})"
        );
        let style_after = crate::theme::Theme::from_hl(m.engine.hl()).style_for(ID, m.engine.hl());
        assert!(
            style_probe(&style_after),
            "{field}: the redefinition never reached the resolved style ({style_after:?})"
        );
        assert_ne!(
            style_before, style_after,
            "{field}: every field here changes the style cells paint with"
        );
        assert!(
            m.take_paint_damage().full,
            "{field}: a landed redefinition restyles every cell holding the id"
        );
    }
}

#[test]
fn key_in_engine_focus_becomes_rpc_input_effect() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<C-x>".into(),
        }),
    );
    assert!(matches!(
        &effects[..],
        [Effect::Rpc(RpcCall::Input { notation })] if notation == "<C-x>"
    ));
}

/// `vim.notify(msg, vim.log.levels.WARN)` reaches the UI as a plain echo
/// whose one chunk is drawn in `WarningMsg`, so the toast takes the level
/// of the group nvim broadcast for that attr id; ERROR alike, and a chunk
/// in any other attr stays info.
#[test]
fn a_notify_drawn_in_a_warning_or_error_group_takes_that_level() {
    use crate::native::views::NoticeLevel;
    for (attr, level) in [
        (7, NoticeLevel::Warn),
        (9, NoticeLevel::Error),
        (0, NoticeLevel::Info),
        (4, NoticeLevel::Info),
    ] {
        let mut m = started_model();
        let _ = update(
            &mut m,
            Msg::Redraw(vec![
                UiEvent::HlGroupSet {
                    name: "WarningMsg".into(),
                    hl_id: 7,
                },
                UiEvent::HlGroupSet {
                    name: "ErrorMsg".into(),
                    hl_id: 9,
                },
                UiEvent::MsgShow {
                    kind: "echomsg".into(),
                    content: vec![(attr, "careful".into())],
                    replace_last: false,
                },
                UiEvent::Flush,
            ]),
        );
        let boxes = m.engine.messages.visible_toasts_in(8, 40);
        assert_eq!(boxes[0][0][0].role.notice_level(), level, "attr {attr}");
    }
}

#[test]
fn typing_never_takes_a_notice_off_the_stack() {
    // the toast stack's one lifetime is the slot timer (spec 7.1, motion
    // rule 5): a notice queued behind another has not been read yet, so
    // typing past it is not evidence that it was
    let mut m = started_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::MsgShow {
                kind: "echomsg".into(),
                content: vec![(0, "info".into())],
                replace_last: false,
            },
            UiEvent::MsgShow {
                kind: "echomsg".into(),
                content: vec![(0, "queued behind it".into())],
                replace_last: false,
            },
            UiEvent::MsgShow {
                kind: "echoerr".into(),
                content: vec![(0, "boom".into())],
                replace_last: false,
            },
            UiEvent::Flush,
        ]),
    );
    let standing = visible_texts(&m);
    assert_eq!(standing.len(), 3);

    for notation in ["l", "j", "\\", "f", "p"] {
        let _ = update(
            &mut m,
            Msg::Key(Key {
                notation: notation.into(),
            }),
        );
    }
    assert_eq!(
        visible_texts(&m),
        standing,
        "the whole stack outlives ordinary typing, the keys that spell a native verb included"
    );
}

// routing table: focus x input-kind -> effect. Pins the seam native
// overlays build on, using a test-only Focus::Native(OverlayId)
// placeholder in the absence of a real overlay implementation.

#[test]
fn paste_in_engine_focus_becomes_rpc_paste_effect() {
    let mut m = model();
    let effects = update(&mut m, Msg::Paste("hello\nworld".into()));
    assert!(matches!(
        &effects[..],
        [Effect::Rpc(RpcCall::Paste { text })] if text == "hello\nworld"
    ));
}

#[test]
fn mouse_in_engine_focus_becomes_rpc_input_mouse_effect() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::Mouse(MouseInput {
            button: "left".into(),
            action: "press".into(),
            modifier: String::new(),
            row: 5,
            col: 10,
        }),
    );
    assert!(matches!(
        &effects[..],
        [Effect::Rpc(RpcCall::InputMouse {
            button,
            action,
            modifier,
            row: 5,
            col: 10,
            ..
        })] if button == "left" && action == "press" && modifier.is_empty()
    ));
}

#[test]
fn mouse_row_is_offset_by_reserved_chrome_rows_before_reaching_the_engine() {
    use crate::events::{TabEntry, TabHandle};
    let mut m = model();
    // the row is reserved by the attach that carries the surface, so a
    // model nothing told about one leaves it to nvim
    m.attach_surfaces(crate::native::ext::ALL_MULTIGRID.to_vec());
    // opening a second tab reserves one chrome row for the tabline
    // (Model::chrome_rows), so a click on terminal row 3 must land on
    // grid row 2, not grid row 3.
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "a".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "b".into(),
                },
            ],
        }]),
    );
    let effects = update(
        &mut m,
        Msg::Mouse(MouseInput {
            button: "left".into(),
            action: "press".into(),
            modifier: String::new(),
            row: 3,
            col: 0,
        }),
    );
    assert!(matches!(
        &effects[..],
        [Effect::Rpc(RpcCall::InputMouse { row: 2, .. })]
    ));
}

#[test]
fn mouse_click_on_a_reserved_chrome_row_is_dropped_not_forwarded() {
    use crate::events::{TabEntry, TabHandle};
    let mut m = model();
    // the row is reserved by the attach that carries the surface, so a
    // model nothing told about one leaves it to nvim
    m.attach_surfaces(crate::native::ext::ALL_MULTIGRID.to_vec());
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "a".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "b".into(),
                },
            ],
        }]),
    );
    let effects = update(
        &mut m,
        Msg::Mouse(MouseInput {
            button: "left".into(),
            action: "press".into(),
            modifier: String::new(),
            row: 0,
            col: 0,
        }),
    );
    assert!(
        effects.is_empty(),
        "click on the tabline row must not reach the engine grid"
    );
}

/// The layout every mouse-under-multigrid test clicks into: an 80x24
/// screen holding a `:vsplit`, grid 6 on the left, grid 5 to the right of
/// the one separator column the global grid keeps for itself.
fn vsplit_model() -> Model {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            },
            UiEvent::GridResize {
                grid: 6,
                width: 40,
                height: 24,
            },
            UiEvent::GridResize {
                grid: 5,
                width: 39,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 6,
                win: crate::events::WinHandle(1003),
                startrow: 0,
                startcol: 0,
                width: 40,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 5,
                win: crate::events::WinHandle(1002),
                startrow: 0,
                startcol: 41,
                width: 39,
                height: 24,
            },
        ]),
    );
    m
}

/// One line of `text` at the top of `grid`, and the flush that shows it.
fn written(grid: u64, text: &str) -> Vec<UiEvent> {
    vec![
        UiEvent::GridLine {
            grid,
            row: 0,
            col_start: 0,
            cells: vec![crate::events::GridCell {
                text: text.into(),
                hl_id: 0,
                repeat: 1,
            }],
        },
        UiEvent::Flush,
    ]
}

/// What a replacement's attach sends ahead of its first window: the global
/// grid sized and cleared, a window grid sized and not yet placed.
fn replacement_chrome() -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: 1,
            width: 80,
            height: 24,
        },
        UiEvent::GridClear { grid: 1 },
        UiEvent::GridResize {
            grid: 2,
            width: 80,
            height: 23,
        },
        UiEvent::Flush,
    ])
}

/// The text of the first row of `grid` on the screen, as painted.
fn painted_row(m: &Model, grid: u64) -> Option<String> {
    let grid = m.engine.painted_grids().grid(GridId(grid))?;
    Some(grid.row_text(0).trim_end().to_string())
}

#[test]
fn a_restart_paints_the_dead_engines_windows_until_the_replacement_places_one() {
    let mut m = vsplit_model();
    let _ = update(&mut m, Msg::Redraw(written(6, "d")));
    m.engine.forget_overlays();
    assert!(
        !m.engine.grids().has_panes(),
        "the live registry kept a pane"
    );
    assert_eq!(painted_row(&m, 6).as_deref(), Some("d"));
    assert!(m.take_paint_damage().full, "a held frame repaints whole");

    // a failed attempt forgets again, and the frame it holds stays the dead one
    m.engine.forget_overlays();
    let _ = update(&mut m, replacement_chrome());
    assert_eq!(
        painted_row(&m, 6).as_deref(),
        Some("d"),
        "the screen left the dead engine's frame before the replacement \
         placed a window"
    );

    let mut placed = vec![UiEvent::WinPos {
        grid: 2,
        win: crate::events::WinHandle(1000),
        startrow: 0,
        startcol: 0,
        width: 80,
        height: 23,
    }];
    placed.extend(written(2, "f"));
    let _ = update(&mut m, Msg::Redraw(placed));
    assert_eq!(
        painted_row(&m, 6),
        None,
        "a dead window outlived the handback"
    );
    assert_eq!(painted_row(&m, 2).as_deref(), Some("f"));
    assert!(m.take_paint_damage().full, "the handback repaints whole");
}

/// A replacement showing an empty buffer draws no text, and the window it
/// places is its first frame all the same.
#[test]
fn a_replacement_on_an_empty_buffer_takes_the_screen_when_its_window_is_placed() {
    let mut m = vsplit_model();
    let _ = update(&mut m, Msg::Redraw(written(6, "d")));
    m.engine.forget_overlays();
    let _ = update(&mut m, replacement_chrome());
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 23,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(
        painted_row(&m, 6),
        None,
        "the dead frame stayed over the replacement's empty buffer"
    );
}

/// The slots every window on the painted screen stands in, in handle order.
fn painted_slots(m: &Model) -> Vec<(u64, (u16, u16, u16, u16))> {
    m.engine
        .painted_grids()
        .window_layout()
        .into_iter()
        .map(|(win, slot)| (win.0, slot))
        .collect()
}

/// The replacement places the window both engines number 1003 across the
/// whole width, the way an attach draws the file before the config reopens
/// its sidebar. `extra` rides in the same batch.
fn replacement_file_alone(m: &mut Model, extra: Vec<UiEvent>) -> Vec<Effect> {
    let _ = update(m, replacement_chrome());
    let mut batch = vec![UiEvent::WinPos {
        grid: 2,
        win: crate::events::WinHandle(1003),
        startrow: 0,
        startcol: 0,
        width: 80,
        height: 23,
    }];
    batch.extend(extra);
    batch.extend(written(2, "f"));
    update(m, Msg::Redraw(batch))
}

const HELD_SLOTS: [(u64, (u16, u16, u16, u16)); 2] =
    [(1002, (0, 41, 39, 24)), (1003, (0, 0, 40, 24))];

#[test]
fn a_restart_draws_the_replacements_windows_in_the_dead_engines_slots() {
    let mut m = vsplit_model();
    let _ = update(&mut m, Msg::Redraw(written(6, "d")));
    let _ = restart(&mut m);
    let effects = replacement_file_alone(&mut m, Vec::new());
    assert_eq!(
        painted_slots(&m),
        HELD_SLOTS,
        "the screen took the replacement's layout before it settled"
    );
    assert_eq!(
        painted_row(&m, 2).as_deref(),
        Some("f"),
        "the replacement's text waited for its layout"
    );
    assert_eq!(painted_row(&m, 6), None, "a dead window's text stayed");
    let generation = m.surface_conflicts.engine_generation();
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::ScheduleLayoutHold { generation: g, .. } if *g == generation
        )),
        "the held layout has no bound: {effects:?}"
    );
    assert!(m.take_paint_damage().full, "a held layout repaints whole");

    // the config reopens its sidebar in the dead engine's slot
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 4,
                width: 39,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 4,
                win: crate::events::WinHandle(1002),
                startrow: 0,
                startcol: 41,
                width: 39,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1003),
                startrow: 0,
                startcol: 0,
                width: 40,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(
        m.engine.holds_the_screen(),
        "the layout was handed back before the sidebar drew or reported"
    );
    let _ = update(&mut m, Msg::Redraw(written(4, "t")));
    report(&mut m, 1003, "README.md");
    assert!(
        m.engine.holds_the_screen(),
        "the layout was handed back before the sidebar reported"
    );
    report(&mut m, 1002, "NvimTree_1");
    assert!(
        !m.engine.holds_the_screen(),
        "the layout stayed held after the replacement filled its slots"
    );
    assert_eq!(painted_slots(&m), HELD_SLOTS);
}

/// Across a restart each tile keeps the title, segments and rows it last
/// showed until the replacement reports and draws its own: through the held
/// frame, then the held layout, where the sidebar's slot shows the dead
/// engine's cells in the dead engine's colours.
#[test]
fn a_restart_keeps_each_tiles_title_and_rows_until_the_replacement_reports_its_own() {
    let title = |m: &Model, win: u64| {
        m.painted_status(crate::events::WinHandle(win))
            .map(|s| (s.name.clone(), s.modified))
    };
    let mut m = vsplit_model();
    let mut tree = vec![UiEvent::HlAttrDefine {
        id: 7,
        fg: Some(0x00aa00),
        bg: None,
        bold: true,
        italic: false,
        underline: false,
        reverse: false,
    }];
    tree.push(UiEvent::GridLine {
        grid: 5,
        row: 0,
        col_start: 0,
        cells: vec![crate::events::GridCell {
            text: "tree".into(),
            hl_id: 7,
            repeat: 1,
        }],
    });
    tree.extend(written(6, "d"));
    let _ = update(&mut m, Msg::Redraw(tree));
    let _ = update(
        &mut m,
        Msg::WindowStatus {
            win: crate::events::WinHandle(1003),
            status: crate::model::WindowStatus {
                name: "README.md".into(),
                modified: true,
                ..crate::model::WindowStatus::default()
            },
        },
    );
    report(&mut m, 1002, "NvimTree_1");
    let _ = restart(&mut m);
    assert_eq!(
        title(&m, 1003),
        Some(("README.md".into(), true)),
        "the held frame's file tile lost its title"
    );
    assert_eq!(
        title(&m, 1002),
        Some(("NvimTree_1".into(), false)),
        "the held frame's sidebar lost its title"
    );

    // the replacement's first window, drawn in the dead engine's slots, and
    // the replacement's own meaning for the id the dead sidebar's cells use
    let _ = replacement_file_alone(
        &mut m,
        vec![
            UiEvent::HlAttrDefine {
                id: 7,
                fg: Some(0xaa0000),
                bg: None,
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::GridLine {
                grid: 2,
                row: 1,
                col_start: 0,
                cells: vec![crate::events::GridCell {
                    text: "x".into(),
                    hl_id: 7,
                    repeat: 1,
                }],
            },
        ],
    );
    assert_eq!(painted_slots(&m), HELD_SLOTS);
    let file_cell = m
        .engine
        .painted_grids()
        .grid(GridId(2))
        .and_then(|grid| grid.cell(1, 0))
        .map(|cell| m.engine.painted_hl().attr(cell.hl_id).and_then(|a| a.fg));
    assert_eq!(
        file_cell,
        Some(Some(0xaa0000)),
        "the replacement's cells took the dead engine's colours"
    );
    assert_eq!(
        title(&m, 1003),
        Some(("README.md".into(), true)),
        "the file tile lost its title before the replacement reported it"
    );
    assert_eq!(
        title(&m, 1002),
        Some(("NvimTree_1".into(), false)),
        "the sidebar's stand-in lost its title"
    );
    let stand_in = |m: &Model| {
        let grids = m.engine.painted_grids();
        let grid = grids.window_grid(crate::events::WinHandle(1002))?;
        let cell = grid.cell(0, 0)?;
        Some((
            grid.row_text(0).trim_end().to_string(),
            m.engine.painted_hl().attr(cell.hl_id).and_then(|a| a.fg),
        ))
    };
    assert_eq!(
        stand_in(&m),
        Some(("tree".into(), Some(0x00aa00))),
        "the sidebar's slot lost the rows it showed"
    );

    // the replacement's report replaces the file tile's title
    report(&mut m, 1003, "README.md");
    assert_eq!(title(&m, 1003), Some(("README.md".into(), false)));

    // the config reopens its sidebar, which draws nothing at first
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 4,
                width: 39,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 4,
                win: crate::events::WinHandle(1002),
                startrow: 0,
                startcol: 41,
                width: 39,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(
        m.engine.holds_the_screen(),
        "the blank sidebar took the slot"
    );
    assert_eq!(
        stand_in(&m),
        Some(("tree".into(), Some(0x00aa00))),
        "the reopened sidebar showed blank rows before it drew"
    );
    assert_eq!(
        title(&m, 1002),
        Some(("NvimTree_1".into(), false)),
        "the reopened sidebar lost its title before it reported"
    );

    // its report replaces the title, and the rows wait for its text
    report(&mut m, 1002, "NvimTree_2");
    assert_eq!(title(&m, 1002), Some(("NvimTree_2".into(), false)));
    assert_eq!(
        stand_in(&m),
        Some(("tree".into(), Some(0x00aa00))),
        "the reported sidebar showed blank rows before it drew"
    );

    let _ = update(&mut m, Msg::Redraw(written(4, "t")));
    assert!(
        !m.engine.holds_the_screen(),
        "the layout stayed held after every window drew and reported"
    );
    assert_eq!(title(&m, 1003), Some(("README.md".into(), false)));
    assert_eq!(title(&m, 1002), Some(("NvimTree_2".into(), false)));
    assert_eq!(painted_row(&m, 4).as_deref(), Some("t"));
}

/// The replacement reports `win` showing a buffer named `name`.
fn report(m: &mut Model, win: u64, name: &str) {
    let _ = update(
        m,
        Msg::WindowStatus {
            win: crate::events::WinHandle(win),
            status: crate::model::WindowStatus {
                name: name.into(),
                ..crate::model::WindowStatus::default()
            },
        },
    );
}

/// A theme change that lands between flushes while a restart holds the
/// layout reaches the table the screen is painted with, and the dead
/// engine's colours stay in it.
#[test]
fn a_theme_change_during_a_held_layout_repaints_from_the_current_table() {
    let mut m = vsplit_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::HlAttrDefine {
            id: 7,
            fg: Some(0x00aa00),
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        }]),
    );
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    assert!(m.engine.holds_the_screen(), "the layout was not held");
    let dead = |m: &Model| m.engine.painted_hl().attr(7 + (1 << 32)).and_then(|a| a.fg);
    assert_eq!(dead(&m), Some(0x00aa00));

    let generation = m.engine.hl().probe_generation();
    let _ = update(
        &mut m,
        Msg::HlProbeReply {
            generation,
            fg: Some(0xf8f8f2),
            bg: Some(0x282a36),
        },
    );
    assert_eq!(
        m.engine.painted_hl().confirmed(),
        Some(crate::hl::ProbedDefaults {
            generation,
            fg: Some(0xf8f8f2),
            bg: Some(0x282a36),
        }),
        "the held layout painted the unconfirmed defaults"
    );

    m.engine.confirm_probe(
        Some(0x111111),
        Some(0x222222),
        crate::hl::LevelColors::default(),
    );
    m.engine.set_accent_token(Some(0x333333));
    assert_eq!(
        m.engine.painted_hl().accent(),
        crate::hl::AccentInputs {
            token: Some(0x333333),
            function_fg: Some(0x111111),
            statement_fg: Some(0x222222),
        },
        "the held layout painted the old accent"
    );

    let mut seeded = crate::hl::HlTable::new();
    seeded.define_attr(
        3,
        crate::hl::HlAttr {
            fg: Some(0x444444),
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        },
    );
    m.engine.replace_hl(seeded);
    assert_eq!(
        m.engine.painted_hl().attr(3).and_then(|a| a.fg),
        Some(0x444444),
        "the held layout painted the table it replaced"
    );
    assert_eq!(dead(&m), Some(0x00aa00), "the dead engine's colours left");
    assert!(m.engine.holds_the_screen());
}

/// A flush during a held layout keeps the held table while the live one
/// has not moved, and rebuilds it once a highlight lands.
///
/// Disconfirm: rebuilding the held table on every flush drops the marker
/// at the first flush.
#[test]
fn a_held_layout_copies_the_highlight_table_only_when_it_moved() {
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    assert!(m.engine.holds_the_screen(), "the layout was not held");
    let attr = |fg| crate::hl::HlAttr {
        fg: Some(fg),
        bg: None,
        bold: false,
        italic: false,
        underline: false,
        reverse: false,
    };
    m.engine
        .held_hl_mut()
        .expect("a held layout has a table")
        .define_attr(99, attr(0x123456));
    let marker = |m: &Model| m.engine.painted_hl().attr(99).and_then(|a| a.fg);

    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::Flush]));
    assert!(m.engine.holds_the_screen());
    assert_eq!(
        marker(&m),
        Some(0x123456),
        "a flush that moved no highlight copied the table"
    );

    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::HlAttrDefine {
                id: 8,
                fg: Some(0x654321),
                bg: None,
                bold: false,
                italic: false,
                underline: false,
                reverse: false,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(m.engine.holds_the_screen());
    assert_eq!(
        m.engine.painted_hl().attr(8).and_then(|a| a.fg),
        Some(0x654321),
        "the held layout missed a highlight defined during the hold"
    );
    assert_eq!(marker(&m), None, "the moved table was not rebuilt");
}

/// A flush during a held layout copies the replacement's new cells into
/// the grids already drawn in the held slots, each in its own buffer.
///
/// Disconfirm: replacing the drawn registry with a fresh copy of the live
/// one on each flush moves every buffer at the first flush.
#[test]
fn a_held_layout_is_relaid_in_the_buffers_it_already_drew() {
    use crate::events::WinHandle;
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    assert!(m.engine.holds_the_screen(), "the layout was not held");
    let buffers = |m: &Model| -> Vec<Option<*const crate::grid::Cell>> {
        painted_slots(m)
            .iter()
            .map(|(win, _)| {
                m.engine
                    .painted_grids()
                    .window_grid(WinHandle(*win))
                    .map(crate::grid::Grid::buffer)
            })
            .collect()
    };
    let before = buffers(&m);
    assert_eq!(before.len(), 2, "both held slots are drawn");

    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::Flush]));
    assert!(m.engine.holds_the_screen());
    assert_eq!(buffers(&m), before, "a flush replaced the drawn grids");

    let _ = update(&mut m, Msg::Redraw(written(2, "g")));
    assert!(m.engine.holds_the_screen());
    assert_eq!(
        buffers(&m),
        before,
        "a changed grid was drawn in a new buffer"
    );
    let file = m
        .engine
        .painted_grids()
        .window_grid(WinHandle(1003))
        .map(|grid| grid.row_text(0));
    assert!(
        file.is_some_and(|row| row.starts_with('g')),
        "the held layout missed the replacement's new cells"
    );
}

/// The allocations one flush makes while a restart holds the layout: a
/// flush that changed nothing, one that copies a grid, and the one that
/// hands the layout back. The counts are exact, so a flush that starts
/// allocating per cell or per window fails here with the number it made.
///
/// Disconfirm: a derived `Clone` for `Cell` counts one more allocation on
/// the copying flush for every cell of the copied grid.
#[test]
fn a_held_layout_flush_allocates_a_fixed_count() {
    use crate::events::{GridCell, WinHandle};
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::Flush]));
    assert!(m.engine.holds_the_screen(), "the layout was not held");
    let flush = |m: &mut Model| {
        crate::ALLOCATOR.reset();
        let _ = m.settle_held(true);
        crate::ALLOCATOR.count()
    };

    assert_eq!(
        flush(&mut m),
        3,
        "a flush that changed no cell: live layout, relay windows, drawn slots"
    );

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridLine {
            grid: 2,
            row: 0,
            col_start: 0,
            cells: vec![GridCell {
                text: "g".into(),
                hl_id: 0,
                repeat: 1,
            }],
        }]),
    );
    assert_eq!(
        flush(&mut m),
        3,
        "a flush that copies one grid: live layout, relay windows, drawn slots"
    );
    assert_eq!(
        m.engine
            .painted_grids()
            .window_grid(WinHandle(1003))
            .map(|grid| grid.row_text(0).starts_with('g')),
        Some(true),
        "the copying flush left the held grid as it was"
    );

    report(&mut m, 1002, "NvimTree_1");
    report(&mut m, 1003, "README.md");
    let mut back = vec![
        UiEvent::GridResize {
            grid: 4,
            width: 30,
            height: 24,
        },
        UiEvent::WinPos {
            grid: 4,
            win: WinHandle(1002),
            startrow: 0,
            startcol: 50,
            width: 30,
            height: 24,
        },
    ];
    back.extend(written(4, "t"));
    back.pop();
    let _ = update(&mut m, Msg::Redraw(back));
    assert!(m.engine.holds_the_screen());
    assert_eq!(
        flush(&mut m),
        2,
        "the flush that hands the layout back: live layout, relay windows"
    );
    assert!(!m.engine.holds_the_screen());
}

/// The bound hands the screen to a replacement that never reopens the
/// dead engine's sidebar, and an expiry the dead engine armed does not.
#[test]
fn a_held_layout_is_handed_back_when_its_bound_runs_out() {
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let dead = m.surface_conflicts.engine_generation();
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    let _ = update(&mut m, Msg::LayoutHoldExpired { generation: dead });
    assert!(
        m.engine.holds_the_screen(),
        "a dead engine's bound released the replacement's layout"
    );
    let live = m.surface_conflicts.engine_generation();
    let _ = update(&mut m, Msg::LayoutHoldExpired { generation: live });
    assert_eq!(
        painted_slots(&m),
        [(1003, (0, 0, 80, 23))],
        "the bound left the dead layout on screen"
    );
}

/// A window the dead layout has no slot for means the replacement's screen
/// is no longer the one held, so it is shown as it is.
#[test]
fn a_replacement_window_outside_the_held_slots_hands_the_screen_back() {
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let effects = replacement_file_alone(
        &mut m,
        vec![
            UiEvent::GridResize {
                grid: 3,
                width: 20,
                height: 5,
            },
            UiEvent::WinPos {
                grid: 3,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 0,
                width: 20,
                height: 5,
            },
        ],
    );
    assert!(
        !m.engine.holds_the_screen(),
        "a window outside the held slots left the dead layout on screen"
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::ScheduleLayoutHold { .. })),
        "a bound was armed for a hold that never began: {effects:?}"
    );
}

/// A press on the held layout reaches the window painted under it, in the
/// coordinates it is painted at; a press on a slot no live window fills
/// reaches nothing, and neither does one on the held dead frame, whose grid
/// ids can name the replacement's grids.
#[test]
fn a_press_during_a_restart_reaches_only_the_window_painted_under_it() {
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 6,
                width: 80,
                height: 23,
            },
            UiEvent::Flush,
        ]),
    );
    let effects = update(&mut m, click(3, 10));
    assert!(
        effects.is_empty(),
        "a press on the held dead frame reached the replacement: {effects:?}"
    );

    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    let effects = update(&mut m, click(3, 10));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::InputMouse {
                grid: GridId(2),
                row: 3,
                col: 10,
                ..
            })]
        ),
        "a press on the held file tile missed its window: {effects:?}"
    );
    let effects = update(&mut m, click(3, 50));
    assert!(
        effects.is_empty(),
        "a press on the tree's stand-in reached the engine: {effects:?}"
    );

    // the file held right of the tree, where the live one starts at 0
    let mut m = split_model([(6, 1003, 41, 39), (5, 1002, 0, 40)]);
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    let effects = update(&mut m, click(3, 50));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::InputMouse {
                grid: GridId(2),
                row: 3,
                col: 9,
                ..
            })]
        ),
        "a press on the held file tile missed the text painted there: \
         {effects:?}"
    );
}

/// An 80x24 screen holding two windows, each given as grid, handle, first
/// column and width.
fn split_model(windows: [(u64, u64, u64, u64); 2]) -> Model {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let mut batch = Vec::new();
    for (grid, win, col, width) in windows {
        batch.push(UiEvent::GridResize {
            grid,
            width,
            height: 24,
        });
        batch.push(UiEvent::WinPos {
            grid,
            win: crate::events::WinHandle(win),
            startrow: 0,
            startcol: col,
            width,
            height: 24,
        });
    }
    batch.push(UiEvent::Flush);
    let _ = update(&mut m, Msg::Redraw(batch));
    m
}

/// A resize moves the replacement's windows to the new size, which the
/// dead engine's slots no longer fit.
#[test]
fn a_resize_hands_a_held_layout_back() {
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    assert!(m.engine.holds_the_screen());
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 100,
            height: 30,
        },
    );
    assert!(
        !m.engine.holds_the_screen(),
        "a resize left the dead engine's slots on screen"
    );
}

/// The dead engine's file window was not the one a fresh engine numbers
/// first, so the replacement's file finds its slot by the buffer it shows,
/// and the dead frame stays up until that buffer is reported.
#[test]
fn a_replacement_window_numbered_differently_takes_the_slot_of_its_buffer() {
    let status = |name: &str| crate::model::WindowStatus {
        name: name.into(),
        ..crate::model::WindowStatus::default()
    };
    let mut m = split_model([(6, 1004, 0, 40), (5, 1002, 41, 39)]);
    for (win, name) in [(1004, "README.md"), (1002, "NvimTree_1")] {
        let _ = update(
            &mut m,
            Msg::WindowStatus {
                win: crate::events::WinHandle(win),
                status: status(name),
            },
        );
    }
    let _ = restart(&mut m);
    let _ = update(&mut m, replacement_chrome());
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 23,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(
        m.engine.holds_the_frame(),
        "the dead frame went before the replacement's file was named"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ScheduleLayoutHold { .. })),
        "the first window armed no bound: {effects:?}"
    );
    // a batch nvim has not flushed yet leaves the report for its flush
    let mut unflushed = written(2, "f");
    unflushed.pop();
    let _ = update(&mut m, Msg::Redraw(unflushed));
    let _ = update(
        &mut m,
        Msg::WindowStatus {
            win: crate::events::WinHandle(1000),
            status: status("README.md"),
        },
    );
    assert!(
        m.engine.holds_the_frame(),
        "a report settled the hold on a half-applied batch"
    );
    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::Flush]));
    assert_eq!(
        painted_slots(&m),
        [(1000, (0, 0, 40, 24)), (1002, (0, 41, 39, 24))],
        "the replacement's file missed its buffer's slot"
    );
}

/// Text on a multigrid replacement's global grid is no window put up, and
/// the dead frame stays over it.
#[test]
fn a_replacements_global_grid_text_keeps_the_dead_frame() {
    let mut m = vsplit_model();
    let _ = update(&mut m, Msg::Redraw(written(6, "d")));
    let _ = restart(&mut m);
    let mut global = vec![
        UiEvent::GridResize {
            grid: 1,
            width: 80,
            height: 24,
        },
        UiEvent::GridClear { grid: 1 },
    ];
    global.extend(written(1, "g"));
    let _ = update(&mut m, Msg::Redraw(global));
    assert_eq!(
        painted_row(&m, 6).as_deref(),
        Some("d"),
        "the global grid's text replaced the dead frame with empty slots"
    );
}

/// Every held window back, at a size other than the held one, drawn and
/// reported, is the replacement's layout settled: holding it longer delays
/// the same change.
#[test]
fn a_held_layout_is_handed_back_once_every_slot_is_filled() {
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    report(&mut m, 1002, "NvimTree_1");
    report(&mut m, 1003, "README.md");
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 4,
                width: 30,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 4,
                win: crate::events::WinHandle(1002),
                startrow: 0,
                startcol: 50,
                width: 30,
                height: 24,
            },
        ]),
    );
    let _ = update(&mut m, Msg::Redraw(written(4, "t")));
    assert!(
        !m.engine.holds_the_screen(),
        "every held window came back and the dead slots stayed"
    );
}

/// A restart while the layout is held keeps holding the dead engine's
/// slots, and the first replacement's bound leaves the second one's hold.
#[test]
fn a_second_restart_during_the_held_layout_holds_the_same_slots() {
    let mut m = vsplit_model();
    let _ = restart(&mut m);
    let first = m.surface_conflicts.engine_generation();
    let _ = replacement_file_alone(&mut m, Vec::new());
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    assert_eq!(
        painted_slots(&m),
        HELD_SLOTS,
        "the second restart held the first replacement's layout"
    );
    let _ = update(&mut m, Msg::LayoutHoldExpired { generation: first });
    assert_eq!(
        painted_slots(&m),
        HELD_SLOTS,
        "the first replacement's bound released the second one's hold"
    );
}

/// A gesture pressed on the dead engine's window ends at the restart, and
/// neither its drag nor a press on the held frame reaches the replacement.
#[test]
fn a_gesture_begun_before_a_restart_reaches_nothing_after_it() {
    let mut m = vsplit_model();
    let _ = update(&mut m, click(3, 10));
    assert_eq!(m.mouse_capture(), Some(MouseCapture::Engine(GridId(6))));
    let _ = restart(&mut m);
    assert_eq!(
        m.mouse_capture(),
        None,
        "a gesture captured on the dead engine outlived the restart"
    );
    for action in ["drag", "release", "press"] {
        let effects = update(&mut m, mouse(action, 3, 10));
        assert!(
            effects.is_empty(),
            "a {action} on the held dead frame reached the replacement: \
             {effects:?}"
        );
    }
    assert_eq!(
        m.mouse_capture(),
        None,
        "a press on the held dead frame claimed a gesture"
    );
}

/// A status for a hidden dead window names nothing in the replacement,
/// which numbers its own windows with the same handles.
#[test]
fn a_dead_windows_status_does_not_name_the_replacements_window() {
    let status = |name: &str| crate::model::WindowStatus {
        name: name.into(),
        ..crate::model::WindowStatus::default()
    };
    let mut m = split_model([(6, 1004, 0, 40), (5, 1002, 41, 39)]);
    for (win, name) in [
        (1004, "README.md"),
        (1002, "NvimTree_1"),
        (1000, "other.rs"),
    ] {
        let _ = update(
            &mut m,
            Msg::WindowStatus {
                win: crate::events::WinHandle(win),
                status: status(name),
            },
        );
    }
    let _ = restart(&mut m);
    let _ = update(&mut m, replacement_chrome());
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 23,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(
        m.engine.holds_the_frame(),
        "a dead window's status ended the wait for the replacement's"
    );
}

/// A second restart while the layout is held keeps the buffer each
/// stand-in showed, so the tree the next replacement opens under a new
/// handle still finds its slot.
#[test]
fn a_second_restart_keeps_the_names_of_the_held_slots() {
    let status = |name: &str| crate::model::WindowStatus {
        name: name.into(),
        ..crate::model::WindowStatus::default()
    };
    let mut m = vsplit_model();
    for (win, name) in [(1003, "README.md"), (1002, "NvimTree_1")] {
        let _ = update(
            &mut m,
            Msg::WindowStatus {
                win: crate::events::WinHandle(win),
                status: status(name),
            },
        );
    }
    let _ = restart(&mut m);
    let _ = replacement_file_alone(&mut m, Vec::new());
    let _ = restart(&mut m);
    let _ = update(&mut m, replacement_chrome());
    let _ = update(
        &mut m,
        Msg::WindowStatus {
            win: crate::events::WinHandle(1001),
            status: status("NvimTree_1"),
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 4,
                width: 20,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 4,
                win: crate::events::WinHandle(1001),
                startrow: 0,
                startcol: 60,
                width: 20,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(
        painted_slots(&m),
        [(1001, (0, 41, 39, 24)), (1003, (0, 0, 40, 24))],
        "the tree reopened under a new handle missed its held slot"
    );
}

/// A window that fills a held slot by handle coincidence, then dies again
/// before ever reporting its own status, still lets the next replacement
/// find that slot by name.
#[test]
fn a_slot_filled_before_its_report_keeps_its_name_past_a_second_restart() {
    let status = |name: &str| crate::model::WindowStatus {
        name: name.into(),
        ..crate::model::WindowStatus::default()
    };
    let mut m = vsplit_model();
    for (win, name) in [(1003, "README.md"), (1002, "NvimTree_1")] {
        let _ = update(
            &mut m,
            Msg::WindowStatus {
                win: crate::events::WinHandle(win),
                status: status(name),
            },
        );
    }
    let _ = restart(&mut m);
    // the first replacement's file lands on the dead file's own handle,
    // and dies again before it ever reports its own status
    let _ = replacement_file_alone(&mut m, Vec::new());
    let _ = restart(&mut m);
    let _ = update(&mut m, replacement_chrome());
    let _ = update(
        &mut m,
        Msg::WindowStatus {
            win: crate::events::WinHandle(1004),
            status: status("README.md"),
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1004),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 23,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(
        painted_slots(&m),
        [(1002, (0, 41, 39, 24)), (1004, (0, 0, 40, 24))],
        "the replacement's file missed the slot its handle once filled"
    );
}

/// A window's own status report replaces the name it was carried into a
/// held slot with, so a later window matches on what it last reported,
/// the only name from a generation it actually showed.
#[test]
fn a_windows_own_report_supersedes_the_name_it_was_carried_with() {
    let status = |name: &str| crate::model::WindowStatus {
        name: name.into(),
        ..crate::model::WindowStatus::default()
    };
    let mut m = vsplit_model();
    for (win, name) in [(1003, "README.md"), (1002, "NvimTree_1")] {
        let _ = update(
            &mut m,
            Msg::WindowStatus {
                win: crate::events::WinHandle(win),
                status: status(name),
            },
        );
    }
    let _ = restart(&mut m);
    // the first replacement lands on the dead file's own handle, shows a
    // different buffer, and reports that before it dies again
    let _ = replacement_file_alone(&mut m, Vec::new());
    let _ = update(
        &mut m,
        Msg::WindowStatus {
            win: crate::events::WinHandle(1003),
            status: status("notes.md"),
        },
    );
    let _ = restart(&mut m);
    let _ = update(&mut m, replacement_chrome());
    // the next replacement's file lands under a new handle and reports
    // the name 1003's own window actually last held
    let _ = update(
        &mut m,
        Msg::WindowStatus {
            win: crate::events::WinHandle(1004),
            status: status("notes.md"),
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1004),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 23,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(
        painted_slots(&m),
        [(1002, (0, 41, 39, 24)), (1004, (0, 0, 40, 24))],
        "the window's own report should have replaced the carried name"
    );
}

#[test]
fn a_single_grid_restart_paints_the_dead_engines_text_until_the_replacement_draws() {
    let mut m = Model::with_term_size(80, 24);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridResize {
            grid: 1,
            width: 80,
            height: 24,
        }]),
    );
    let _ = update(&mut m, Msg::Redraw(written(1, "d")));
    m.engine.forget_overlays();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridClear { grid: 1 }, UiEvent::Flush]),
    );
    assert_eq!(
        painted_row(&m, 1).as_deref(),
        Some("d"),
        "the replacement's cleared grid reached the screen"
    );
    let _ = update(&mut m, Msg::Redraw(written(1, "f")));
    assert_eq!(painted_row(&m, 1).as_deref(), Some("f"));
}

/// A toast standing through a restart is placed against the frame on
/// screen: the held windows and cursor, where the replacement has none.
/// Tiles fit the column inside the tile in its corner, so a column placed
/// against the replacement's empty registry comes out wider.
#[test]
fn a_held_frame_keeps_the_notice_column_it_was_placed_in() {
    let mut m = vsplit_model();
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, false);
    let _ = update(&mut m, Msg::Redraw(written(6, "d")));
    let placed = m.notice_column();
    m.engine.forget_overlays();
    let _ = update(&mut m, replacement_chrome());
    assert_eq!(
        m.notice_column(),
        placed,
        "the notice column moved to the replacement's empty registry"
    );
}

/// A tree toggled while a restart holds the screen moves the held tile's
/// text beside it, the replacement's window in that slot asks nvim for the
/// part the tree leaves, and closing the tree over the held layout puts the
/// text back at the slot's origin.
#[test]
fn a_tree_toggled_during_a_restart_moves_the_held_tiles_text() {
    use crate::model::{Look, Panes};
    use crate::native::geometry::{Anchor, SurfaceLayout, SurfacePlacement};
    let look = Look::new(Panes::Tiles, true);
    let mut scene =
        crate::model::notice::tests::scene((160, 40), look, &[], 2).expect("two tiles fit");
    let m = &mut scene.model;
    m.surfaces.set_layout(
        NativeSurface::Tree,
        SurfaceLayout::new(SurfacePlacement::Overlay, Anchor::Left, 30),
    );
    let dead = GridId(scene.tiles[0]);
    let (row, col, width, height) = scene.slots[0];
    let full_origin = m.engine.grids().pane_origin(dead).expect("placed").1;
    let toggle = |m: &mut Model| {
        update(
            m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "tree".to_string(),
                verb: "toggle".to_string(),
            },
        )
    };

    let _ = restart(m);
    assert!(m.engine.holds_the_frame(), "the restart holds the frame");
    let _ = toggle(m);
    let open = m.overlays().last().expect("the tree is open");
    let dock = m
        .overlay_gutter(open)
        .expect("a gapped float has a gutter")
        .col
        - m.look.grid_offset();
    let ring = 1;
    assert_eq!(
        m.engine
            .painted_grids()
            .pane_origin(dead)
            .map(|(_, col)| col),
        Some(dock + 1 + ring),
        "the held frame paints the tile's text under the tree"
    );
    assert_eq!(
        m.engine.grids().docks(),
        m.engine.painted_grids().docks(),
        "the live and the held registry disagree on the docks"
    );

    let fresh = 7;
    let (target_w, target_h) = m.grid_target();
    let effects = update(
        m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: u64::from(target_w),
                height: u64::from(target_h),
            },
            UiEvent::GridClear { grid: 1 },
            UiEvent::GridResize {
                grid: fresh,
                width: u64::from(width - 2 * ring),
                height: u64::from(height - 2 * ring),
            },
            UiEvent::WinPos {
                grid: fresh,
                win: crate::events::WinHandle(1000 + scene.tiles[0]),
                startrow: u64::from(row),
                startcol: u64::from(col),
                width: u64::from(width),
                height: u64::from(height),
            },
            UiEvent::Flush,
        ]),
    );
    assert!(
        m.engine.holds_the_screen() && !m.engine.holds_the_frame(),
        "the replacement's window left the held layout"
    );
    let shown_width = col + width - dock - 1;
    let requests: Vec<(u16, u16)> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::TryResizeGrid {
                grid,
                width,
                height,
            }) if *grid == GridId(fresh) => Some((*width, *height)),
            _ => None,
        })
        .collect();
    assert_eq!(
        requests,
        vec![(shown_width - 2 * ring, height - 2 * ring)],
        "the replacement's window asks for the part the tree leaves"
    );

    let _ = toggle(m);
    assert!(m.overlays().is_empty(), "the tree is closed");
    assert!(
        m.engine.holds_the_screen() && !m.engine.holds_the_frame(),
        "closing the tree left the held layout"
    );
    for (registry, which) in [
        (m.engine.painted_grids(), "held layout"),
        (m.engine.grids(), "live registry"),
    ] {
        assert_eq!(
            registry.pane_origin(GridId(fresh)).map(|(_, col)| col),
            Some(full_origin),
            "the {which} keeps the text beside the closed tree"
        );
    }
}

/// The held cells carry the dead engine's highlight ids, which the
/// replacement's first batch redefines.
#[test]
fn a_held_frame_keeps_the_dead_engines_colours_until_the_handback() {
    let define = |fg| UiEvent::HlAttrDefine {
        id: 7,
        fg: Some(fg),
        bg: None,
        bold: false,
        italic: false,
        underline: false,
        reverse: false,
    };
    let mut m = vsplit_model();
    let _ = update(&mut m, Msg::Redraw(vec![define(0x11), UiEvent::Flush]));
    m.engine.forget_overlays();
    let _ = update(&mut m, Msg::Redraw(vec![define(0x22), UiEvent::Flush]));
    let fg = |m: &Model| m.engine.painted_hl().attr(7).and_then(|attr| attr.fg);
    assert_eq!(fg(&m), Some(0x11), "the held frame took the new colours");

    let mut placed = vec![UiEvent::WinPos {
        grid: 2,
        win: crate::events::WinHandle(1000),
        startrow: 0,
        startcol: 0,
        width: 80,
        height: 23,
    }];
    placed.extend(written(2, "f"));
    let _ = update(&mut m, replacement_chrome());
    let _ = update(&mut m, Msg::Redraw(placed));
    assert_eq!(fg(&m), Some(0x22), "the handback kept the dead colours");
}

#[test]
fn a_click_in_the_right_split_names_that_grid() {
    let mut m = vsplit_model();
    let effects = update(&mut m, click(3, 41));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::InputMouse {
                grid: GridId(5),
                ..
            })]
        ),
        "a click one column right of the separator must name the right \
         window's grid: {effects:?}"
    );
}

#[test]
fn coordinates_are_relative_to_the_grid_not_the_screen() {
    let mut m = vsplit_model();
    let effects = update(&mut m, click(3, 41));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::InputMouse { row: 3, col: 0, .. })]
        ),
        "the right window's first text column is column 0 of its own grid, \
         not column 41 of the screen: {effects:?}"
    );
}

#[test]
fn a_click_on_a_separator_reaches_no_engine_window() {
    let mut m = vsplit_model();
    let effects = update(&mut m, click(3, 40));
    assert!(
        effects.is_empty(),
        "the separator column is view's own chrome, and nvim has no window \
         under it: {effects:?}"
    );
}

/// The `SetWindowSize` widths `effects` carry, in order.
fn window_widths(effects: &[Effect]) -> Vec<(u64, Option<u16>, Option<u16>)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(
                RpcCall::SetWindowSize {
                    win, width, height, ..
                }
                | RpcCall::SpreadWindowSize {
                    win, width, height, ..
                },
            ) => Some((*win, *width, *height)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_separator_drag_resizes_the_left_window_once_per_cell_moved() {
    let mut m = vsplit_model();
    assert!(
        update(&mut m, click(3, 40)).is_empty(),
        "a press moves nothing"
    );
    assert!(
        matches!(m.mouse_capture(), Some(MouseCapture::Border(_))),
        "the press on the separator grips it: {:?}",
        m.mouse_capture()
    );
    let wider = update(&mut m, mouse("drag", 3, 42));
    assert_eq!(window_widths(&wider), [(1003, Some(42), None)]);
    let same_cell = update(&mut m, mouse("drag", 4, 42));
    assert!(
        same_cell.is_empty(),
        "no new cell, no resize: {same_cell:?}"
    );
    let back = update(&mut m, mouse("drag", 3, 38));
    assert_eq!(window_widths(&back), [(1003, Some(38), None)]);
    let released = update(&mut m, mouse("release", 3, 38));
    assert!(
        released.is_empty(),
        "the release resizes nothing: {released:?}"
    );
    assert_eq!(m.mouse_capture(), None, "the release ends the gesture");
}

#[test]
fn a_drag_starting_inside_a_window_still_reaches_that_window() {
    let mut m = vsplit_model();
    let _ = update(&mut m, click(3, 10));
    let dragged = update(&mut m, mouse("drag", 3, 40));
    assert!(
        matches!(
            &dragged[..],
            [Effect::Rpc(RpcCall::InputMouse {
                grid: GridId(6),
                ..
            })]
        ),
        "a selection crossing the separator stays a selection: {dragged:?}"
    );
}

#[test]
fn a_tree_float_edge_drag_moves_its_share() {
    let mut m = tree_sidebar_model();
    let tree = m
        .overlays()
        .iter()
        .find(|overlay| matches!(overlay.kind, OverlayKind::Tree(_)))
        .cloned()
        .expect("the tree is open");
    let rect = m.overlay_rect(&tree);
    let edge = rect.col + rect.width - 1;
    let row = rect.row + 2;
    assert!(update(&mut m, click(row, edge)).is_empty());
    // 8 cells of an 80-cell terminal are 10 percent
    let effects = update(&mut m, mouse("drag", row, edge + 8));
    assert!(
        effects.is_empty(),
        "a float has no window to resize: {effects:?}"
    );
    assert_eq!(m.tree_width_pct, 40);
    assert_eq!(tree_width_pct(&m), 40, "the float re-widths");
    let _ = update(&mut m, mouse("release", row, edge + 8));
    assert_eq!(m.tree_width_pct, 40);
}

/// `<C-w>m` as the nvim mapping sends it.
fn resize_mode() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "window".to_string(),
        verb: "resize_mode".to_string(),
    }
}

/// The notations `effects` send nvim, in order.
fn inputs(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_count_multiplies_the_resize_modes_step() {
    let mut narrow = model();
    let _ = update(
        &mut narrow,
        Msg::Redraw(vec![UiEvent::GridResize {
            grid: 1,
            width: 30,
            height: 10,
        }]),
    );
    let _ = update(&mut narrow, resize_mode());
    assert!(update(&mut narrow, key("3")).is_empty(), "a count waits");
    assert_eq!(
        inputs(&update(&mut narrow, key("l"))),
        ["3<C-w>>"],
        "5% of 30 columns is one cell"
    );
    // 5% of 80 columns is 4 cells
    let mut wide = vsplit_model();
    let _ = update(&mut wide, resize_mode());
    let _ = update(&mut wide, key("3"));
    assert_eq!(inputs(&update(&mut wide, key("l"))), ["12<C-w>>"]);
    assert_eq!(inputs(&update(&mut wide, key("h"))), ["4<C-w><lt>"]);
    assert_eq!(inputs(&update(&mut wide, key("<Down>"))), ["1<C-w>-"]);
    // 5% of 24 rows is one row
    assert_eq!(inputs(&update(&mut wide, key("k"))), ["1<C-w>+"]);
    assert_eq!(inputs(&update(&mut wide, key("<Up>"))), ["1<C-w>+"]);
    assert_eq!(inputs(&update(&mut wide, key("=")))[..], ["<C-w>="]);
    assert!(wide.resize_mode().is_some(), "every step stays in the mode");
}

#[test]
fn escape_leaves_the_resize_mode_and_its_word() {
    let mut m = vsplit_model();
    let _ = update(&mut m, resize_mode());
    assert!(m.resize_mode().is_some());
    assert_eq!(
        m.engine
            .statusline
            .view(80)
            .left
            .first()
            .map(|span| span.text.as_str()),
        Some(crate::native::statusline::RESIZE_WORD)
    );
    assert!(
        update(&mut m, key("<Esc>")).is_empty(),
        "<Esc> reaches no one"
    );
    assert!(m.resize_mode().is_none());
    assert_ne!(
        m.engine
            .statusline
            .view(80)
            .left
            .first()
            .map(|span| span.text.as_str()),
        Some(crate::native::statusline::RESIZE_WORD)
    );
}

#[test]
fn an_unrelated_key_leaves_the_resize_mode_and_is_forwarded() {
    let mut m = vsplit_model();
    let _ = update(&mut m, resize_mode());
    let effects = update(&mut m, key("x"));
    assert!(m.resize_mode().is_none());
    assert_eq!(inputs(&effects), ["x"], "the key does what it always does");
}

#[test]
fn the_resize_mode_in_the_tree_steps_its_share() {
    let mut m = tree_sidebar_model();
    let _ = update(&mut m, key("<C-w>"));
    let _ = update(&mut m, key("m"));
    assert_eq!(
        m.resize_mode().map(|mode| mode.sidebar),
        Some(Some(crate::native::geometry::NativeSurface::Tree))
    );
    let _ = update(&mut m, key("h"));
    assert_eq!(m.tree_width_pct, 25, "narrower by 5%");
    assert_eq!(tree_width_pct(&m), 25);
    let _ = update(&mut m, key("j"));
    assert_eq!(m.tree_width_pct, 25, "the tree has no height to step");
    assert!(m.resize_mode().is_some());
}

#[test]
fn a_rebound_resize_mode_key_enters_from_the_tree() {
    let mut m = tree_sidebar_model();
    assert!(m
        .key_bindings
        .rebind(Action::ResizeMode, &["<C-w>R".to_string()]));
    let _ = update(&mut m, key("<C-w>"));
    let _ = update(&mut m, key("m"));
    assert!(m.resize_mode().is_none(), "the default key is gone");
    let _ = update(&mut m, key("<C-w>"));
    let _ = update(&mut m, key("R"));
    assert!(m.resize_mode().is_some());
}

#[test]
fn each_leave_key_leaves_the_resize_mode_and_reaches_no_one() {
    for leave in ["<Esc>", "<CR>", "q"] {
        let mut m = vsplit_model();
        let _ = update(&mut m, resize_mode());
        let effects = update(&mut m, key(leave));
        assert!(effects.is_empty(), "{leave} reached {effects:?}");
        assert!(m.resize_mode().is_none(), "{leave} left the mode on");
    }
}

/// Two windows stacked on an 80x24 screen, the status line between them on
/// row 11.
fn stacked_model() -> Model {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let mut batch = vec![UiEvent::GridResize {
        grid: 1,
        width: 80,
        height: 24,
    }];
    for (grid, win, row) in [(6, 1003, 0), (5, 1002, 12)] {
        batch.push(UiEvent::GridResize {
            grid,
            width: 80,
            height: 11,
        });
        batch.push(UiEvent::WinPos {
            grid,
            win: crate::events::WinHandle(win),
            startrow: row,
            startcol: 0,
            width: 80,
            height: 11,
        });
    }
    batch.push(UiEvent::Flush);
    let _ = update(&mut m, Msg::Redraw(batch));
    m
}

#[test]
fn a_status_line_drag_resizes_the_upper_window_once_per_row_moved() {
    let mut m = stacked_model();
    assert!(update(&mut m, click(11, 20)).is_empty());
    assert!(
        matches!(m.mouse_capture(), Some(MouseCapture::Border(_))),
        "the press on the status line grips it: {:?}",
        m.mouse_capture()
    );
    let lower = update(&mut m, mouse("drag", 13, 20));
    assert_eq!(window_widths(&lower), [(1003, None, Some(13))]);
    let same_row = update(&mut m, mouse("drag", 13, 30));
    assert!(same_row.is_empty(), "no new row, no resize: {same_row:?}");
    let higher = update(&mut m, mouse("drag", 9, 20));
    assert_eq!(window_widths(&higher), [(1003, None, Some(9))]);
    let _ = update(&mut m, mouse("release", 9, 20));
    assert_eq!(m.mouse_capture(), None);
}

#[test]
fn the_resize_mode_in_the_floating_agent_panel_steps_its_share() {
    let mut m = entered_ai_panel_model();
    let _ = update(&mut m, key("<C-w>"));
    let _ = update(&mut m, key("m"));
    assert_eq!(
        m.resize_mode().map(|mode| mode.sidebar),
        Some(Some(crate::native::geometry::NativeSurface::Agent))
    );
    let before = m.ai_panel_width_pct;
    let _ = update(&mut m, key("l"));
    assert_eq!(m.ai_panel_width_pct, before + 5);
}

#[test]
fn the_resize_mode_in_the_windowed_agent_panel_steps_its_share() {
    let mut m = focused_windowed_agent();
    let _ = update(&mut m, key("<C-w>"));
    let _ = update(&mut m, key("m"));
    assert_eq!(
        m.resize_mode().map(|mode| mode.sidebar),
        Some(Some(crate::native::geometry::NativeSurface::Agent)),
        "the <C-w> armed in the pane completes the mode's key"
    );
    let effects = update(&mut m, key("l"));
    assert_eq!(m.ai_panel_width_pct, 35);
    assert_eq!(window_widths(&effects).len(), 1, "{effects:?}");
}

#[test]
fn the_resize_mode_in_a_bottom_stream_steps_its_height() {
    use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
    let mut m = focused_windowed_notifications();
    m.surfaces.set_layout(
        NativeSurface::Notifications,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Bottom, 30),
    );
    let _ = update(&mut m, key("<C-w>"));
    let _ = update(&mut m, key("m"));
    assert_eq!(
        m.resize_mode().map(|mode| mode.sidebar),
        Some(Some(NativeSurface::Notifications))
    );
    assert!(
        update(&mut m, key("l")).is_empty(),
        "a stream at the bottom has no width to step"
    );
    let effects = update(&mut m, key("k"));
    assert_eq!(m.surfaces.layout(NativeSurface::Notifications).size, 35);
    assert!(
        matches!(
            window_widths(&effects)[..],
            [(win, None, Some(_))] if win == NOTIFICATIONS_WIN.0
        ),
        "{effects:?}"
    );
}

/// The status line's first word.
fn mode_word(m: &Model) -> Option<String> {
    m.engine
        .statusline
        .view(80)
        .left
        .first()
        .map(|span| span.text.clone())
}

#[test]
fn focus_leaving_the_resized_sidebar_takes_the_mode_and_its_word() {
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, key("<C-w>"));
    let _ = update(&mut m, key("m"));
    assert!(m.resize_mode().is_some());
    // what a click in the buffer's window comes back as
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(m.focus(), Focus::Engine);
    assert!(m.resize_mode().is_none(), "no key has arrived yet");
    assert_ne!(
        mode_word(&m).as_deref(),
        Some(crate::native::statusline::RESIZE_WORD)
    );
}

#[test]
fn an_engine_restart_leaves_the_resize_mode() {
    let mut m = vsplit_model();
    let _ = update(&mut m, resize_mode());
    let _ = restart(&mut m);
    assert!(m.resize_mode().is_none());
}

#[test]
fn the_busy_modal_takes_the_keys_from_the_resize_mode() {
    let mut m = vsplit_model();
    let _ = update(&mut m, resize_mode());
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    assert!(m.engine_busy().is_some(), "the modal opens past the bound");
    assert!(m.resize_mode().is_none(), "the modal ends the mode");
    let _ = update(&mut m, key("<Esc>"));
    assert!(m.engine_busy().is_none(), "<Esc> reached the modal");

    let mut wedged = vsplit_model();
    let _ = update(
        &mut wedged,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    let _ = update(&mut wedged, resize_mode());
    assert!(
        wedged.resize_mode().is_none(),
        "the mode never arms under the modal"
    );
}

#[test]
fn keys_typed_behind_the_resize_mode_key_are_held_until_it_arms() {
    let mut m = vsplit_model();
    m.engine.mode.current = "normal".to_string();
    m.submit_hold
        .learn_invoke_keys(&[crate::native::mappings::MappingClaim::new(
            "window", "<C-w>m", false,
        )
        .with_keys(Some("<C-W>m".to_string()))]);
    let sent: Vec<_> = ["<C-w>", "m", "l"]
        .into_iter()
        .flat_map(|k| update(&mut m, key(k)))
        .collect();
    assert_eq!(inputs(&sent), ["<C-w>", "m"], "l is held: {sent:?}");
    let replayed = update(&mut m, resize_mode());
    assert_eq!(inputs(&replayed), ["4<C-w>>"], "l steps the window");
}

#[test]
fn a_release_on_a_separator_still_ends_the_gesture() {
    let mut m = vsplit_model();
    assert!(
        matches!(
            &update(&mut m, click(3, 41))[..],
            [Effect::Rpc(RpcCall::InputMouse {
                grid: GridId(5),
                ..
            })]
        ),
        "fixture: the press must claim the right window's grid"
    );
    // the pointer wanders left, off the pane and onto the separator the
    // press never touched, and lets go there
    let dragged = update(&mut m, mouse("drag", 3, 40));
    let released = update(&mut m, mouse("release", 3, 40));
    for (label, effects) in [("drag", &dragged), ("release", &released)] {
        assert!(
            matches!(
                &effects[..],
                [Effect::Rpc(RpcCall::InputMouse {
                    grid: GridId(5),
                    row: 3,
                    col: 0,
                    ..
                })]
            ),
            "the {label} belongs to the gesture the press started, clamped \
             to that grid's nearest cell; swallowing it leaves nvim stuck \
             mid-selection: {effects:?}"
        );
    }
    assert_eq!(
        m.mouse_capture(),
        None,
        "the release ends the gesture wherever it landed"
    );
}

#[test]
fn a_release_on_a_reserved_chrome_row_still_ends_the_gesture() {
    use crate::events::{TabEntry, TabHandle};
    let mut m = vsplit_model();
    // the row is reserved by the attach that carries the surface, so a
    // model nothing told about one leaves it to nvim
    m.attach_surfaces(crate::native::ext::ALL_MULTIGRID.to_vec());
    // a second tab reserves the tabline row, so terminal row 4 is grid row 3
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "a".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "b".into(),
                },
            ],
        }]),
    );
    assert_eq!(m.chrome_rows(), 1, "fixture: the tabline must be reserved");
    let _ = update(&mut m, click(4, 41));
    let effects = update(&mut m, mouse("release", 0, 41));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::InputMouse {
                grid: GridId(5),
                row: 0,
                col: 0,
                ..
            })]
        ),
        "a gesture that ends up on the tabline row is still the grid's to \
         finish: {effects:?}"
    );
}

#[test]
fn overlay_hit_testing_still_wins() {
    let mut m = vsplit_model();
    let id = m.push_overlay(OverlayBox::new(100, 100), some_overlay_kind());
    assert!(m.overlay_at(3, 41).is_some(), "fixture must cover the cell");
    let effects = update(&mut m, click(3, 41));
    assert!(
        effects.is_empty(),
        "an open overlay consumes the click before any grid sees it: \
         {effects:?} (overlay {id:?})"
    );
}

#[test]
fn a_click_on_a_float_names_the_float_grid_not_the_window_beneath() {
    let mut m = vsplit_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 9,
                width: 20,
                height: 3,
            },
            UiEvent::WinFloatPos {
                grid: 9,
                win: crate::events::WinHandle(1005),
                anchor: crate::events::FloatAnchor::NorthWest,
                anchor_grid: 1,
                zindex: 50,
                compindex: 0,
                screen_row: 2,
                screen_col: 4,
            },
        ]),
    );
    let effects = update(&mut m, click(3, 5));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::InputMouse {
                grid: GridId(9),
                row: 1,
                col: 1,
                ..
            })]
        ),
        "a cell the float covers belongs to the float, not to grid 6 below \
         it: {effects:?}"
    );
}

#[test]
fn single_grid_mouse_behaviour_is_unchanged() {
    let mut m = model();
    let effects = update(&mut m, click(5, 10));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::InputMouse {
                grid: GLOBAL_GRID,
                row: 5,
                col: 10,
                ..
            })]
        ),
        "with no window pane placed the translation is the identity and the \
         global grid is what nvim is told: {effects:?}"
    );
}

#[test]
fn key_in_native_focus_is_consumed_and_esc_forwards_without_closing() {
    // a live choice prompt's Esc resolves/aborts nvim's own blocking
    // confirm() call, so it must reach the engine rather than pop
    // locally: a local-only pop would desync view's overlay from
    // nvim's still-blocked prompt, exactly the silent-hang class this
    // overlay exists to prevent (docs/prompt-overlay-wire-capture.md
    // section 2). The overlay only closes later, via the lazy-dismiss
    // keypress that follows nvim's own cmdline_hide -- covered
    // separately below.
    let mut m = model();
    let id = open_overlay(&mut m);
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "x".into(),
        }),
    );
    assert!(
        effects.is_empty(),
        "native focus consumes keys that name none of the prompt's choices"
    );
    assert_eq!(
        m.focus(),
        Focus::Native(id),
        "a key naming none of the choices must not close the overlay"
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".into(),
        }),
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"
        ),
        "Esc on a resolved choice prompt must reach the still-blocked engine: {effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Native(id),
        "forwarding Esc to the engine does not itself close the overlay"
    );
    assert_eq!(m.overlays().len(), 1, "Esc alone pops nothing");

    // nvim resolves its own confirm() call and hides the cmdline; the
    // overlay's lazy-dismiss timing then closes it on the next key,
    // exactly like the underlying toast (see the `Msg::Key` handler's
    // own doc comment)
    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }]));
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "j".into(),
        }),
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "j"
        ),
        "closing the overlay hands focus back to the engine within the \
             same dispatch, so the dismissing keystroke also reaches it, \
             the same double duty a keypress already does for dismissing \
             a transient toast: {effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Engine,
        "closing the last overlay returns focus to the engine"
    );
    assert!(m.overlays().is_empty());
}

#[test]
fn any_sequence_of_pushes_pops_and_escapes_leaves_focus_on_the_stack_top() {
    // a seeded xorshift rather than a property-test crate: view-core
    // carries no dev-dependency beyond criterion, and the invariant lives
    // in a state space (stack depth crossed with input kind) small enough
    // that a fixed seed walks all of it. The expected focus comes from a
    // shadow stack rebuilt from the operations alone, so the assertion
    // cannot restate the implementation it checks.
    let mut rng = 0x2545_f491_4f6c_dd1d_u64;
    let mut roll = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for _ in 0..2_000 {
        let mut m = full_screen_model();
        let mut shadow: Vec<u64> = Vec::new();
        let mut ever_issued: Vec<u64> = Vec::new();

        for _ in 0..(roll() % 24) {
            let depth_before = shadow.len();
            match roll() % 7 {
                0 => {
                    let id = open_overlay(&mut m).0;
                    assert!(
                        !ever_issued.contains(&id),
                        "an overlay id must never be reissued: {id}"
                    );
                    ever_issued.push(id);
                    shadow.push(id);
                }
                1 => {
                    m.pop_focused_overlay();
                    shadow.pop();
                }
                2 => {
                    let effects = update(
                        &mut m,
                        Msg::Key(Key {
                            notation: "<Esc>".into(),
                        }),
                    );
                    // Esc always reaches the engine now: with no
                    // overlay open it is plain input, and with a
                    // resolved choice prompt on top (every overlay
                    // this generator opens is one) forwarding it IS
                    // the prompt's resolution keystroke -- nvim owns
                    // closing the overlay later, via the lazy-dismiss
                    // keypress that follows its own cmdline_hide,
                    // which this generator never sends. Esc alone
                    // never pops, so the shadow stack does not either.
                    assert!(
                        matches!(
                            &effects[..],
                            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"
                        ),
                        "Esc must always reach the engine: {effects:?}"
                    );
                }
                3 => {
                    let effects = update(
                        &mut m,
                        Msg::Key(Key {
                            notation: "j".into(),
                        }),
                    );
                    assert_eq!(
                        effects.is_empty(),
                        depth_before > 0,
                        "an ordinary key reaches the engine only with no overlay open"
                    );
                }
                4 => {
                    let effects = update(&mut m, click(0, 0));
                    assert!(
                        matches!(&effects[..], [Effect::Rpc(RpcCall::InputMouse { .. })]),
                        "the terminal corner is outside every overlay opened here"
                    );
                }
                5 => {
                    // the middle of the terminal is inside every overlay
                    // this generator opens, and outside all of them when
                    // the stack is empty
                    let effects = update(&mut m, click(12, 40));
                    assert_eq!(
                        effects.is_empty(),
                        depth_before > 0,
                        "a click on a covered cell belongs to the overlay covering it"
                    );
                    assert_eq!(
                        m.overlay_at(12, 40).map(|id| id.0),
                        shadow.last().copied(),
                        "the cell is claimed by the topmost overlay over it"
                    );
                }
                _ => {
                    let effects = update(&mut m, Msg::Paste("p".into()));
                    // a covered paste is answered by the overlay -- with a
                    // notice, at one composing nothing (see
                    // `a_paste_at_a_native_surface_with_no_text_input_
                    // answers_with_a_notice`) -- and never forwarded
                    assert_eq!(
                        rpc_calls(&effects).is_empty(),
                        depth_before > 0,
                        "a paste reaches the engine only with no overlay focused"
                    );
                }
            }

            assert_eq!(
                stack_ids(&m),
                shadow,
                "the stack must hold exactly what the operations opened"
            );
            let expected = match shadow.last() {
                Some(id) => Focus::Native(OverlayId(*id)),
                None => Focus::Engine,
            };
            assert_eq!(m.focus(), expected, "focus must name the topmost overlay");
            assert!(
                shadow.len() + 1 >= depth_before,
                "no single operation may close more than one overlay"
            );
        }
    }
}

#[test]
fn focus_is_the_top_of_the_stack_and_the_engine_when_it_is_empty() {
    let mut m = model();
    assert_eq!(m.focus(), Focus::Engine, "no overlays means engine focus");
    let lower = open_overlay(&mut m);
    assert_eq!(m.focus(), Focus::Native(lower));
    let upper = open_overlay(&mut m);
    assert_eq!(
        m.focus(),
        Focus::Native(upper),
        "the overlay opened last is the one on top"
    );
    m.pop_focused_overlay();
    assert_eq!(m.focus(), Focus::Native(lower));
}

#[test]
fn every_open_overlay_holds_an_id_no_other_one_holds() {
    let mut m = model();
    let ids: Vec<OverlayId> = (0..8).map(|_| open_overlay(&mut m)).collect();
    let mut seen = ids.clone();
    seen.sort_unstable_by_key(|id| id.0);
    seen.dedup_by_key(|id| id.0);
    assert_eq!(seen.len(), ids.len(), "the model must not reissue an id");

    // an id is retired with its overlay rather than recycled: a token
    // held past a close names nothing instead of a later overlay
    let closed = m.pop_focused_overlay().map(|o| o.id);
    let reopened = open_overlay(&mut m);
    assert_ne!(Some(reopened), closed);
    assert_eq!(stack_ids(&m).len(), 8);
}

#[test]
fn esc_on_the_top_of_a_stack_forwards_without_touching_what_is_beneath() {
    // a live choice prompt's Esc forwards to the engine rather than
    // popping (see key_in_native_focus_is_consumed_and_esc_forwards_
    // without_closing): stacking a second one behind the top proves
    // that forwarding leaves the whole stack, not just the top
    // overlay, untouched.
    let mut m = model();
    let picker = open_overlay(&mut m);
    let prompt = open_overlay(&mut m);
    assert_ne!(picker, prompt);

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".into(),
        }),
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"
        ),
        "Esc on the top choice prompt must reach the engine: {effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Native(prompt),
        "forwarding Esc to the engine does not close the top overlay"
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "Esc alone pops nothing off the stack"
    );
}

/// The reported defect, as an assertion: a bracketed paste into the entered
/// panel reached the `Focus::Native` arm and was dropped there, so the
/// prompt the user pasted produced no text, no notice and no effect --
/// nothing on screen at all.
#[test]
fn a_paste_into_the_focused_composer_lands_at_its_cursor() {
    let mut m = entered_ai_panel_model();
    m.ai_panel_mut().push_input("draft ");
    m.dirty = false;

    let effects = update(&mut m, Msg::Paste("pasted text".into()));

    assert_eq!(
        m.ai_panel().input(),
        "draft pasted text",
        "the paste lands whole, at the composer's cursor"
    );
    assert!(
        effects.is_empty(),
        "a composer paste is local: nothing crosses the boundary for it: {effects:?}"
    );
    assert!(m.dirty, "the composer's new text has to be painted");
}

/// One insertion of text, never a replay of the keys that text spells: a
/// paste routed through the composer's own key handling would read `<CR>`
/// as the submit key and `<lt>` as a literal `<`, so a pasted snippet
/// naming either would arrive as something nobody copied -- and part of it
/// would arrive as an agent turn.
#[test]
fn a_pasted_key_notation_is_text_and_not_the_key_it_names() {
    let mut m = entered_ai_panel_model();

    let effects = update(&mut m, Msg::Paste("press <CR> or <lt>".into()));

    assert_eq!(m.ai_panel().input(), "press <CR> or <lt>");
    assert!(
        !m.ai_panel().turn_in_flight,
        "a pasted <CR> is two characters of a prompt, not the key that sends one"
    );
    assert!(effects.is_empty(), "{effects:?}");
}

/// Bracketed paste exists so that a pasted line break is text rather than
/// the key it looks like. A trailing newline is the ordinary shape of a
/// copied line, and submitting on it would send a prompt the user was still
/// editing -- while the panel's own `<CR>` still sends it afterwards.
#[test]
fn a_pasted_trailing_newline_leaves_the_prompt_in_the_composer() {
    const PANEL_HEIGHT: usize = 16;
    const PANEL_WIDTH: usize = 60;
    let mut m = entered_ai_panel_model();

    let effects = update(&mut m, Msg::Paste("first line\nsecond line\n".into()));

    assert_eq!(
        m.ai_panel().input(),
        "first line\nsecond line\n",
        "the text is kept verbatim, its line breaks included"
    );
    assert_eq!(
        m.ai_panel()
            .view(PANEL_HEIGHT, PANEL_WIDTH, m.ai_panel().focused)
            .input,
        vec![
            "first line".to_string(),
            "second line".to_string(),
            String::new()
        ],
        "and it reads in the composer as the lines it was copied as, the \
         trailing break opening the row the next character goes on"
    );
    assert!(effects.is_empty(), "nothing was sent: {effects:?}");
    assert!(!m.ai_panel().turn_in_flight);
    assert!(
        panel_transcript_texts(&m).is_empty(),
        "no turn was started, so the transcript has no prompt to echo: {:?}",
        panel_transcript_texts(&m)
    );

    let effects = update(&mut m, key("<CR>"));
    assert!(
        matches!(
            &effects[..],
            [Effect::AiPromptSubmit { text }] if text == "first line\nsecond line\n"
        ),
        "the key the user presses still sends what they pasted: {effects:?}"
    );
}

/// A paste far past the composer's own width is bounded by the same
/// accounting a typed prompt is: the composer keeps every character, paints
/// its tail, and never grows past the share of the panel it may take -- the
/// transcript keeps the rest.
#[test]
fn a_paste_past_the_wrap_cap_keeps_every_character_and_paints_its_tail() {
    const PANEL_HEIGHT: usize = 16;
    const PANEL_WIDTH: usize = 60;
    let mut m = entered_ai_panel_model();
    let pasted: String = (0..crate::native::ai_panel::composer_width(PANEL_WIDTH) * 8)
        .map(|i| char::from(b'a' + (i % 26) as u8))
        .collect();

    let _ = update(&mut m, Msg::Paste(pasted.clone()));

    assert_eq!(m.ai_panel().input(), pasted, "no pasted character is cut");
    let rows = m
        .ai_panel()
        .view(PANEL_HEIGHT, PANEL_WIDTH, m.ai_panel().focused)
        .input;
    assert!(rows.len() > 1, "a paste this long has to wrap");
    assert!(
        rows.len() * 2 <= PANEL_HEIGHT,
        "the composer may take at most half the rows it shares with the \
         transcript, wherever the text came from: {} rows of {PANEL_HEIGHT}",
        rows.len()
    );
    assert!(
        pasted.ends_with(&rows.concat()),
        "the rows on screen are the tail of the paste, where the cursor is"
    );
}

/// A focused native surface that composes no text answers the paste instead
/// of swallowing it, and each answer names that surface's own way forward.
/// The permission's answer must not name `<Esc>`, which there is not a way
/// out at all but a `Cancelled` reply that kills the agent's tool call.
#[test]
fn a_paste_at_a_native_surface_with_no_text_input_answers_with_a_notice() {
    let with_prompt = || {
        let mut m = model();
        open_overlay(&mut m);
        m
    };
    let with_tree = || {
        let mut m = model();
        let _ = update(
            &mut m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "tree".to_string(),
                verb: "toggle".to_string(),
            },
        );
        assert!(
            matches!(
                m.overlays().last().map(|o| &o.kind),
                Some(OverlayKind::Tree(_))
            ),
            "toggle must have opened the tree: {:?}",
            m.overlays()
        );
        m
    };
    for (what, mut m, expected) in [
        ("a confirm prompt", with_prompt(), NO_TEXT_INPUT_NOTICE),
        ("the tree", with_tree(), NO_TEXT_INPUT_NOTICE),
        (
            "an unanswered permission",
            pending_permission_model(),
            PERMISSION_PASTE_NOTICE,
        ),
    ] {
        m.ai_panel_mut().push_input("draft");
        m.dirty = false;

        let effects = update(&mut m, Msg::Paste("pasted text".into()));

        assert!(
            rpc_calls(&effects).is_empty(),
            "{what} must not forward the paste to the engine: {effects:?}"
        );
        assert!(
            m.dirty,
            "{what}'s notice is scheduled to be painted, not just filed"
        );
        assert_eq!(
            m.ai_panel().input(),
            "draft",
            "{what} owns the keyboard, so nothing lands in the composer behind it"
        );
        assert!(
            visible_texts(&m).iter().any(|line| line == expected),
            "{what} must answer with its own notice: {:?}",
            visible_texts(&m)
        );
        assert!(
            !visible_texts(&m).iter().any(|line| line.contains("<Esc>")),
            "no notice may advise a key that answers or leaves the surface \
             the reader was aiming past: {:?}",
            visible_texts(&m)
        );
    }
}

/// The brief's other text input: a `vim.fn.input()` prompt (the tree's
/// create and rename) echoes typed text back, so a pasted path belongs in
/// it. Its keys reach nvim as `RpcCall::Input` because the engine is
/// blocked inside the prompt, and the paste takes the same road -- with the
/// two characters nvim would otherwise read as keys neutralized: `<` is
/// spelled `<lt>`, and the trailing newline that would submit half a path
/// is gone.
#[test]
fn a_paste_at_a_free_text_prompt_is_typed_into_it() {
    let mut m = model();
    open_free_text_prompt(&mut m);

    let effects = update(&mut m, Msg::Paste("src/a<b>.rs\n".into()));

    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "src/a<lt>b>.rs"
        ),
        "the prompt is blocked reading keys, so the paste arrives as keys: {effects:?}"
    );
    assert!(
        visible_texts(&m).is_empty(),
        "a prompt that took the text has nothing to notice about: {:?}",
        visible_texts(&m)
    );
}

/// `inputlist()` shares the free-text wire shape and accepts a digit, so it
/// is the one prompt of that shape with nowhere to put a pasted path.
#[test]
fn a_paste_at_an_inputlist_prompt_takes_the_notice_instead() {
    let mut m = model();
    open_inputlist_prompt(&mut m);

    let effects = update(&mut m, Msg::Paste("src/main.rs".into()));

    assert!(
        rpc_calls(&effects).is_empty(),
        "nothing a digit prompt could do with a path: {effects:?}"
    );
    assert!(
        visible_texts(&m)
            .iter()
            .any(|line| line == NO_TEXT_INPUT_NOTICE),
        "{:?}",
        visible_texts(&m)
    );
}

/// The picker's filter is another native surface that takes typed text, and
/// a paste edits it the same way a keystroke does: one insertion, and the
/// matcher worker re-asked for the query it produced. The trailing newline
/// of a copied line comes off: live grep matches the needle literally, so a
/// query ending in a space finds nothing.
#[test]
fn a_paste_at_the_focused_picker_filters_on_what_was_pasted() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );

    let effects = update(&mut m, Msg::Paste("src/main\n".into()));

    assert!(
        matches!(
            &effects[..],
            [Effect::PickerQuery { needle, .. }] if needle == "src/main"
        ),
        "the filter takes the paste, trailing newline and all removed: {effects:?}"
    );
}

/// A paste that carried nothing is not an edit: the picker's selection
/// stays where the user left it rather than jumping back to the first row,
/// and no surface raises a notice about text nobody sent.
#[test]
fn an_empty_paste_changes_nothing_at_any_surface() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    assert!(update(&mut m, Msg::Paste(String::new())).is_empty());

    let mut m = entered_ai_panel_model();
    m.dirty = false;
    assert!(update(&mut m, Msg::Paste(String::new())).is_empty());
    assert!(!m.dirty, "nothing changed, so nothing has to be repainted");

    let mut m = model();
    open_overlay(&mut m);
    assert!(update(&mut m, Msg::Paste(String::new())).is_empty());
    assert!(
        visible_texts(&m).is_empty(),
        "an empty paste is not worth a notice: {:?}",
        visible_texts(&m)
    );
}

#[test]
fn a_click_inside_an_overlay_is_claimed_by_it_and_never_reaches_the_engine() {
    let mut m = full_screen_model();
    let id = open_overlay(&mut m);
    // the overlay covers the middle half of an 80x24 terminal: rows
    // 6..18, columns 20..60
    let effects = update(&mut m, click(12, 40));
    assert!(
        effects.is_empty(),
        "a click on a cell the overlay covers belongs to the overlay"
    );
    assert_eq!(m.overlay_at(12, 40), Some(id));
}

#[test]
fn a_click_outside_an_open_overlay_still_moves_the_engine_cursor() {
    let mut m = full_screen_model();
    open_overlay(&mut m);
    let effects = update(&mut m, click(2, 3));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::InputMouse { row: 2, col: 3, .. })]
        ),
        "grid still visible beside an overlay keeps taking clicks: {effects:?}"
    );
    assert_eq!(m.overlay_at(2, 3), None);
}

#[test]
fn a_click_lands_on_the_topmost_overlay_covering_it_not_the_one_with_focus() {
    let mut m = full_screen_model();
    // a wide overlay with a narrower one stacked on top of it
    let lower = m.push_overlay(OverlayBox::new(100, 100), some_overlay_kind());
    let upper = m.push_overlay(OverlayBox::new(50, 50), some_overlay_kind());
    assert_eq!(
        m.overlay_at(12, 40),
        Some(upper),
        "where both cover the cell, the top one claims it"
    );
    assert_eq!(
        m.overlay_at(0, 0),
        Some(lower),
        "outside the top overlay, the one beneath still claims its own cells"
    );
}

#[test]
fn a_left_anchored_overlay_claims_the_column_it_is_painted_in() {
    use crate::native::geometry::Anchor;
    let mut m = full_screen_model();
    let sidebar = m.push_overlay(
        OverlayBox::new(30, 100).with_anchor(Anchor::Left),
        some_overlay_kind(),
    );
    assert_eq!(
        m.overlay_at(0, 0),
        Some(sidebar),
        "a sidebar owns the terminal's first column, not a centered band"
    );
    assert!(update(&mut m, click(0, 0)).is_empty());
    assert_eq!(m.overlay_at(0, 40), None, "and nothing past its own width");
    assert!(matches!(
        &update(&mut m, click(0, 40))[..],
        [Effect::Rpc(RpcCall::InputMouse { .. })]
    ));
}

// gesture routing: a drag belongs to the surface that took its press for
// the whole of its life, however far the pointer travels

#[test]
fn a_drag_off_an_overlay_stays_with_the_overlay_through_its_release() {
    let mut m = full_screen_model();
    open_overlay(&mut m);
    assert!(update(&mut m, mouse("press", 12, 40)).is_empty());
    assert_eq!(m.mouse_capture(), Some(MouseCapture::Overlay(OverlayId(1))));

    assert!(
        update(&mut m, mouse("drag", 2, 3)).is_empty(),
        "a drag that left the overlay must not start moving the engine cursor"
    );
    assert!(
        update(&mut m, mouse("release", 2, 3)).is_empty(),
        "the engine must not receive a release for a press it never saw"
    );
    assert_eq!(m.mouse_capture(), None, "release ends the gesture");
}

#[test]
fn a_drag_onto_an_overlay_keeps_delivering_to_the_engine_until_release() {
    let mut m = full_screen_model();
    open_overlay(&mut m);
    assert!(matches!(
        &update(&mut m, mouse("press", 2, 3))[..],
        [Effect::Rpc(RpcCall::InputMouse { row: 2, col: 3, .. })]
    ));
    assert_eq!(m.mouse_capture(), Some(MouseCapture::Engine(GLOBAL_GRID)));

    // without capture the engine would be left mid-selection here, with
    // a press it never got to finish
    assert!(
        matches!(
            &update(&mut m, mouse("drag", 12, 40))[..],
            [Effect::Rpc(RpcCall::InputMouse {
                row: 12,
                col: 40,
                ..
            })]
        ),
        "a drag that crossed onto the overlay still belongs to the engine"
    );
    assert!(matches!(
        &update(&mut m, mouse("release", 12, 40))[..],
        [Effect::Rpc(RpcCall::InputMouse { .. })]
    ));
    assert_eq!(m.mouse_capture(), None);
}

#[test]
fn closing_an_overlay_mid_gesture_releases_the_capture_it_held() {
    // closes the overlay by a direct pop rather than Esc: a live
    // choice prompt's Esc forwards to the engine instead of popping
    // (see esc_on_the_top_of_a_stack_forwards_without_touching_what_
    // is_beneath), which is a separate concern from the one this
    // test checks -- that a gesture capture does not outlive the
    // overlay that held it, however the overlay came to close.
    let mut m = full_screen_model();
    open_overlay(&mut m);
    let _ = update(&mut m, mouse("press", 12, 40));
    assert!(m.mouse_capture().is_some());

    m.pop_focused_overlay();
    assert_eq!(
        m.mouse_capture(),
        None,
        "a gesture must not stay captured by an overlay that is gone"
    );
    assert!(
        matches!(
            &update(&mut m, mouse("release", 2, 3))[..],
            [Effect::Rpc(RpcCall::InputMouse { .. })]
        ),
        "with the overlay closed the gesture falls back to position routing"
    );
}

#[test]
fn the_wheel_routes_by_position_and_leaves_a_gesture_in_flight_alone() {
    let mut m = full_screen_model();
    open_overlay(&mut m);
    let _ = update(&mut m, mouse("press", 2, 3));
    assert_eq!(m.mouse_capture(), Some(MouseCapture::Engine(GLOBAL_GRID)));

    let wheel = Msg::Mouse(MouseInput {
        button: "wheel".into(),
        action: "up".into(),
        modifier: String::new(),
        row: 12,
        col: 40,
    });
    assert!(
        update(&mut m, wheel).is_empty(),
        "a wheel over the overlay scrolls the overlay, not the buffer under it"
    );
    assert_eq!(
        m.mouse_capture(),
        Some(MouseCapture::Engine(GLOBAL_GRID)),
        "a wheel carries no gesture and must not steal one in flight"
    );
}

#[test]
fn a_release_with_no_press_behind_it_falls_back_to_position() {
    let mut m = full_screen_model();
    open_overlay(&mut m);
    assert_eq!(m.mouse_capture(), None);
    assert!(matches!(
        &update(&mut m, mouse("release", 2, 3))[..],
        [Effect::Rpc(RpcCall::InputMouse { .. })]
    ));
    assert!(
        update(&mut m, mouse("drag", 12, 40)).is_empty(),
        "an unclaimed drag over the overlay belongs to the overlay"
    );
}

#[test]
fn mouse_on_off_events_set_the_model_flag_the_terminal_reads_for_capture() {
    let mut m = model();
    assert!(!m.engine.mouse_on, "mouse capture must default off");
    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::MouseOn]));
    assert!(m.engine.mouse_on);
    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::MouseOff]));
    assert!(!m.engine.mouse_on);
}

#[test]
fn engine_down_maps_signal_and_code_to_exit_effects() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::EngineDown(ExitInfo {
            code: Some(5),
            by_signal: false,
        }),
    );
    assert!(matches!(&effects[..], [Effect::Quit { exit_code: 5 }]));
    assert!(!m.running);
}

#[test]
fn engine_down_without_code_exits_one_and_signal_code_passes_through() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::EngineDown(ExitInfo {
            code: None,
            by_signal: false,
        }),
    );
    assert!(matches!(&effects[..], [Effect::Quit { exit_code: 1 }]));
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::EngineDown(ExitInfo {
            code: Some(137),
            by_signal: true,
        }),
    );
    assert!(matches!(&effects[..], [Effect::Quit { exit_code: 137 }]));
}

/// A signal ends the session through the same quit every other exit takes,
/// so the terminal restore, the child teardown and the theme write all still
/// happen -- and it leaves with the status a shell reports for that signal.
#[test]
fn a_delivered_signal_quits_with_the_conventional_status() {
    for (signal, exit_code) in [(1, 129), (2, 130), (15, 143)] {
        let mut m = model();
        let effects = update(&mut m, Msg::Terminated { signal });
        assert!(
            matches!(&effects[..], [Effect::Quit { exit_code: code }] if *code == exit_code),
            "signal {signal} must quit with {exit_code}, got {effects:?}"
        );
        assert!(!m.running, "the session is over");
    }
}

#[test]
fn loop_tokens_are_noops_and_engine_request_always_replies() {
    let mut m = model();
    assert!(update(&mut m, Msg::RedrawReady).is_empty());
    assert!(update(
        &mut m,
        Msg::EngineStopped {
            generation: 1,
            reason: None
        }
    )
    .is_empty());
    let effects = update(
        &mut m,
        Msg::EngineRequest(EngineRequest::VimEnter {
            token: ReplyToken { msgid: 9 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        }),
    );
    assert!(matches!(
        &effects[..],
        [
            Effect::Reply {
                token: ReplyToken { msgid: 9 },
                value: ReplyValue::Nil
            },
            // what the engine is asked the moment it is answered, and the
            // ordering between the two, is
            // `vim_enter_is_answered_first_and_then_asked_what_it_recovered`'s
            // subject
            Effect::Rpc(RpcCall::ProbeSwapRecovery { .. }),
        ]
    ));
}

/// The worker owns the actual reply (see `Effect::ClipboardRead`'s
/// doc); this arm's whole job is routing the token and register
/// through unmodified.
#[test]
fn clipboard_get_produces_a_clipboard_read_effect_carrying_the_token_and_register() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::EngineRequest(EngineRequest::ClipboardGet {
            token: ReplyToken { msgid: 11 },
            register: '+',
        }),
    );
    assert!(matches!(
        &effects[..],
        [Effect::ClipboardRead {
            token: ReplyToken { msgid: 11 },
            register: '+'
        }]
    ));
}

/// One arm, two effects: the local write and the OSC52 escape are
/// companions (see `Effect::Osc52Copy`'s doc), not a branch on whether
/// a display is present, and both must carry the same `lines` and
/// `regtype` the copy itself carried -- deleting either effect from
/// this arm would fail nothing else in the suite.
#[test]
fn clipboard_set_produces_a_write_and_an_osc52_copy_effect_from_one_arm() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::EngineRequest(EngineRequest::ClipboardSet {
            token: ReplyToken { msgid: 12 },
            register: '*',
            lines: vec!["a".to_string(), "b".to_string()],
            regtype: RegisterType::Linewise,
        }),
    );
    assert!(matches!(
        &effects[..],
        [
            Effect::ClipboardWrite {
                token: Some(ReplyToken { msgid: 12 }),
                register: '*',
                lines: ref w_lines,
                regtype: RegisterType::Linewise,
            },
            Effect::Osc52Copy {
                register: '*',
                lines: ref o_lines,
                regtype: RegisterType::Linewise,
            }
        ] if w_lines == &vec!["a".to_string(), "b".to_string()]
            && o_lines == &vec!["a".to_string(), "b".to_string()]
    ));
}

/// The whole reason `stdout_tty` is requested at all: a user whose
/// `g:clipboard` names nvim's own OSC 52 provider yanks through nvim, not
/// through view's provider, and nvim hands the finished escape over as a
/// `ui_send`. Nothing else in the suite fails if this arm drops it.
///
/// The store beside it is what makes the *next* paste work: view's own
/// provider stood down for this user, so nothing else in the session ever
/// puts this copy where a paste can find it (see
/// `Effect::ClipboardStore`). Deleting it leaves this test's first
/// assertion passing and `"+p` answering empty.
#[test]
fn a_ui_send_clipboard_write_is_forwarded_verbatim_and_kept_for_the_next_paste() {
    let mut m = model();
    const ESCAPE: &str = "\x1b]52;c;aGVsbG8=\x1b\\";
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::UiSend {
            content: ESCAPE.to_string(),
        }]),
    );
    assert!(
        matches!(
            &effects[..],
            [
                Effect::TermWrite { bytes },
                Effect::ClipboardStore { register: '+', text },
            ] if bytes == ESCAPE.as_bytes() && text == "hello"
        ),
        "expected the escape forwarded unaltered and its text kept, got {effects:?}"
    );
}

/// nvim's `suspend` (the `<C-z>` key) lends the terminal to the shell, and
/// the session comes back from it repainting whatever the shell left.
#[test]
fn suspend_event_lends_the_shell() {
    let mut m = model();
    let effects = update(&mut m, Msg::Redraw(vec![UiEvent::Suspend]));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::LendTerminal(crate::msg::TerminalLoan::Shell))),
        "{effects:?}"
    );
    m.dirty = false;
    let effects = update(
        &mut m,
        Msg::TerminalReturned(crate::msg::LoanOutcome::Resumed),
    );
    assert!(effects.is_empty(), "{effects:?}");
    assert!(m.dirty, "the screen the shell left is not repainted");
}

/// A `"+p` through the user's own provider: nvim sends the read query and
/// then sits in `vim.wait` for a `TermResponse`. The query must become an
/// answerable effect -- dropping it (what this arm did before) costs a
/// one-second stall and then a hit-enter prompt that wedges a narrow
/// window -- and it must never reach the terminal, because view's stdin is
/// a key decoder that would type the terminal's answer into the buffer.
#[test]
fn a_ui_send_clipboard_read_query_is_answered_locally_and_never_written_out() {
    let mut m = model();
    for (content, expected) in [("\x1b]52;c;?\x1b\\", '+'), ("\x1b]52;p;?\x07", '*')] {
        let effects = update(
            &mut m,
            Msg::Redraw(vec![UiEvent::UiSend {
                content: content.to_string(),
            }]),
        );
        assert!(
            matches!(&effects[..], [Effect::ClipboardQuery { register }] if *register == expected),
            "{content:?} must become a clipboard query for {expected:?} and nothing else, \
             got {effects:?}"
        );
    }
}

/// nvim's own startup probe concatenates unrelated sequences into one
/// payload (`OSC 11 ; ?` followed by a DSR), which is what a plugin's query
/// can look like too: none of it is a clipboard write, and forwarding any of
/// it makes the terminal answer onto view's stdin, where the key reader would
/// surface the reply as typed text.
#[test]
fn a_ui_send_terminal_query_is_never_written_out() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::UiSend {
            content: "\x1b]11;?\x07\x1b[5n".to_string(),
        }]),
    );
    assert!(
        effects.is_empty(),
        "expected no terminal write, got {effects:?}"
    );
}

/// DA1, XTGETTCAP and the progress-bar escapes all arrive by the same route
/// and none of them is a clipboard write; a blacklist would have to grow
/// with every nvim release, so nothing unrecognized passes.
#[test]
fn an_unrecognized_ui_send_payload_is_dropped() {
    let mut m = model();
    for content in ["\x1b[c", "\x1bP+q5463\x1b\\", "\x1b]9;4;1;40\x1b\\"] {
        let effects = update(
            &mut m,
            Msg::Redraw(vec![UiEvent::UiSend {
                content: content.to_string(),
            }]),
        );
        assert!(
            effects.is_empty(),
            "{content:?} must be dropped, got {effects:?}"
        );
    }
}

/// A well-formed frame is not an inert one. Both payloads below satisfy
/// `OSC 52 ; {selection} ; {payload} {terminator}` by their delimiters alone
/// while smuggling a query the terminal executes once it abandons the OSC
/// string at the bare `ESC` -- the reply lands on view's stdin as typed text,
/// the one outcome the whitelist exists to prevent.
#[test]
fn a_ui_send_query_smuggled_inside_a_clipboard_write_is_dropped() {
    let mut m = model();
    for content in [
        "\x1b]52;c;aGk=\x1b[5n\x07",
        "\x1b]52;\x1b[c;aGk=\x07",
        "\x1b]52;c;? \x1b\\",
    ] {
        let effects = update(
            &mut m,
            Msg::Redraw(vec![UiEvent::UiSend {
                content: content.to_string(),
            }]),
        );
        assert!(
            effects.is_empty(),
            "{content:?} hides a query and must be dropped whole, got {effects:?}"
        );
    }
}

/// One `nvim_ui_send` payload may carry several sequences, so position must
/// not decide: a write is no less a write for sitting behind a read query,
/// and a second write is not a duplicate of the first.
#[test]
fn every_clipboard_write_in_one_payload_is_forwarded_whatever_precedes_it() {
    let mut m = model();
    const BEHIND_A_QUERY: &str = "\x1b]52;c;?\x1b\\\x1b]52;c;aGk=\x1b\\";
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::UiSend {
            content: BEHIND_A_QUERY.to_string(),
        }]),
    );
    assert!(
        matches!(&effects[..], [
            Effect::ClipboardQuery { register: '+' },
            Effect::TermWrite { bytes },
            Effect::ClipboardStore { .. },
        ] if bytes == b"\x1b]52;c;aGk=\x1b\\"),
        "the write behind the query must still be found, got {effects:?}"
    );

    const TWO_WRITES: &str = "\x1b]52;c;aGk=\x1b\\\x1b]52;p;Ynll\x07";
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::UiSend {
            content: TWO_WRITES.to_string(),
        }]),
    );
    assert!(
        matches!(&effects[..], [
            Effect::TermWrite { bytes: first },
            Effect::ClipboardStore { register: '+', text: first_text },
            Effect::TermWrite { bytes: second },
            Effect::ClipboardStore { register: '*', text: second_text },
        ] if first == b"\x1b]52;c;aGk=\x1b\\" && second == b"\x1b]52;p;Ynll\x07"
            && first_text == "hi" && second_text == "bye"),
        "both writes must reach the terminal, each with its own register's copy, \
         got {effects:?}"
    );
}

/// The two shapes that share the `]52;` prefix with a query but are not
/// one. Nothing longer than a bare `?` is a read query -- `? ` is what
/// `osc52_write_at`'s old payload-equality check let slip -- and neither is
/// a write, so both must still be dropped whole rather than answered.
#[test]
fn only_a_bare_question_mark_payload_is_a_read_query() {
    let mut m = model();
    for content in ["\x1b]52;c;? \x1b\\", "\x1b]52;c;?\x1b[5n\x07"] {
        let effects = update(
            &mut m,
            Msg::Redraw(vec![UiEvent::UiSend {
                content: content.to_string(),
            }]),
        );
        assert!(
            effects.is_empty(),
            "{content:?} is neither a query nor a write and must be dropped, got {effects:?}"
        );
    }
}

/// The terminal still gets exactly what nvim formed even when the payload
/// is not text -- nvim buffers hold arbitrary bytes, so a yank out of a
/// latin-1 file lands here -- and the register is updated anyway, lossily.
/// Skipping the store instead leaves the shadow describing the copy before
/// this one, so the next `"+p` silently pastes the yank before last: a
/// wrong answer nothing marks as wrong, which is worse than a visibly
/// approximate one.
#[test]
fn a_clipboard_write_whose_payload_is_not_text_reaches_the_terminal_and_still_stores() {
    let mut m = model();
    // base64 for 0xff 0xfe 0xfd, which is not valid UTF-8
    const ESCAPE: &str = "\x1b]52;c;//79\x1b\\";
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::UiSend {
            content: ESCAPE.to_string(),
        }]),
    );
    assert!(
        matches!(
            &effects[..],
            [
                Effect::TermWrite { bytes },
                Effect::ClipboardStore { register: '+', text },
            ] if bytes == ESCAPE.as_bytes() && text == "\u{fffd}\u{fffd}\u{fffd}"
        ),
        "expected the escape verbatim and a lossy store beside it, got {effects:?}"
    );
}

/// A payload inside the base64 alphabet that is not base64 all the same (a
/// truncated quad). No terminal can act on it, and forwarding it alone
/// would leave the register describing the previous copy -- the same silent
/// stale paste the lossy store above exists to prevent, reached by the
/// other door. Dropped whole instead.
#[test]
fn a_clipboard_write_whose_payload_is_not_decodable_is_dropped_whole() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::UiSend {
            content: "\x1b]52;c;aGVsbG8\x1b\\".to_string(),
        }]),
    );
    assert!(
        effects.is_empty(),
        "a payload that cannot decode must reach neither the terminal nor \
         the register, got {effects:?}"
    );
}

#[test]
fn a_late_capability_answer_repaints_at_the_tier_it_resolved() {
    let mut m = model();
    m.caps = crate::model::TermCaps::from_probe(false, false, false);
    m.dirty = false;
    let full = crate::model::TermCaps::from_probe(true, true, true);
    let effects = update(&mut m, Msg::CapsUpgraded(full));
    assert_eq!(
        m.caps, full,
        "the capabilities the terminal finally answered for are the ones every \
         later frame is painted at"
    );
    assert!(
        m.dirty,
        "the frame on screen was painted at the capabilities this answer \
         supersedes -- borders, palette and the synchronized bracket all read \
         off them -- so nothing but a repaint puts the session at the tier it \
         just resolved"
    );
    assert!(
        effects.is_empty(),
        "a terminal capability is nothing to ask the engine about: {effects:?}"
    );
}

#[test]
fn resize_marks_the_model_dirty_so_the_new_area_is_actually_painted() {
    let mut m = model();
    m.dirty = false;
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 120,
            height: 40,
        },
    );
    assert!(
        m.dirty,
        "a resize changes the paint area, so the frontend must repaint on its own \
             rather than waiting for an engine redraw that a clamped grid_target may never produce"
    );
}

#[test]
fn resize_produces_try_resize_effect() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::Resized {
            width: 120,
            height: 40,
        },
    );
    assert!(matches!(
        &effects[..],
        [Effect::Rpc(RpcCall::TryResize {
            width: 120,
            height: 40
        })]
    ));
}

// fixtures below are shaped from crates/view-engine/src/ui_events.rs's
// decode test fixtures, which are themselves copied from the live
// capture at ~/.claude/tmp/capture-*.log (see that module's tests for
// the raw wire fixtures); these tests exercise state application only, not
// decoding.

#[test]
fn mode_events_update_state_without_dirty() {
    use crate::events::ModeInfo;
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::ModeInfoSet {
                cursor_style_enabled: true,
                modes: vec![
                    ModeInfo {
                        name: "normal".into(),
                        cursor_shape: "block".into(),
                        ..ModeInfo::default()
                    },
                    ModeInfo {
                        name: "insert".into(),
                        cursor_shape: "vertical".into(),
                        cell_percentage: 25,
                        ..ModeInfo::default()
                    },
                ],
            },
            UiEvent::ModeChange {
                mode: "insert".into(),
                mode_idx: 1,
            },
        ]),
    );
    assert!(effects.is_empty());
    assert!(!m.dirty, "mode events alone must not request paint");
    assert!(m.engine.mode.cursor_style_enabled);
    assert_eq!(m.engine.mode.current, "insert");
    assert_eq!(
        m.engine
            .mode
            .active_cursor()
            .map(|c| c.cursor_shape.as_str()),
        Some("vertical")
    );
}

#[test]
fn mode_state_active_cursor_is_none_before_mode_info_set() {
    let m = model();
    assert!(m.engine.mode.active_cursor().is_none());
}

#[test]
fn cmdline_show_pos_hide_set_and_clear_state() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineShow {
            content: vec![(0, "q".into())],
            pos: 1,
            firstc: ":".into(),
            prompt: "".into(),
            indent: 0,
            level: 1,
        }]),
    );
    assert!(!m.dirty);
    let cmdline = m.engine.cmdline.as_ref().expect("cmdline must be set");
    assert_eq!(cmdline.content, vec![(0, "q".to_string())]);
    assert_eq!(cmdline.firstc, ":");

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlinePos { pos: 2, level: 1 }]),
    );
    assert_eq!(m.engine.cmdline.as_ref().unwrap().pos, 2);

    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }]));
    assert!(m.engine.cmdline.is_none());
}

#[test]
fn a_confirm_questions_toast_lives_exactly_as_long_as_the_prompt_does() {
    // the event order is nvim 0.12.4's own, observed over a real RPC
    // session driving `confirm('Save changes?', "&Yes\n&No")`: the
    // question arrives once as msg_show, the answer line separately as
    // cmdline_show, and a key answering none of the choices re-arms the
    // prompt with cmdline_hide + cmdline_show and NO second msg_show.
    let mut m = model();
    let prompt = || UiEvent::CmdlineShow {
        content: vec![],
        pos: 0,
        firstc: String::new(),
        prompt: "[Y]es, (N)o: ".into(),
        indent: 0,
        level: 1,
    };
    let question = || UiEvent::MsgShow {
        kind: "confirm".into(),
        content: vec![(0, "Save changes?".into())],
        replace_last: false,
    };

    let _ = update(&mut m, Msg::Redraw(vec![question(), UiEvent::Flush]));
    let _ = update(&mut m, Msg::Redraw(vec![prompt(), UiEvent::Flush]));
    assert_eq!(shown(&m), vec!["Save changes?"]);

    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "q".into(),
        }),
    );
    assert_eq!(
        shown(&m),
        vec!["Save changes?"],
        "a key the prompt refuses must not take the question away with it"
    );

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }, UiEvent::Flush]),
    );
    let _ = update(&mut m, Msg::Redraw(vec![prompt(), UiEvent::Flush]));
    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".into(),
        }),
    );
    assert_eq!(shown(&m), vec!["Save changes?"]);

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }, UiEvent::Flush]),
    );
    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "j".into(),
        }),
    );
    assert!(
        shown(&m).is_empty(),
        "with the prompt closed the question is ordinary transient text"
    );
}

/// The message lines a four-row message area would paint, joined per row --
/// what the user can actually read, rather than what the entry list holds.
fn shown(m: &Model) -> Vec<String> {
    m.engine
        .messages
        .visible_lines(40)
        .into_iter()
        .map(|spans| spans.into_iter().map(|s| s.text).collect::<String>())
        .collect()
}

/// The `msg_show` half of nvim's confirm-class prompt, as
/// `docs/prompt-overlay-wire-capture.md` section 1 captured it.
fn confirm_question() -> UiEvent {
    UiEvent::MsgShow {
        kind: "confirm".into(),
        content: vec![(0, "Save changes?".into())],
        replace_last: false,
    }
}

/// Its paired `cmdline_show`, which carries the choices.
fn confirm_choices() -> UiEvent {
    UiEvent::CmdlineShow {
        content: vec![],
        pos: 0,
        firstc: String::new(),
        prompt: "[Y]es, (N)o: ".into(),
        indent: 0,
        level: 1,
    }
}

#[test]
fn a_cancelled_prompt_retires_on_the_cmdline_hide_that_key_causes() {
    // the ordering a real session has: view forwards the cancel, and the
    // `cmdline_hide` it caused comes back afterwards. The box goes with
    // that event -- pressing something else to make it leave is a
    // cancelled question sitting over the buffer until the user happens to
    // touch the keyboard again.
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![confirm_question(), UiEvent::Flush]),
    );
    let _ = update(&mut m, Msg::Redraw(vec![confirm_choices(), UiEvent::Flush]));
    assert!(
        matches!(
            m.overlays().last().map(|ov| &ov.kind),
            Some(OverlayKind::Prompt(_))
        ),
        "the confirm must be on screen before it can be cancelled"
    );
    m.note_frame_painted();

    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".into(),
        }),
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }, UiEvent::Flush]),
    );
    assert!(
        m.overlays().is_empty(),
        "the cancelled prompt must leave on its own cmdline_hide"
    );
    assert!(
        shown(&m).is_empty(),
        "and the question goes with it, or the box is traded for a toast \
         reading the same words: {:?}",
        shown(&m)
    );
}

#[test]
fn a_tree_prompt_reply_takes_the_question_with_the_box() {
    // the other resolution channel: a `vim.fn.input()` the tree asked
    // answers over its own RPC reply, which lands before any `cmdline_hide`
    // view can attribute. Both channels close through `dismiss_top_prompt`,
    // so both drop the question -- a reply that popped only the overlay
    // left "New file: " sitting over the buffer as a toast.
    let (mut m, generation) = model_with_open_tree();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::MsgShow {
                kind: "confirm".into(),
                content: vec![(0, "New file: ".into())],
                replace_last: false,
            },
            UiEvent::Flush,
        ]),
    );
    let _ = update(&mut m, Msg::Redraw(vec![confirm_choices(), UiEvent::Flush]));
    assert!(
        matches!(
            m.overlays().last().map(|ov| &ov.kind),
            Some(OverlayKind::Prompt(_))
        ),
        "the create prompt must be on screen before the reply resolves it"
    );

    let _ = update(
        &mut m,
        Msg::TreeCreatePromptReply {
            generation,
            name: None,
        },
    );
    assert!(
        !m.overlays()
            .iter()
            .any(|ov| matches!(ov.kind, OverlayKind::Prompt(_))),
        "the reply retires the box, leaving the tree it was asked from"
    );
    assert!(
        shown(&m).is_empty(),
        "and the question with it: {:?}",
        shown(&m)
    );
}

#[test]
fn a_cmdline_hide_before_any_key_of_ours_leaves_the_prompt_for_the_next_key() {
    // the other ordering: the hide arrives with no key of view's behind it
    // -- nvim's own Lua answering its own question -- which is
    // indistinguishable on the wire from the re-arm an unmatched key
    // produces. Retiring on it would take a live question off the screen,
    // so this one waits for the keystroke that proves the cmdline stayed
    // closed. Pinned beside the case above so a change that collapses the
    // two has to say which of them it broke.
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![confirm_question(), UiEvent::Flush]),
    );
    let _ = update(&mut m, Msg::Redraw(vec![confirm_choices(), UiEvent::Flush]));

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }, UiEvent::Flush]),
    );
    assert!(
        matches!(
            m.overlays().last().map(|ov| &ov.kind),
            Some(OverlayKind::Prompt(_))
        ),
        "a hide view sent no answer for could be a re-arm, so the box stays"
    );

    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "j".into(),
        }),
    );
    assert!(
        m.overlays().is_empty(),
        "and the next key retires it, so it cannot linger either way"
    );
}

#[test]
fn a_second_distinct_confirm_replaces_the_first_with_no_intervening_keystroke() {
    // nvim's own Lua can resolve one confirm and immediately raise a
    // second, distinct one before the overlay ever sees a keystroke --
    // routine in plugin bootstraps. A genuine re-arm of the SAME
    // question never sends a second msg_show at all (see
    // docs/prompt-overlay-wire-capture.md, section 1), so a msg_show
    // arriving while a Prompt overlay is already open always names a
    // distinct question, never the open one.
    let mut m = model();
    let msg_show = |text: &str| UiEvent::MsgShow {
        kind: "confirm".into(),
        content: vec![(0, text.into())],
        replace_last: false,
    };
    let cmdline_show = |prompt: &str| UiEvent::CmdlineShow {
        content: vec![],
        pos: 0,
        firstc: String::new(),
        prompt: prompt.into(),
        indent: 0,
        level: 1,
    };
    let prompt_view = |m: &Model| match m.overlays().last().map(|ov| &ov.kind) {
        Some(OverlayKind::Prompt(p)) => Some(p.view()),
        _ => None,
    };

    let _ = update(
        &mut m,
        Msg::Redraw(vec![msg_show("Save changes?"), UiEvent::Flush]),
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![cmdline_show("[Y]es, (N)o: "), UiEvent::Flush]),
    );
    let first = prompt_view(&m).expect("a prompt overlay must open on the first confirm");
    assert_eq!(first.message, "Save changes?");
    assert_eq!(first.choices, vec!["Yes".to_string(), "No".to_string()]);

    // #1 resolves and #2 arrives in the same redraw batch, with no
    // Msg::Key between them -- the shape a Lua-driven bootstrap sends.
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::CmdlineHide { level: 1 },
            msg_show("Discard changes?"),
            cmdline_show("[D]iscard, (C)ancel: "),
            UiEvent::Flush,
        ]),
    );

    let second =
        prompt_view(&m).expect("the overlay must stay open, now answering the new question");
    assert_eq!(
        second.message, "Discard changes?",
        "the overlay must show #2's message, not #1's stale one"
    );
    assert_eq!(
        second.choices,
        vec!["Discard".to_string(), "Cancel".to_string()],
        "and #2's choices, coherent with #2's message"
    );
}

#[test]
fn a_confirms_box_grows_when_its_choices_arrive_wider_than_its_question() {
    // the question and the choices land in two separate wire events, so a
    // box sized once at msg_show time truncates every confirm whose widest
    // label outruns its question -- which is most of them
    let mut m = Model::with_term_size(80, 24);
    let msg_show = |text: &str| UiEvent::MsgShow {
        kind: "confirm".into(),
        content: vec![(0, text.into())],
        replace_last: false,
    };
    let cmdline_show = |prompt: &str| UiEvent::CmdlineShow {
        content: vec![],
        pos: 0,
        firstc: String::new(),
        prompt: prompt.into(),
        indent: 0,
        level: 1,
    };
    let width = |m: &Model| {
        m.overlays()
            .last()
            .map(|ov| ov.geometry.rect(80, 24).width)
            .expect("a prompt overlay must be open")
    };

    let _ = update(&mut m, Msg::Redraw(vec![msg_show("Save?"), UiEvent::Flush]));
    let question_only = width(&m);

    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            cmdline_show("[R]eload the buffer, (C)ancel: "),
            UiEvent::Flush,
        ]),
    );
    assert!(
        width(&m) > question_only,
        "the box must re-size when the choices arrive, not stay at the \
         question's {question_only} cells"
    );
    // "> Reload the buffer" is 19 cells, plus a border and a pad each side
    assert!(
        width(&m) >= 23,
        "the widest choice row must fit inside the box's interior"
    );

    // a confirm whose labels outrun the share is capped by it, not allowed
    // to grow past the fraction of the terminal an overlay may claim
    let long = "y".repeat(200);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::CmdlineHide { level: 1 },
            msg_show("Save?"),
            cmdline_show(&format!("[Y]{long}, (N)o: ")),
            UiEvent::Flush,
        ]),
    );
    assert_eq!(
        width(&m),
        48,
        "past its content cap the box stops at its 60% share of 80 cells"
    );
}

#[test]
fn cmdline_pos_without_prior_show_is_a_noop() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlinePos { pos: 3, level: 1 }]),
    );
    assert!(m.engine.cmdline.is_none());
}

#[test]
fn msg_show_appends_and_replace_last_overwrites() {
    let mut m = started_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "echomsg".into(),
            content: vec![(73, "first".into())],
            replace_last: false,
        }]),
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "echomsg".into(),
            content: vec![(73, "second".into())],
            replace_last: false,
        }]),
    );
    assert_eq!(m.engine.messages.entries.len(), 2);

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "echomsg".into(),
            content: vec![(73, "replaced".into())],
            replace_last: true,
        }]),
    );
    assert_eq!(m.engine.messages.entries.len(), 2);
    assert_eq!(
        m.engine.messages.entries.last().unwrap().content(),
        vec![(73, "replaced".to_string())]
    );

    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::MsgClear]));
    assert!(m.engine.messages.entries.is_empty());
}

/// A model showing one sticky `emsg` toast, in whichever nvim mode
/// `mode` names, with the flush that painted it already recorded so the
/// transient-dismissal pass has a real generation to compare against.
fn model_showing_a_sticky_error(mode: &str) -> Model {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::ModeChange {
                mode: mode.to_string(),
                mode_idx: 0,
            },
            UiEvent::MsgShow {
                kind: "emsg".into(),
                content: vec![(0, "E492: Not an editor command: bogus".into())],
                replace_last: false,
            },
            UiEvent::Flush,
        ]),
    );
    m.dirty = false;
    m
}

fn press(m: &mut Model, notation: &str) -> Vec<Effect> {
    update(
        m,
        Msg::Key(Key {
            notation: notation.to_string(),
        }),
    )
}

#[test]
fn a_sticky_error_outlives_every_incidental_key() {
    // an error a motion could wipe is an error the user never got to read;
    // only a deliberate gesture may take it away
    for notation in ["j", "i", "x", "<CR>", "<C-w>"] {
        let mut m = model_showing_a_sticky_error("normal");
        let _ = press(&mut m, notation);
        assert_eq!(
            visible_texts(&m).len(),
            1,
            "{notation} must leave the standing error alone: {:?}",
            visible_texts(&m)
        );
    }
}

/// The way out cannot depend on the mode reading, because that reading can
/// be wrong for a whole session: `mode_change` carries nvim's cursor-shape
/// mode, and a plugin that borrows `guicursor` can leave it standing at a
/// value `mode()` disagrees with (observed: `replace` at rest, for every
/// launch with noice's cmdline component on). A dismissal gated on it is
/// absent exactly there, so `<Esc>` dismisses whatever the mode says --
/// and still reaches nvim, so leaving the mode is not spent either.
#[test]
fn an_escape_dismisses_a_sticky_error_whatever_mode_nvim_last_reported() {
    for mode in ["normal", "insert", "visual", "cmdline_normal", "operator"] {
        let mut m = model_showing_a_sticky_error(mode);
        let effects = press(&mut m, "<Esc>");
        assert!(
            visible_texts(&m).is_empty(),
            "<Esc> reported as {mode} mode must still take the standing error: {:?}",
            visible_texts(&m)
        );
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"
            ),
            "and must still reach nvim, so the mode is still left: {effects:?}"
        );
    }
}

#[test]
fn a_normal_mode_escape_dismisses_a_sticky_error_and_still_reaches_nvim() {
    let mut m = model_showing_a_sticky_error("normal");

    let effects = press(&mut m, "<Esc>");

    assert!(
        visible_texts(&m).is_empty(),
        "a deliberate <Esc> is the way out of a sticky toast: {:?}",
        visible_texts(&m)
    );
    assert!(
        m.dirty,
        "popping the toast produces no engine redraw, so nothing else would repaint it away"
    );
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"
        ),
        "the key must still reach nvim -- a swallowed <Esc> would drop a pending \
             count or operator the user was cancelling: {effects:?}"
    );
    // the toast box is the transient view of the log; the archive behind
    // :View notifications keeps what was dismissed
    let archived: Vec<String> = m
        .engine
        .toast_history
        .entries()
        .map(|e| e.lines().join(""))
        .collect();
    assert_eq!(
        archived,
        vec!["E492: Not an editor command: bogus".to_string()],
        "a dismissed error must stay readable in the message history"
    );
}

/// `<Esc>` has three consumers -- an entered overlay, a busy-modal, and a
/// sticky toast -- and only the ordering keeps them from spending each
/// other's key: a re-order of `route_key`'s arms that let the toast win
/// would burn the error message on the keystroke the user meant as "leave
/// the panel", with every single-consumer test still green.
#[test]
fn esc_spends_on_the_entered_panel_before_the_sticky_toast() {
    let mut m = model_showing_a_sticky_error("normal");
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    assert!(m.ai_panel().focused, "open claims focus");

    let first = press(&mut m, "<Esc>");

    assert!(
        !m.ai_panel().focused,
        "the first <Esc> un-enters the panel, nothing else"
    );
    assert_eq!(
        visible_texts(&m).len(),
        1,
        "the panel's <Esc> must not spend the toast too: {:?}",
        visible_texts(&m)
    );
    assert!(
        first.is_empty(),
        "un-entering is view-local; the key never reaches nvim while an \
             overlay owns it: {first:?}"
    );

    let second = press(&mut m, "<Esc>");

    assert!(
        visible_texts(&m).is_empty(),
        "with the panel un-entered the next <Esc> dismisses the toast: {:?}",
        visible_texts(&m)
    );
    assert!(
        matches!(
            second.as_slice(),
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"
        ),
        "the dismissing key still reaches nvim unchanged: {second:?}"
    );
}

#[test]
fn an_escape_with_no_toast_up_is_the_bare_keystroke_it_always_was() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::ModeChange {
            mode: "normal".to_string(),
            mode_idx: 0,
        }]),
    );
    m.dirty = false;

    let effects = press(&mut m, "<Esc>");

    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"
        ),
        "the dismissal costs a session with no toast nothing at all: {effects:?}"
    );
    assert!(
        !m.dirty,
        "nothing left the screen, so nothing may ask for a repaint"
    );
}

#[test]
fn a_raised_condition_survives_the_escape_that_clears_an_error_beside_it() {
    // a condition asserts something is *currently true* -- dismissing it
    // would state a falsehood until its raiser noticed and re-raised it
    let mut m = model_showing_a_sticky_error("normal");
    assert!(m
        .engine
        .messages
        .set_native_condition(Some("the engine is not answering")));
    m.dirty = false;

    let _ = press(&mut m, "<Esc>");

    assert_eq!(
        visible_texts(&m),
        vec!["the engine is not answering".to_string()],
        "the error goes, the standing condition stays"
    );
}

/// The conflict notice's rule is every input that reaches the editor, and
/// a key the busy modal eats reaches nothing: the user answering that
/// modal is not reading past a notice standing behind it.
#[test]
fn the_key_that_answers_the_busy_modal_leaves_the_conflict_notice_standing() {
    let family = "view: noice.nvim is using ";
    let mut m = started_model();
    let armed = m
        .engine
        .record_native_notice_sticky_once(family, format!("{family}the cmdline, which view owns."));
    let expiry = armed
        .iter()
        .find_map(|effect| match effect {
            Effect::ScheduleToastExpiry { id, .. } => Some(*id),
            _ => None,
        })
        .expect("a sticky notice is armed with its own reading window");
    // past the window, so the only thing left holding the notice up is the
    // modal in front of it
    let _ = update(&mut m, Msg::ToastExpired { id: expiry });
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    assert!(m.engine_busy().is_some(), "the modal opens past the bound");

    let _ = press(&mut m, "<Esc>");

    assert!(m.engine_busy().is_none(), "the modal takes the key");
    assert!(
        m.engine.has_native_notice(family),
        "the key the modal ate must not also spend the notice behind it"
    );

    let _ = press(&mut m, "j");

    assert!(
        !m.engine.has_native_notice(family),
        "the next input, reaching the editor, takes it"
    );
}

#[test]
fn the_escape_that_answers_the_busy_modal_leaves_the_error_behind_it_standing() {
    // the modal offers <Esc> as its own dismissal, and the standing error is
    // usually the account of why the engine wedged: one keystroke must not
    // spend an answer the user made on a dismissal they did not
    let mut m = model_showing_a_sticky_error("normal");
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    assert!(m.engine_busy().is_some(), "the modal opens past the bound");

    let _ = press(&mut m, "<Esc>");

    assert!(m.engine_busy().is_none(), "the modal takes the key");
    assert!(
        visible_texts(&m).iter().any(|line| line.contains("E492")),
        "the error explaining the wedge must survive its modal: {:?}",
        visible_texts(&m)
    );
    // and the next one, with nothing left to answer, is the dismissal
    let _ = press(&mut m, "<Esc>");
    assert!(
        !visible_texts(&m).iter().any(|line| line.contains("E492")),
        "a second <Esc> with no modal up dismisses as usual: {:?}",
        visible_texts(&m)
    );
}

#[test]
fn tabline_update_sets_current_and_tabs() {
    use crate::events::{TabEntry, TabHandle};
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(2),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "[No Name]".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "[No Name]".into(),
                },
            ],
        }]),
    );
    assert!(!m.dirty);
    let tabline = m.engine.tabline.as_ref().expect("tabline must be set");
    assert_eq!(tabline.current, TabHandle(2));
    assert_eq!(tabline.tabs.len(), 2);
}

#[test]
fn popupmenu_show_select_hide_set_and_clear_state() {
    use crate::events::PmItem;
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::PopupmenuShow {
            items: vec![PmItem {
                word: "foobar".into(),
                ..PmItem::default()
            }],
            selected: 0,
            row: 0,
            col: 11,
            grid: 1,
        }]),
    );
    assert_eq!(m.engine.popupmenu.as_ref().unwrap().selected, 0);

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::PopupmenuSelect { selected: 1 }]),
    );
    assert_eq!(m.engine.popupmenu.as_ref().unwrap().selected, 1);

    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::PopupmenuHide]));
    assert!(m.engine.popupmenu.is_none());
}

#[test]
fn popupmenu_select_without_prior_show_is_a_noop() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::PopupmenuSelect { selected: 0 }]),
    );
    assert!(m.engine.popupmenu.is_none());
}

#[test]
fn resize_target_shrinks_by_chrome_rows_once_more_than_one_tab_is_open() {
    use crate::events::{TabEntry, TabHandle};
    let mut m = model();
    // the row is reserved by the attach that carries the surface, so a
    // model nothing told about one leaves it to nvim
    m.attach_surfaces(crate::native::ext::ALL_MULTIGRID.to_vec());
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "a".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "b".into(),
                },
            ],
        }]),
    );
    let effects = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    assert!(matches!(
        &effects[..],
        [Effect::Rpc(RpcCall::TryResize {
            width: 80,
            height: 23
        })]
    ));
}

#[test]
fn tabline_crossing_the_one_tab_boundary_round_trips_the_reserved_row() {
    use crate::events::{TabEntry, TabHandle};
    let mut m = model();
    // the row is reserved by the attach that carries the surface, so a
    // model nothing told about one leaves it to nvim
    m.attach_surfaces(crate::native::ext::ALL_MULTIGRID.to_vec());
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );

    let opened = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "a".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "b".into(),
                },
            ],
        }]),
    );
    assert!(
        matches!(
            &opened[..],
            [Effect::Rpc(RpcCall::TryResize {
                width: 80,
                height: 23
            })]
        ),
        "opening a second tab must reserve the tabline row: {opened:?}"
    );

    let closed = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![TabEntry {
                tab: TabHandle(1),
                name: "a".into(),
            }],
        }]),
    );
    assert!(
        matches!(
            &closed[..],
            [Effect::Rpc(RpcCall::TryResize {
                width: 80,
                height: 24
            })]
        ),
        "closing back to one tab must release the reserved row: {closed:?}"
    );
}

#[test]
fn tabline_update_within_the_same_tab_count_bucket_emits_no_resize() {
    use crate::events::{TabEntry, TabHandle};
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "a".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "b".into(),
                },
            ],
        }]),
    );
    // renaming a tab (still 2 tabs) never crosses the boundary
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "a-renamed".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "b".into(),
                },
            ],
        }]),
    );
    assert!(effects.is_empty());
}

/// A style change has no rows of its own: the highlight table sits
/// behind every cell's resolved style, so any change to it can restyle
/// the whole screen while no grid cell's text moves. Damage clipped to
/// grid rows alone would repaint whatever row happened to change and
/// leave the rest of the screen in the previous colors.
#[test]
fn a_highlight_change_with_no_grid_change_damages_the_whole_frame() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridResize {
            grid: 1,
            width: 8,
            height: 4,
        }]),
    );
    let _ = m.take_paint_damage();

    for ev in [
        UiEvent::DefaultColorsSet {
            fg: Some(0xF8F8F2),
            bg: Some(0x282A36),
            sp: None,
        },
        UiEvent::HlAttrDefine {
            id: 3,
            fg: Some(0xFF0000),
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        },
        UiEvent::HlGroupSet {
            name: "StatusLine".to_string(),
            hl_id: 3,
        },
    ] {
        let _ = update(&mut m, Msg::Redraw(vec![ev.clone()]));
        assert!(
            m.take_paint_damage().full,
            "{ev:?} must damage every cell, not none of them"
        );
    }

    let generation = m.engine.hl().probe_generation();
    let _ = update(
        &mut m,
        Msg::HlProbeReply {
            generation,
            fg: Some(0xF8F8F2),
            bg: Some(0x282A36),
        },
    );
    assert!(
        m.take_paint_damage().full,
        "an accepted probe reply re-derives the theme and must damage every cell"
    );
}

/// The one write in the highlight table that marks changed without
/// comparing values first, and the state that makes the difference
/// visible: nvim resends the same default colors, so neither colour
/// moves, but the probe generation those colours carry moves anyway and
/// strands a `confirmed` reply that was matching an instant earlier.
/// The derived theme changes with no value in the write itself
/// changing, so a value comparison here would leave the whole screen
/// painted in a theme the model no longer holds.
///
/// Reaching this live needs `nvim_get_hl`'s answer to differ from the
/// `default_colors_set` that opened the same generation, so the state
/// is built from an explicit event sequence rather than left to a
/// live path to happen upon.
#[test]
fn resending_identical_default_colors_still_damages_the_frame() {
    let mut m = model();
    let resend = UiEvent::DefaultColorsSet {
        fg: Some(0xFFFFFF),
        bg: Some(0),
        sp: None,
    };
    let _ = update(&mut m, Msg::Redraw(vec![resend.clone()]));
    let generation = m.engine.hl().probe_generation();
    // the reply disambiguates the wire-ambiguous zero and reports a fg
    // the wire never carried, so the theme it derives is distinguishable
    // from the one the raw wire values derive on their own
    let _ = update(
        &mut m,
        Msg::HlProbeReply {
            generation,
            fg: Some(0xF8F8F2),
            bg: Some(0x123456),
        },
    );
    let before = crate::theme::Theme::from_hl(m.engine.hl());
    let _ = m.take_paint_damage();

    let _ = update(&mut m, Msg::Redraw(vec![resend]));

    assert_eq!(
        (m.engine.hl().default_fg(), m.engine.hl().default_bg()),
        (Some(0xFFFFFF), Some(0)),
        "the resent colours must be identical, or this proves nothing"
    );
    let after = crate::theme::Theme::from_hl(m.engine.hl());
    assert_ne!(
        before, after,
        "the bumped generation strands the matching reply and re-derives the theme"
    );
    assert!(
        m.take_paint_damage().full,
        "a re-derived theme restyles every cell, however little the write itself changed"
    );
}

/// Installing a whole highlight table is a style change like any other:
/// every painted cell resolves through the table, so the frame after
/// the swap must repaint all of them even though no grid row moved.
/// The installed table is drained clean first, so the only thing that
/// can supply the damage is the install itself.
#[test]
fn installing_a_whole_highlight_table_damages_the_frame() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridResize {
            grid: 1,
            width: 8,
            height: 4,
        }]),
    );
    let _ = m.take_paint_damage();

    let mut replacement = crate::hl::HlTable::new();
    replacement.define_attr(
        3,
        HlAttr {
            fg: Some(0x00FF00),
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        },
    );
    assert!(
        replacement.take_dirty(),
        "the replacement must arrive carrying no damage of its own"
    );

    m.engine.replace_hl(replacement);

    assert_eq!(
        m.engine.hl().attr(3).map(|a| a.fg),
        Some(Some(0x00FF00)),
        "the replacement must actually be installed"
    );
    assert!(
        m.take_paint_damage().full,
        "a swapped table restyles every cell on screen at once"
    );
}

/// A first-ever definition of an `hl_id` damages the whole frame the
/// same way a redefinition does, and the pessimism is deliberate: the
/// highlight table holds no record of which ids the painted cells
/// reference, so it cannot tell a definition that restyles nothing from
/// one that restyles cells already on screen resolving that id through
/// the `Normal` fallback. Skipping the mark for an id the table has not
/// seen would trade one whole-frame composite for a silently stale
/// screen wherever nvim's own define-before-use ordering does not hold,
/// which the table cannot check, against a damage contract that
/// over-reports rather than under-reports.
#[test]
fn a_first_definition_of_a_previously_unknown_hl_id_still_damages_the_frame() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridResize {
            grid: 1,
            width: 8,
            height: 4,
        }]),
    );
    let _ = m.take_paint_damage();
    assert!(
        m.engine.hl().attr(12).is_none(),
        "the id must be one the table has never held"
    );

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::HlAttrDefine {
            id: 12,
            fg: Some(0x00FF00),
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            reverse: false,
        }]),
    );

    assert!(
        m.take_paint_damage().full,
        "a first definition may still restyle cells already holding the id"
    );
}

/// The other direction: a definition that changes nothing must not cost
/// a repaint. The value comparison this pins is defensive rather than
/// load-bearing -- the pinned engine was measured never to resend an
/// unchanged definition (see [`HlTable::define_attr`]) -- but an engine
/// that did would turn every resend into a whole-frame repaint, giving
/// back the frames damage clipping exists to save.
#[test]
fn a_highlight_definition_that_changes_nothing_produces_no_damage() {
    let mut m = model();
    let define = UiEvent::HlAttrDefine {
        id: 3,
        fg: Some(0xFF0000),
        bg: None,
        bold: false,
        italic: false,
        underline: false,
        reverse: false,
    };
    let group = UiEvent::HlGroupSet {
        name: "StatusLine".to_string(),
        hl_id: 3,
    };
    let _ = update(&mut m, Msg::Redraw(vec![define.clone(), group.clone()]));
    let _ = m.take_paint_damage();

    let _ = update(&mut m, Msg::Redraw(vec![define, group]));
    let damage = m.take_paint_damage();
    assert!(!damage.full, "an identical redefinition is not a repaint");
    assert!(damage.rows.is_empty(), "and touches no grid row either");
}

#[test]
fn default_colors_set_bumps_generation_and_emits_a_matching_probe_effect() {
    let mut m = model();
    assert_eq!(m.engine.hl().probe_generation(), 0);
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::DefaultColorsSet {
            fg: Some(0xFFFFFF),
            bg: Some(0),
            sp: None,
        }]),
    );
    assert_eq!(m.engine.hl().probe_generation(), 1);
    assert!(matches!(
        effects.as_slice(),
        [
            Effect::Rpc(RpcCall::GetDefaultHl { generation: 1 }),
            Effect::Rpc(RpcCall::GetAccentHl { generation: 1 })
        ]
    ));
}

#[test]
fn a_second_default_colors_set_bumps_generation_again() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::DefaultColorsSet {
            fg: None,
            bg: Some(0),
            sp: None,
        }]),
    );
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::DefaultColorsSet {
            fg: None,
            bg: Some(0x282a36),
            sp: None,
        }]),
    );
    assert_eq!(m.engine.hl().probe_generation(), 2);
    assert!(matches!(
        effects.as_slice(),
        [
            Effect::Rpc(RpcCall::GetDefaultHl { generation: 2 }),
            Effect::Rpc(RpcCall::GetAccentHl { generation: 2 })
        ]
    ));
}

#[test]
fn hl_probe_reply_matching_the_current_generation_is_accepted_and_marks_dirty() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::DefaultColorsSet {
            fg: Some(0x111111),
            bg: Some(0),
            sp: None,
        }]),
    );
    m.dirty = false;
    let effects = update(
        &mut m,
        Msg::HlProbeReply {
            generation: 1,
            fg: Some(0x111111),
            bg: None,
        },
    );
    assert!(effects.is_empty());
    assert!(m.dirty, "an accepted probe reply must trigger a repaint");
    let confirmed = m.engine.hl().confirmed().expect("reply must be recorded");
    assert_eq!(confirmed.generation, 1);
    assert_eq!(confirmed.fg, Some(0x111111));
    assert_eq!(confirmed.bg, None);
}

/// The write-time half of the generation guard: a reply for a
/// superseded generation must never overwrite a newer (or absent)
/// confirmed value, even though nothing else has happened between the
/// two `DefaultColorsSet`s to make the stale reply's arrival implausible
/// on a real connection (out-of-order delivery is not assumed to be
/// impossible, only rare).
#[test]
fn hl_probe_reply_for_a_stale_generation_is_dropped_without_marking_dirty() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::DefaultColorsSet {
            fg: None,
            bg: Some(0),
            sp: None,
        }]),
    );
    // a second DefaultColorsSet bumps the generation to 2 before the
    // generation-1 probe's reply ever arrives
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::DefaultColorsSet {
            fg: None,
            bg: Some(0x282a36),
            sp: None,
        }]),
    );
    m.dirty = false;
    let effects = update(
        &mut m,
        Msg::HlProbeReply {
            generation: 1,
            fg: None,
            bg: None,
        },
    );
    assert!(effects.is_empty());
    assert!(
        !m.dirty,
        "a stale-generation reply must not trigger a repaint"
    );
    assert!(
        m.engine.hl().confirmed().is_none(),
        "a stale-generation reply must not be recorded"
    );
}

/// A colorscheme switch mid-session: `Normal` goes from confirmed
/// transparent to a wire-ambiguous zero that will turn out to be
/// genuinely black, once its own probe replies. Between the switch's
/// `DefaultColorsSet` and that reply, `Theme::from_hl` must keep
/// reading the *old* confirmed value (still transparent) rather than
/// painting the new, not-yet-disambiguated wire zero -- only once the
/// matching reply lands does the theme converge on black.
#[test]
fn colorscheme_switch_to_ambiguous_zero_holds_the_prior_confirmed_value_until_its_own_probe_replies(
) {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::DefaultColorsSet {
            fg: Some(0xF8F8F2),
            bg: Some(0),
            sp: None,
        }]),
    );
    let _ = update(
        &mut m,
        Msg::HlProbeReply {
            generation: 1,
            fg: Some(0xF8F8F2),
            bg: None,
        },
    );
    assert_eq!(crate::theme::Theme::from_hl(m.engine.hl()).bg, None);

    // the colorscheme switch: a second DefaultColorsSet, still an
    // ambiguous wire zero, bumps the generation and starts a fresh probe
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::DefaultColorsSet {
            fg: Some(0xFFFFFF),
            bg: Some(0),
            sp: None,
        }]),
    );
    assert_eq!(
        crate::theme::Theme::from_hl(m.engine.hl()).bg,
        None,
        "must keep the prior confirmed transparent value while the new probe is in flight"
    );

    let _ = update(
        &mut m,
        Msg::HlProbeReply {
            generation: 2,
            fg: Some(0xFFFFFF),
            bg: Some(0),
        },
    );
    assert_eq!(
        crate::theme::Theme::from_hl(m.engine.hl()).bg,
        Some(0),
        "must converge on the new theme's genuinely-black bg once its probe replies"
    );
}

#[test]
fn an_unregistered_invoke_says_so_rather_than_going_quiet() {
    // every registered picker verb (files/buffers/grep) now has a real
    // handler, so a feature+verb the registry has never heard of is the
    // only way left to exercise this "must not go quiet" contract
    // end-to-end; the sibling test below locks the wording for the
    // still-real "registered but unhandled" branch directly
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "wat".to_string(),
            verb: "huh".to_string(),
        },
    );
    assert!(
        matches!(effects.as_slice(), [Effect::ScheduleToastExpiry { .. }]),
        "an unrecognized invoke must not talk to the engine, only schedule \
             its own notice's expiry through the same choke point every other \
             locally-synthesized notice uses: {effects:?}"
    );
    let entry = m
        .engine
        .messages
        .entries
        .last()
        .expect("the invoke must reach the user through the message surface");
    let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
    assert!(
        text.contains("picker files"),
        "an unrecognized invoke must fall back to the usage line, not go quiet, \
             got {text:?}"
    );
    assert!(
        text.starts_with(":View "),
        "the usage line opens with the ex-command itself, never a `view: ` \
             prefix stuttering into `view: :View ...`, got {text:?}"
    );
    assert!(m.dirty, "the notice must be painted without another event");
    assert!(
        m.overlays().is_empty(),
        "no overlay exists to open yet: an invoke must not push one"
    );
}

#[test]
fn a_registered_verb_with_no_handler_yet_would_name_what_was_invoked() {
    // no registry entry is currently unhandled (picker answers all
    // three of its own), so this exercises `feature_invoke_notice`
    // directly rather than through a real, presently-unreachable
    // registry gap; it stands ready for the next feature that lands a
    // registry row before its own update() handler
    let text = feature_invoke_notice("tree", "open", true);
    assert_eq!(text, "view: no handler for tree open in this build");
}

#[test]
fn a_feature_invoke_while_a_blocked_prompt_is_topmost_does_not_steal_focus() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "confirm".into(),
            content: vec![(0, "test".into())],
            replace_last: false,
        }]),
    );
    let prompt_id = match m.focus() {
        Focus::Native(id) => id,
        other => unreachable!("MsgShow must open a Prompt overlay: {other:?}"),
    };
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(OverlayKind::Prompt(_))
    ));

    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    assert!(
        matches!(effects.as_slice(), [Effect::PickerQuery { .. }]),
        "opening beneath the prompt must still issue the picker's first \
             query: {effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Native(prompt_id),
        "a picker opening while a blocked prompt is topmost must not \
             steal its focus"
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "the picker must open beneath the prompt, not replace it"
    );
    assert!(
        matches!(m.overlays()[0].kind, OverlayKind::Picker(_)),
        "the picker must sit beneath the prompt on the stack: {:?}",
        m.overlays()
    );
    assert!(
        matches!(m.overlays()[1].kind, OverlayKind::Prompt(_)),
        "the prompt must remain topmost: {:?}",
        m.overlays()
    );
    assert!(
        m.picker_mut().is_some(),
        "the picker must still be reachable so a streamed reply can \
             reach it even while the prompt holds focus"
    );
}

#[test]
fn bare_ai_on_a_trusted_model_toggles_the_panel() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    assert!(
        matches!(m.overlays().last().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "a bare `ai` invoke on a trusted project must resolve to the \
             feature's canonical `toggle` verb and open the panel: {:?}",
        m.overlays()
    );
}

#[test]
fn bare_ai_on_an_untrusted_model_opens_the_trust_prompt_and_the_redispatch_opens_the_panel_once_trusted(
) {
    let mut m = model();
    assert!(!m.ai_trusted);
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Prompt(_))
        ),
        "a bare `ai` invoke on an untrusted project must still gate on \
             trust: {:?}",
        m.overlays()
    );
    m.note_frame_painted();
    let key_effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".to_string(),
        }),
    );
    let verb = match key_effects.as_slice() {
        [Effect::AiTrustSet {
            trusted: true,
            verb,
            ..
        }] => verb.clone(),
        other => panic!("expected one AiTrustSet{{trusted: true}}, got {other:?}"),
    };
    assert_eq!(
        verb, "toggle",
        "the trust prompt's pending re-dispatch must carry the resolved \
             `toggle` verb, not the empty one that reached the \"needs a \
             feature and a verb\" notice in the shipped regression"
    );
    let _ = update(
        &mut m,
        Msg::AiTrustResolved {
            trusted: true,
            verb,
        },
    );
    assert!(
        matches!(m.overlays().last().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "the trusted re-dispatch must open the panel, not fall back to the \
             discoverability notice: {:?}",
        m.overlays()
    );
}

#[test]
fn bare_picker_opens_the_files_picker() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: String::new(),
        },
    );
    assert!(
        matches!(effects.as_slice(), [Effect::PickerQuery { .. }]),
        "a bare `picker` invoke must resolve to its canonical `files` verb \
             and issue the picker's first query: {effects:?}"
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Picker(_))
        ),
        "a bare `picker` invoke must open the files picker: {:?}",
        m.overlays()
    );
}

#[test]
fn an_unknown_feature_with_no_verb_still_gets_the_notice() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "wat".to_string(),
            verb: String::new(),
        },
    );
    assert!(
        matches!(effects.as_slice(), [Effect::ScheduleToastExpiry { .. }]),
        "an unknown feature with no verb must still only schedule the \
             notice's expiry, never open anything: {effects:?}"
    );
    assert!(
        m.overlays().is_empty(),
        "no overlay exists for an unrecognized feature: {:?}",
        m.overlays()
    );
    let entry = m
        .engine
        .messages
        .entries
        .last()
        .expect("the invoke must reach the user through the message surface");
    let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
    assert!(
        text.starts_with(":View "),
        "an unresolvable feature must still fall to the usage line, not \
             the bare-`:View` discoverability reopen: {text:?}"
    );
}

#[test]
fn an_untrusted_ai_invoke_opens_the_trust_prompt_instead_of_going_further() {
    let mut m = model();
    assert!(!m.ai_trusted);
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    assert!(
        effects.is_empty(),
        "opening the trust prompt issues no effect of its own: {effects:?}"
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Prompt(_))
        ),
        "an untrusted ai invoke must open a Prompt overlay: {:?}",
        m.overlays()
    );
    assert!(m.dirty);
}

#[test]
fn an_ai_invoke_while_disabled_gets_a_notice_and_never_opens_the_trust_prompt() {
    let mut m = model();
    m.ai_enabled = false;
    m.ai_trusted = true; // disabled must still short-circuit ahead of trust
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        m.overlays().is_empty(),
        "a disabled feature must open nothing at all: {:?}",
        m.overlays()
    );
    assert!(
        !effects.is_empty(),
        "the notice must reach the engine as an effect"
    );
    assert!(m.dirty);
    assert!(
        visible_texts(&m).iter().any(|t| t.contains("ai.enabled")),
        "the notice must name the config line that turns the feature back on: {:?}",
        visible_texts(&m)
    );
}

#[test]
fn an_ai_invoke_with_the_default_model_reaches_the_trust_gate_not_the_disabled_notice() {
    let mut m = model();
    assert!(m.ai_enabled, "ai_enabled must default to true");
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Prompt(_))
        ),
        "the default (enabled, untrusted) model must still reach the trust \
             prompt exactly as before this round: {:?}",
        m.overlays()
    );
}

#[test]
fn a_trusted_ai_invoke_never_opens_the_trust_prompt() {
    let mut m = model();
    m.ai_trusted = true;
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        m.overlays()
            .iter()
            .all(|o| !matches!(o.kind, OverlayKind::Prompt(_))),
        "a trusted project must never see the gate again this session: {:?}",
        m.overlays()
    );
    assert!(
        matches!(m.overlays().last().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "a trusted ai invoke must reach the panel toggle rather than \
             reopening the gate: {:?}",
        m.overlays()
    );
    assert!(
        effects.is_empty(),
        "opening the agent panel issues no effect of its own: {effects:?}"
    );
}

#[test]
fn a_second_ai_invoke_before_answering_replaces_the_prompt_rather_than_stacking() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    assert_eq!(
        m.overlays().len(),
        1,
        "a second ai invoke must replace the open trust prompt in place, \
             not stack a second one: {:?}",
        m.overlays()
    );
}

#[test]
fn an_ai_invoke_while_a_blocked_prompt_is_topmost_does_not_steal_focus() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "confirm".into(),
            content: vec![(0, "test".into())],
            replace_last: false,
        }]),
    );
    let prompt_id = match m.focus() {
        Focus::Native(id) => id,
        other => unreachable!("MsgShow must open a Prompt overlay: {other:?}"),
    };
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    assert_eq!(
        m.focus(),
        Focus::Native(prompt_id),
        "the trust prompt must not steal focus from a blocked engine prompt"
    );
    assert_eq!(m.overlays().len(), 2, "both prompts must remain open");
}

/// The dedup path `an_ai_invoke_while_a_blocked_prompt_is_topmost_does_not_steal_focus`
/// does not cover: with a blocked engine prompt still topmost, a *second*
/// `ai` invoke must find and replace the trust prompt sitting beneath it,
/// not stack a third overlay -- `focused_overlay_mut` alone names the
/// engine prompt in this state, so a dedup check keyed to focus would miss
/// the trust prompt entirely and insert a duplicate under the same
/// blocked-prompt-keeps-focus rule every time.
#[test]
fn a_second_ai_invoke_while_a_blocked_prompt_is_topmost_still_replaces_in_place() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "confirm".into(),
            content: vec![(0, "test".into())],
            replace_last: false,
        }]),
    );
    let prompt_id = match m.focus() {
        Focus::Native(id) => id,
        other => unreachable!("MsgShow must open a Prompt overlay: {other:?}"),
    };
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "the trust prompt must have inserted beneath the blocked engine prompt"
    );
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    assert_eq!(
        m.focus(),
        Focus::Native(prompt_id),
        "the blocked engine prompt must keep focus across the second invoke too"
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "a second ai invoke while a blocked prompt is topmost must replace the \
             trust prompt beneath it, not stack a third overlay: {:?}",
        m.overlays()
    );
}

#[test]
fn answering_yes_on_the_trust_prompt_emits_ai_trust_set_true_and_closes_it() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "panel".to_string(),
        },
    );
    m.note_frame_painted();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".to_string(),
        }),
    );
    match effects.as_slice() {
        [Effect::AiTrustSet {
            project_root,
            trusted: true,
            verb,
        }] => {
            assert_eq!(project_root, &m.cwd);
            assert_eq!(
                verb, "panel",
                "the pending FeatureInvoke's verb must carry through unopened"
            );
        }
        other => panic!("expected one AiTrustSet{{trusted: true}}, got {other:?}"),
    }
    assert!(
        m.overlays().is_empty(),
        "the trust prompt must close once answered"
    );
}

#[test]
fn a_bare_cr_selects_the_bracketed_yes_default() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    m.note_frame_painted();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<CR>".to_string(),
        }),
    );
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::AiTrustSet { trusted: true, .. }]
        ),
        "<CR> must select the bracketed Yes default: {effects:?}"
    );
}

#[test]
fn answering_no_on_the_trust_prompt_emits_ai_trust_set_false() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    m.note_frame_painted();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "n".to_string(),
        }),
    );
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::AiTrustSet { trusted: false, .. }]
        ),
        "expected AiTrustSet{{trusted: false}}, got {effects:?}"
    );
    assert!(m.overlays().is_empty());
}

#[test]
fn esc_on_the_trust_prompt_declines_it_too() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    m.note_frame_painted();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".to_string(),
        }),
    );
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::AiTrustSet { trusted: false, .. }]
        ),
        "<Esc> must decline the same as an explicit No: {effects:?}"
    );
    assert!(m.overlays().is_empty());
}

fn permission_option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
    PermissionOption {
        option_id: id.to_string(),
        name: id.to_string(),
        kind,
    }
}

fn permission_requested_msg(request_id: u64, options: Vec<PermissionOption>) -> Msg {
    Msg::Ai(crate::native::ai_event::AiEvent::PermissionRequested {
        request_id,
        tool_call_id: "call_1".to_string(),
        title: None,
        tool_kind: Some("edit".to_string()),
        options,
    })
}

fn everyday_options() -> Vec<PermissionOption> {
    vec![
        permission_option("allow-once", PermissionOptionKind::AllowOnce),
        permission_option("allow-always", PermissionOptionKind::AllowAlways),
        permission_option("reject-once", PermissionOptionKind::RejectOnce),
    ]
}

/// The other shape an agent offers: the two refusals beside a single allow.
fn refusing_options() -> Vec<PermissionOption> {
    vec![
        permission_option("allow-once", PermissionOptionKind::AllowOnce),
        permission_option("reject-once", PermissionOptionKind::RejectOnce),
        permission_option("reject-always", PermissionOptionKind::RejectAlways),
    ]
}

/// A model with one outstanding permission request and the panel both open
/// and focused -- the real, reachable path: an explicit user `open` invoke
/// (which is what claims focus, see `AiPanelState::focused`'s own doc)
/// followed by the request arriving. Built entirely through `update()`
/// rather than poking `pending_permission` in directly, so this fixture
/// cannot silently drift from what production dispatch actually produces.
fn pending_permission_model() -> Model {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    let _ = update(&mut m, permission_requested_msg(7, everyday_options()));
    m.note_frame_painted();
    m
}

/// The other reachable shape: a request arrives with the panel closed, so
/// it auto-opens (see `update::ai::on_ai_event`'s `PermissionRequested`
/// arm) without taking focus. Distinct from [`pending_permission_model`]
/// on purpose -- proving the guard in `route_key` needs both a focused and
/// an unfocused pending-permission state to intercept a key in one and let
/// it through in the other.
fn auto_opened_permission_model() -> Model {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(&mut m, permission_requested_msg(7, everyday_options()));
    m.note_frame_painted();
    m
}

/// `everyday_options()`'s order is the agent's own, so `1` is allow-once,
/// `2` is allow-always and `3` is the reject -- the digits the prompt paints
/// against those rows.
#[test]
fn the_first_digit_answers_the_first_offered_option_and_clears_the_slot() {
    let mut m = pending_permission_model();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "1".to_string(),
        }),
    );
    match effects.as_slice() {
        [Effect::Ai(AiCommand::AnswerPermission {
            request_id: 7,
            outcome: PermissionOutcome::Selected { option_id },
        })] => {
            assert_eq!(option_id, "allow-once");
        }
        other => panic!("expected one AnswerPermission{{Selected: allow-once}}, got {other:?}"),
    }
    assert!(
        m.ai_panel().pending_permission.is_none(),
        "the slot must clear once the user has answered"
    );
}

/// The key that used to mean allow-always, on a prompt that offers it:
/// it must answer nothing at all now, because the same key accepts a hunk
/// in the review that pends beside it on every agent edit.
#[test]
fn the_letter_a_no_longer_answers_a_permission_prompt() {
    let mut m = pending_permission_model();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "a".to_string(),
        }),
    );
    assert!(effects.is_empty(), "`a` must answer nothing: {effects:?}");
    assert!(
        m.ai_panel().pending_permission.is_some(),
        "the prompt stays open"
    );
}

/// The stacked case the live session met: a diff review and a permission
/// request are both up (an agent edit raises both). The two vocabularies
/// can no longer cross at all -- the review's live on the buffer under
/// review and the prompt's in the panel -- and the question outranks the
/// review for the panel's keyboard while it is unanswered, since an agent
/// turn is blocked behind it.
#[test]
fn with_a_review_and_a_permission_both_pending_the_question_keeps_the_panels_keys() {
    let mut m = pending_permission_model();
    open_review(&mut m);
    assert!(
        m.ai_panel().pending_permission.is_some() && m.ai_panel().pending_diff.is_some(),
        "both must be pending for this to be the case under test"
    );
    assert!(
        m.ai_panel().focused,
        "a review does not hand the keyboard away while a question is \
         still blocking the agent"
    );

    let effects = update(&mut m, review_msg("accept"));
    assert!(
        !rpc_calls(&effects).is_empty(),
        "the review's own verb reaches the review, not the prompt: {effects:?}"
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Ai(AiCommand::AnswerPermission { .. }))),
        "a review verb must never answer a permission request: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_permission.is_some(),
        "the review's verb left the question unanswered"
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "2".to_string(),
        }),
    );
    match effects.as_slice() {
        [Effect::Ai(AiCommand::AnswerPermission {
            request_id: 7,
            outcome: PermissionOutcome::Selected { option_id },
        })] => assert_eq!(option_id, "allow-always"),
        other => panic!("expected the digit to answer the permission, got {other:?}"),
    }
    assert!(
        m.ai_panel().pending_diff.is_some(),
        "answering the prompt decides nothing about the review"
    );
    assert!(
        !m.ai_panel().focused,
        "with the question settled, the keyboard goes back to the buffer \
         the review's own keys are installed on"
    );
}

/// An always-allow is the agent's to keep: view sends the option the user
/// chose and answers nothing later on its own, so a request the agent sends
/// anyway is put in front of the user.
#[test]
fn an_always_allow_answer_leaves_the_next_request_of_that_kind_asking() {
    let mut m = pending_permission_model();

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "2".to_string(),
        }),
    );
    match effects.as_slice() {
        [Effect::Ai(AiCommand::AnswerPermission {
            outcome: PermissionOutcome::Selected { option_id },
            ..
        })] => assert_eq!(option_id, "allow-always"),
        other => panic!("expected the always-allow answer, got {other:?}"),
    }

    let effects = update(&mut m, permission_requested_msg(8, everyday_options()));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Ai(AiCommand::AnswerPermission { .. }))),
        "view must answer nothing on the user's behalf: {effects:?}"
    );
    assert_eq!(
        m.ai_panel()
            .pending_permission
            .as_ref()
            .map(|prompt| prompt.request_id),
        Some(8)
    );
}

/// The refusal half: an always-reject goes to the agent as chosen and
/// answers no later request by itself.
#[test]
fn an_always_reject_answer_leaves_the_next_request_of_that_kind_asking() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    let _ = update(&mut m, permission_requested_msg(7, refusing_options()));
    m.note_frame_painted();

    let effects = update(&mut m, key("3"));
    match effects.as_slice() {
        [Effect::Ai(AiCommand::AnswerPermission {
            outcome: PermissionOutcome::Selected { option_id },
            ..
        })] => assert_eq!(option_id, "reject-always"),
        other => panic!("expected the always-reject answer, got {other:?}"),
    }

    let effects = update(&mut m, permission_requested_msg(8, refusing_options()));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Ai(AiCommand::AnswerPermission { .. }))),
        "view must refuse nothing on the user's behalf: {effects:?}"
    );
    assert_eq!(
        m.ai_panel()
            .pending_permission
            .as_ref()
            .map(|prompt| prompt.request_id),
        Some(8)
    );
}

/// Refusing this one call is not refusing every later one: only the
/// always-answers stand.
#[test]
fn a_plain_reject_leaves_the_next_request_of_that_kind_still_asking() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    let _ = update(&mut m, permission_requested_msg(7, refusing_options()));
    m.note_frame_painted();

    let _ = update(&mut m, key("2"));
    let effects = update(&mut m, permission_requested_msg(8, refusing_options()));

    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Ai(AiCommand::AnswerPermission { .. }))),
        "rejecting once must answer nothing later: {effects:?}"
    );
    assert_eq!(
        m.ai_panel()
            .pending_permission
            .as_ref()
            .map(|prompt| prompt.request_id),
        Some(8)
    );
}

#[test]
fn an_unmapped_key_is_swallowed_while_a_permission_is_pending_and_focused() {
    let mut m = pending_permission_model();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "x".to_string(),
        }),
    );
    assert!(
        effects.is_empty(),
        "an unmapped key must not forward to nvim: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_permission.is_some(),
        "the prompt stays open on an unmapped key"
    );
}

#[test]
fn ctrl_c_cancels_the_turn_a_pending_permission_is_holding_open() {
    let mut m = pending_permission_model();
    m.ai_panel_mut().turn_in_flight = true;
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<C-c>".to_string(),
        }),
    );
    assert!(
        matches!(effects.as_slice(), [Effect::Ai(AiCommand::Cancel)]),
        "an unanswered permission is exactly the turn the wire's cancellation \
         contract is written for, so the interrupt must reach it: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_permission.is_some(),
        "the prompt is settled by the wire's own cancelled outcome arriving \
         back, not by the key that asked for the cancel"
    );
}

/// The composer is not editable behind a question the user has not
/// answered. `<BS>` and `<lt>` are composer edits spelled as named
/// notations, and a gate that let every `<...>` through to look for
/// `<C-c>` would take them along with it -- so the plain characters beside
/// them would be swallowed while these two typed.
#[test]
fn the_composer_is_not_editable_behind_an_unanswered_permission() {
    for notation in ["<BS>", "<lt>"] {
        let mut m = pending_permission_model();
        m.ai_panel_mut().push_input("draft");
        let effects = update(
            &mut m,
            Msg::Key(Key {
                notation: notation.to_string(),
            }),
        );
        assert!(
            effects.is_empty(),
            "{notation} must not forward past the prompt: {effects:?}"
        );
        assert_eq!(
            m.ai_panel().input(),
            "draft",
            "{notation} must leave the composer exactly as the prompt found it"
        );
    }
}

/// One turn at a time: `<CR>` on a turn already in flight would put a
/// second `session/prompt` on a wire that has no way to tell the two
/// answers apart.
#[test]
fn a_second_prompt_cannot_be_submitted_into_a_turn_already_in_flight() {
    let mut m = entered_ai_panel_model();
    m.ai_panel_mut().turn_in_flight = true;
    m.ai_panel_mut().push_input("and another thing");
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<CR>".to_string(),
        }),
    );
    assert!(
        effects.is_empty(),
        "a turn is already running; nothing may be submitted into it: {effects:?}"
    );
    assert_eq!(
        m.ai_panel().input(),
        "and another thing",
        "the refused prompt stays in the composer rather than being eaten"
    );
}

/// An entered panel on a 24-row terminal, holding `lines` one-row agent
/// messages. The panel takes the terminal's full height, so its transcript
/// window is twenty rows and a page moves by exactly that.
fn scrollable_ai_panel_model(lines: usize) -> Model {
    let mut m = Model::with_term_size(80, 24);
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    for i in 0..lines {
        m.ai_panel_mut().transcript.append_or_extend(
            Some(&format!("m{i}")),
            &format!("line {i}"),
            crate::native::ai_panel::TranscriptRole::Agent,
        );
    }
    m
}

/// The panel's transcript rows as a reader would see them, painted at the
/// panel's own resolved height.
fn panel_transcript_texts(m: &Model) -> Vec<String> {
    panel_transcript_texts_at(m, 60)
}

/// [`panel_transcript_texts`] on a panel of a named width, for a test whose
/// subject is a whole sentence an entry carries: an entry wraps to the
/// panel, so a sentence longer than 60 columns arrives as several rows
/// unless the panel is wide enough to hold it on one.
fn panel_transcript_texts_at(m: &Model, panel_width: usize) -> Vec<String> {
    m.ai_panel()
        .view(24, panel_width, m.ai_panel().focused)
        .rows
        .into_iter()
        .map(|row| row.into_iter().map(|span| span.text).collect())
        .collect()
}

/// The scroll keys are named notations the composer cannot type, so a
/// half-written prompt survives a page up and a page down -- the two are
/// not competing for the same keystroke.
#[test]
fn paging_the_transcript_holds_the_window_and_paging_back_follows_it_again() {
    let mut m = scrollable_ai_panel_model(100);
    m.ai_panel_mut().push_input("draft");
    m.dirty = false;

    let effects = update(&mut m, key("<PageUp>"));

    assert!(
        effects.is_empty(),
        "scrolling issues no effect: {effects:?}"
    );
    assert!(m.dirty, "a moved window has to repaint");
    assert_eq!(m.ai_panel().input(), "draft");
    let held = panel_transcript_texts(&m);
    assert_eq!(
        held.first().unwrap(),
        "● line 61",
        "one page up from the tail of a twenty-row window, nineteen of which \
         a held window draws"
    );
    assert_eq!(
        held[..held.len() - 1].last().unwrap(),
        "● line 79",
        "the page stops on the line directly above the one it came from"
    );

    let _ = update(&mut m, key("<PageDown>"));

    assert_eq!(
        panel_transcript_texts(&m).last().unwrap(),
        "● line 99",
        "paging back onto the tail resumes following it"
    );
    assert_eq!(m.ai_panel().input(), "draft");
}

/// The half-page pair, and the one collision in it: `<C-d>` already
/// dismisses the crash banner, and says so on screen while one is up, so
/// the banner keeps the key for as long as it is showing.
#[test]
fn ctrl_u_and_ctrl_d_move_the_window_by_half_a_page() {
    let mut m = scrollable_ai_panel_model(100);

    let _ = update(&mut m, key("<C-u>"));
    assert_eq!(panel_transcript_texts(&m).first().unwrap(), "● line 70");

    m.ai_panel_mut().local_error = Some("the agent exited".to_string());
    let _ = update(&mut m, key("<C-d>"));
    assert_eq!(
        m.ai_panel().local_error,
        None,
        "the banner answers the key first"
    );
    assert_eq!(
        panel_transcript_texts(&m).first().unwrap(),
        "● line 70",
        "and the window it was covering stays exactly where it was"
    );

    let _ = update(&mut m, key("<C-d>"));
    assert_eq!(
        panel_transcript_texts(&m).last().unwrap(),
        "● line 99",
        "with no banner left, the same key moves the window down half a page"
    );
}

/// An answer that streams in below a window the user scrolled away from is
/// an answer they never see arrive.
#[test]
fn submitting_a_prompt_returns_the_panel_to_the_newest_line() {
    let mut m = scrollable_ai_panel_model(100);
    let _ = update(&mut m, key("<PageUp>"));
    m.ai_panel_mut().push_input("and another thing");

    let _ = update(&mut m, key("<CR>"));

    assert_eq!(
        panel_transcript_texts(&m).last().unwrap(),
        "⠋ and another thing",
        "the prompt itself is now the newest line, and the panel follows it, \
         its marker already spinning for the turn it just started"
    );
}

/// The second dogfood's report: the panel showed the agent's replies and
/// never the user's own messages. Driven through `update()` rather than
/// the transcript directly, because the defect was in the submit path --
/// the transcript could always hold a user entry; nothing ever wrote one.
#[test]
fn submitting_a_prompt_puts_it_in_the_transcript_and_still_sends_it() {
    let mut m = scrollable_ai_panel_model(0);
    m.ai_panel_mut().push_input("what changed here?");

    let effects = update(&mut m, key("<CR>"));

    assert!(
        matches!(
            effects.as_slice(),
            [Effect::AiPromptSubmit { text }] if text == "what changed here?"
        ),
        "the prompt still goes to the agent: {effects:?}"
    );
    assert_eq!(
        panel_transcript_texts(&m),
        vec!["⠋ what changed here?"],
        "and the user can see what they asked"
    );

    let _ = update(
        &mut m,
        Msg::Ai(crate::native::ai_event::AiEvent::MessageChunk {
            message_id: Some("wire-1".to_string()),
            text: "what changed here?".to_string(),
            from_agent: false,
        }),
    );
    assert_eq!(
        panel_transcript_texts(&m),
        vec!["⠋ what changed here?"],
        "an adapter replaying the prompt must not say it twice -- nor is a \
         replay the agent answering, so the marker is still spinning"
    );
}

/// What the fold owes the spinner: a call going in flight is what makes
/// the panel something to animate, a resolved one is what makes it stop,
/// and neither costs an effect -- the loop reads the transcript for the
/// deadline rather than being handed one.
#[test]
fn a_tool_call_in_flight_is_what_makes_the_panel_spin() {
    use crate::native::ai_event::{AiEvent, ToolCallStatus};

    let mut m = scrollable_ai_panel_model(0);
    let tool_call = |status| {
        Msg::Ai(AiEvent::ToolCallUpdate {
            tool_call_id: "call_1".to_string(),
            title: "Read file".to_string(),
            status,
            content: None,
        })
    };

    assert!(
        update(&mut m, tool_call(ToolCallStatus::Pending)).is_empty(),
        "a call that has not started asks for nothing"
    );
    assert!(
        !m.ai_panel().transcript.is_spinning(),
        "and nothing on the panel is moving yet"
    );

    assert!(
        update(&mut m, tool_call(ToolCallStatus::InProgress)).is_empty(),
        "the call in flight schedules nothing of its own"
    );
    assert!(m.ai_panel().transcript.is_spinning());

    let _ = update(&mut m, tool_call(ToolCallStatus::Completed));
    assert!(
        !m.ai_panel().transcript.is_spinning(),
        "the resolved call stops the animation"
    );
}

/// The panel goes on painting the transcript through a review, so its
/// scroll keys go on working inside one: the diff is in the file, and the
/// conversation about it is still what the panel is for.
#[test]
fn every_scroll_key_still_scrolls_the_transcript_during_a_review() {
    for notation in ["<PageUp>", "<C-u>"] {
        let mut m = live_review_model();
        m.term_width = 80;
        m.term_height = 24;
        m.ai_panel_mut().focused = true;
        for i in 0..100 {
            m.ai_panel_mut().transcript.append_or_extend(
                Some(&format!("m{i}")),
                &format!("line {i}"),
                crate::native::ai_panel::TranscriptRole::Agent,
            );
        }

        let effects = update(&mut m, key(notation));

        assert!(
            rpc_calls(&effects).is_empty(),
            "{notation} must not reach the engine from an entered panel: {effects:?}"
        );
        assert!(
            m.ai_panel().pending_diff.is_some(),
            "{notation} decides nothing"
        );
        assert_ne!(
            panel_transcript_texts(&m).last().unwrap(),
            "● line 99",
            "{notation} must move the transcript window off the tail"
        );
    }
}

/// The same closed gate from the other owner. `<C-d>` is the one notation
/// that reaches past an unanswered permission, and only as the banner
/// dismissal it was added for: as a scroll key it must not put the window
/// somewhere the header above it will then cut away.
#[test]
fn a_scroll_key_cannot_move_the_transcript_behind_an_unanswered_permission() {
    for notation in ["<PageUp>", "<PageDown>", "<C-u>", "<C-d>"] {
        let mut m = pending_permission_model();
        for i in 0..100 {
            m.ai_panel_mut().transcript.append_or_extend(
                Some(&format!("m{i}")),
                &format!("line {i}"),
                crate::native::ai_panel::TranscriptRole::Agent,
            );
        }

        let effects = update(&mut m, key(notation));

        assert!(
            effects.is_empty(),
            "{notation} must not forward past the prompt: {effects:?}"
        );
        assert!(
            m.ai_panel().pending_permission.is_some(),
            "{notation} answers nothing"
        );
        assert_eq!(
            panel_transcript_texts(&m).last().unwrap(),
            "● line 99",
            "{notation} left the transcript following the tail"
        );
    }
}

/// The `<C-d>` half of the same gate, which a window at the tail cannot
/// see: there is nothing below the tail to scroll to, so the only reader a
/// wrongly-through `<C-d>` moves is one who had scrolled back before the
/// question arrived. `<C-d>` reaches past an unanswered permission only as
/// the banner dismissal it was added for, and there is no banner here.
#[test]
fn ctrl_d_with_no_banner_scrolls_nothing_behind_an_unanswered_permission() {
    let mut m = entered_ai_panel_model();
    m.ai_trusted = true;
    m.term_width = 80;
    m.term_height = 24;
    for i in 0..100 {
        m.ai_panel_mut().transcript.append_or_extend(
            Some(&format!("m{i}")),
            &format!("line {i}"),
            crate::native::ai_panel::TranscriptRole::Agent,
        );
    }
    let at_tail = panel_transcript_texts(&m);
    let _ = update(&mut m, key("<PageUp>"));
    assert_ne!(
        panel_transcript_texts(&m),
        at_tail,
        "the premise: the reader has scrolled off the tail"
    );
    let _ = update(&mut m, permission_requested_msg(7, everyday_options()));
    m.note_frame_painted();
    assert!(
        m.ai_panel().local_error.is_none(),
        "the premise: no banner for <C-d> to dismiss"
    );
    let scrolled_back = panel_transcript_texts(&m);

    let effects = update(&mut m, key("<C-d>"));

    assert!(
        effects.is_empty(),
        "<C-d> must not forward past the prompt: {effects:?}"
    );
    assert_eq!(
        panel_transcript_texts(&m),
        scrolled_back,
        "a question the user has not answered keeps the window it is drawn over"
    );
}

/// The share of the terminal the open agent panel resolves to.
fn ai_panel_width_pct(m: &Model) -> u16 {
    m.overlays()
        .iter()
        .find(|overlay| matches!(overlay.kind, OverlayKind::Ai))
        .map_or(0, |overlay| overlay.geometry.width_pct)
}

/// The same for the open tree sidebar.
fn tree_width_pct(m: &Model) -> u16 {
    m.overlays()
        .iter()
        .find(|overlay| matches!(overlay.kind, OverlayKind::Tree(_)))
        .map_or(0, |overlay| overlay.geometry.width_pct)
}

/// An open tree sidebar on a terminal big enough for its share to resolve
/// to real cells.
fn tree_sidebar_model() -> Model {
    let mut m = Model::with_term_size(80, 24);
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    m
}

/// The dogfood question this pair answers: a panel whose width is not what
/// this terminal wants is resized where it stands, not by restarting with a
/// different `view.toml`.
#[test]
fn the_resize_keys_step_the_agent_panels_share_and_repaint_it() {
    let mut m = scrollable_ai_panel_model(0);
    assert_eq!(ai_panel_width_pct(&m), 30, "the config-absent width");
    m.dirty = false;

    let effects = update(&mut m, key("<S-Right>"));

    assert!(effects.is_empty(), "a resize issues no effect: {effects:?}");
    assert!(m.dirty, "a re-widthed panel has to repaint");
    assert_eq!(ai_panel_width_pct(&m), 35, "one notch wider");
    assert_eq!(m.ai_panel_width_pct, 35, "and the session remembers it");

    let _ = update(&mut m, key("<S-Left>"));
    let _ = update(&mut m, key("<S-Left>"));
    assert_eq!(ai_panel_width_pct(&m), 25, "two notches back the other way");
}

/// Held down at either end the key settles rather than wrapping, and stops
/// asking for a repaint once there is nothing left to move.
#[test]
fn the_agent_panel_settles_at_each_end_of_its_range() {
    let mut m = scrollable_ai_panel_model(0);
    for _ in 0..20 {
        let _ = update(&mut m, key("<S-Right>"));
    }
    assert_eq!(ai_panel_width_pct(&m), 70);
    m.dirty = false;
    let _ = update(&mut m, key("<S-Right>"));
    assert!(
        !m.dirty,
        "a width that cannot move must not dirty the frame"
    );

    for _ in 0..20 {
        let _ = update(&mut m, key("<S-Left>"));
    }
    assert_eq!(ai_panel_width_pct(&m), 15);
}

/// A width decides nothing a review, a permission request or a crash banner
/// owns, and a state too narrow to read is exactly when a user reaches for
/// it -- so unlike the scroll keys, these are honored rather than answered
/// with a notice.
#[test]
fn a_resize_key_is_honored_in_every_state_that_owns_the_panels_keys() {
    let mut review = live_review_model();
    review.term_width = 80;
    review.term_height = 24;
    review.ai_panel_mut().focused = true;
    let effects = update(&mut review, key("<S-Right>"));
    assert!(rpc_calls(&effects).is_empty(), "nothing reaches the engine");
    assert_eq!(ai_panel_width_pct(&review), 35);
    assert!(
        review.ai_panel().pending_diff.is_some(),
        "and the review is still the user's to decide"
    );

    let mut pending = pending_permission_model();
    pending.term_width = 80;
    pending.term_height = 24;
    let effects = update(&mut pending, key("<S-Left>"));
    assert!(
        effects.is_empty(),
        "no answer is sent on the user's behalf: {effects:?}"
    );
    assert_eq!(ai_panel_width_pct(&pending), 25);
    assert!(pending.ai_panel().pending_permission.is_some());
    // both halves of the chord, not only the press that moves the width: a
    // first key swallowed by the question would leave the second one
    // meaning nothing
    let _ = update(&mut pending, key("<C-w>"));
    let _ = update(&mut pending, key(">"));
    assert_eq!(ai_panel_width_pct(&pending), 30, "the chord reaches it too");
    assert!(pending.ai_panel().pending_permission.is_some());

    let mut banner = scrollable_ai_panel_model(0);
    banner.ai_panel_mut().local_error = Some("the agent exited".to_string());
    let _ = update(&mut banner, key("<S-Right>"));
    assert_eq!(ai_panel_width_pct(&banner), 35);
    assert_eq!(
        banner.ai_panel().local_error.as_deref(),
        Some("the agent exited"),
        "the banner is dismissed by <C-d>, never by a width"
    );
}

/// Named notations the composer cannot type, chosen for the same reason the
/// scroll keys are: a half-written prompt survives a resize.
#[test]
fn resizing_leaves_a_half_written_prompt_alone() {
    let mut m = scrollable_ai_panel_model(0);
    m.ai_panel_mut().push_input("draft");

    let _ = update(&mut m, key("<S-Right>"));
    let _ = update(&mut m, key("<S-Left>"));

    assert_eq!(m.ai_panel().input(), "draft");
}

/// The panel outlives its overlay, so the width does too: a session that
/// chose 45% gets 45% back, not the config's own opening width.
#[test]
fn a_reopened_panel_comes_back_the_width_it_was_left_at() {
    let mut m = scrollable_ai_panel_model(0);
    for _ in 0..3 {
        let _ = update(&mut m, key("<S-Right>"));
    }
    assert_eq!(ai_panel_width_pct(&m), 45);

    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "close".to_string(),
        },
    );
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );

    assert_eq!(ai_panel_width_pct(&m), 45);
}

/// What `[ai] panel_width` buys, at the one place it is read: the width the
/// panel opens at, without a keystroke.
#[test]
fn the_panel_opens_at_the_configured_width() {
    let mut m = Model::with_term_size(80, 24);
    m.ai_trusted = true;
    m.ai_panel_width_pct = 50;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    assert_eq!(ai_panel_width_pct(&m), 50);
    let rect = m
        .overlays()
        .iter()
        .find(|overlay| matches!(overlay.kind, OverlayKind::Ai))
        .map(|overlay| m.overlay_rect(overlay));
    assert_eq!(
        rect.map(|r| r.width),
        Some(40),
        "half of an 80-cell terminal"
    );
}

/// The tree answers the same pair, in the same direction, even though it is
/// pinned to the opposite edge -- and its own keys are untouched by it.
#[test]
fn the_tree_sidebar_resizes_with_the_same_keys() {
    let mut m = tree_sidebar_model();
    assert_eq!(tree_width_pct(&m), 30);
    m.dirty = false;

    let effects = update(&mut m, key("<S-Right>"));

    assert!(effects.is_empty(), "a resize issues no effect: {effects:?}");
    assert!(m.dirty);
    assert_eq!(tree_width_pct(&m), 35, "right widens a left-pinned sidebar");
    assert_eq!(m.tree_width_pct, 35);

    let _ = update(&mut m, key("<S-Left>"));
    let _ = update(&mut m, key("<S-Left>"));
    assert_eq!(tree_width_pct(&m), 25);
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Tree(_))
        ),
        "and the sidebar is still open"
    );
}

/// What `[native] tree_width` buys, at the one place it is read.
#[test]
fn the_tree_opens_at_the_configured_width() {
    let mut m = Model::with_term_size(80, 24);
    m.tree_width_pct = 20;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert_eq!(tree_width_pct(&m), 20);
}

/// The migration contract for a terminal that eats the shifted arrows
/// (macOS Terminal, Termius): the same chord that resizes an nvim window
/// resizes a sidebar, on both sidebars.
#[test]
fn both_sidebars_resize_with_nvims_own_window_chord() {
    let mut panel = scrollable_ai_panel_model(0);
    let effects = update(&mut panel, key("<C-w>"));
    assert!(effects.is_empty(), "the first key decides nothing yet");
    assert_eq!(ai_panel_width_pct(&panel), 30, "and moves nothing yet");
    assert_eq!(
        panel.ai_panel().input(),
        "",
        "nor does the composer type the key it is waiting on"
    );

    let _ = update(&mut panel, key(">"));
    assert_eq!(ai_panel_width_pct(&panel), 35, "one notch wider");
    assert_eq!(panel.ai_panel().input(), "", "and the '>' was not typed");

    let _ = update(&mut panel, key("<C-w>"));
    let _ = update(&mut panel, key("<lt>"));
    assert_eq!(ai_panel_width_pct(&panel), 30, "and back the other way");

    let mut tree = tree_sidebar_model();
    let _ = update(&mut tree, key("<C-w>"));
    let _ = update(&mut tree, key(">"));
    assert_eq!(tree_width_pct(&tree), 35);
    let _ = update(&mut tree, key("<C-w>"));
    let _ = update(&mut tree, key("<lt>"));
    assert_eq!(tree_width_pct(&tree), 30);
}

/// A chord is at most two keys deep and holds nothing open: a follower that
/// completes no binding is handled exactly as it would have been typed
/// alone, and the prefix is gone either way.
#[test]
fn a_follower_that_completes_nothing_falls_through_to_its_own_handling() {
    let mut panel = scrollable_ai_panel_model(0);
    let _ = update(&mut panel, key("<C-w>"));
    let _ = update(&mut panel, key("a"));
    assert_eq!(panel.ai_panel().input(), "a", "typed into the composer");
    assert_eq!(ai_panel_width_pct(&panel), 30, "and nothing resized");

    let _ = update(&mut panel, key(">"));
    assert_eq!(
        panel.ai_panel().input(),
        "a>",
        "the prefix did not outlive the key after it"
    );

    let mut tree = tree_sidebar_model();
    let _ = update(&mut tree, key("<C-w>"));
    let effects = update(&mut tree, key("<Esc>"));
    assert!(
        matches!(effects.as_slice(), [Effect::TreeClose]),
        "the sidebar closed on the key it always closes on: {effects:?}"
    );
}

/// Focus can leave a sidebar with no key involved -- an arriving review
/// hands the keyboard back to the buffer it is drawn in -- and a chord
/// prefix armed before that must not outlive it: the next `>` typed into
/// the composer is a prompt character, not a width.
#[test]
fn a_chord_prefix_does_not_survive_focus_leaving_the_sidebar() {
    let mut m = scrollable_ai_panel_model(0);
    let _ = update(&mut m, key("<C-w>"));

    review::take_panel_focus_off(&mut m);
    assert!(!m.ai_panel().focused, "the review took the keyboard back");

    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(m.ai_panel().focused, "and the user came back to the panel");

    let _ = update(&mut m, key(">"));
    assert_eq!(m.ai_panel().input(), ">", "typed, not spent on a width");
    assert_eq!(ai_panel_width_pct(&m), 30);
}

/// What `[keys]` buys, at the one place the keys are read: a rebound
/// action answers its own key and nothing else, and the action left alone
/// keeps every default it had.
#[test]
fn a_rebound_action_replaces_only_its_own_default() {
    let mut m = scrollable_ai_panel_model(0);
    assert!(m
        .key_bindings
        .rebind(Action::Resize(Direction::Wider), &["<M-.>".to_string()]));

    let _ = update(&mut m, key("<M-.>"));
    assert_eq!(ai_panel_width_pct(&m), 35, "the configured key widens");

    let _ = update(&mut m, key("<S-Right>"));
    assert_eq!(
        ai_panel_width_pct(&m),
        35,
        "and the default it replaced no longer does"
    );

    let _ = update(&mut m, key("<S-Left>"));
    assert_eq!(
        ai_panel_width_pct(&m),
        30,
        "while the action nobody rebound keeps both of its defaults"
    );
    let _ = update(&mut m, key("<C-w>"));
    let _ = update(&mut m, key("<lt>"));
    assert_eq!(ai_panel_width_pct(&m), 25);
}

/// Entering the panel makes `model.focus()` name it for real, the same way
/// any other focus-taking overlay works (`Model::takes_focus_now` reads
/// `AiPanelState::focused` directly) -- unlike `key_in_engine_focus_
/// becomes_rpc_input_effect`'s ordinary case, this key never reaches
/// `route_key`'s `Focus::Engine` arm at all, because `model.focus()`
/// itself no longer names the engine while entered. A control-chord key
/// unmapped to any offered option is swallowed by the pending-permission
/// arm the same way a plain unmapped letter is (see
/// `an_unmapped_key_is_swallowed_while_a_permission_is_pending_and_focused`).
#[test]
fn ordinary_input_never_reaches_the_engine_while_a_permission_is_pending_and_focused() {
    let mut m = pending_permission_model();
    assert!(
        matches!(m.focus(), Focus::Native(_)),
        "the entered panel owns the stack's real focus slot: {:?}",
        m.focus()
    );
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<C-x>".to_string(),
        }),
    );
    assert!(
        !matches!(effects.as_slice(), [Effect::Rpc(_)]),
        "a pending permission must intercept ahead of engine routing: {effects:?}"
    );
}

/// <Esc> settles the request as `Cancelled`, never as a selected option --
/// the one answer that exists even when the agent offered only allow-kind
/// options, which is exactly the set exercised here.
#[test]
fn esc_on_a_focused_pending_permission_cancels_it_even_with_only_allow_options_offered() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    let _ = update(
        &mut m,
        permission_requested_msg(
            9,
            vec![
                permission_option("allow-once", PermissionOptionKind::AllowOnce),
                permission_option("allow-always", PermissionOptionKind::AllowAlways),
            ],
        ),
    );
    m.note_frame_painted();

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".to_string(),
        }),
    );

    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Ai(AiCommand::AnswerPermission {
                request_id: 9,
                outcome: PermissionOutcome::Cancelled,
            })]
        ),
        "expected one AnswerPermission{{Cancelled}}, got {effects:?}"
    );
    assert!(m.ai_panel().pending_permission.is_none());
}

/// With nothing pending, `<Esc>` on an entered panel relinquishes the
/// keyboard without closing it -- the panel is non-modal by design (see
/// `OverlayKind::Ai`'s own doc), so it stays on the stack, visible beside
/// the buffer, exactly as an auto-opened-but-not-entered panel would.
/// Dropping the `focused = false` line in the `Some(OverlayKind::Ai)` arm's
/// no-pending-permission branch is exactly the mutation this fails under:
/// the panel would stay entered and keep swallowing every key forever.
#[test]
fn esc_on_an_entered_panel_with_nothing_pending_un_enters_it_without_closing() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    assert!(m.ai_panel().focused, "open claims focus");

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".to_string(),
        }),
    );

    assert!(
        effects.is_empty(),
        "un-entering emits no effect of its own: {effects:?}"
    );
    assert!(!m.ai_panel().focused, "<Esc> must relinquish the keyboard");
    assert!(
        m.ai_panel_overlay_open(),
        "the panel stays on the stack -- <Esc> un-enters, it does not close"
    );
}

/// Opens and enters the panel the way a trusted user's own `open` invoke
/// does, so every composer test below starts from the real focus-taking
/// path rather than assembling `focused: true` by hand.
fn entered_ai_panel_model() -> Model {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    assert!(m.ai_panel().focused, "open claims focus");
    m
}

fn key(notation: &str) -> Msg {
    Msg::Key(Key {
        notation: notation.to_string(),
    })
}

fn gaps_invoke() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "ui".to_string(),
        verb: "gaps".to_string(),
    }
}

fn cycle_surfaces_invoke() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "ui".to_string(),
        verb: "cycle_surfaces".to_string(),
    }
}

/// Single printable characters accumulate into the composer line one at a
/// time, and `<BS>` removes the last one -- the plain typing path every
/// other assertion in this block depends on already working.
#[test]
fn typing_and_backspacing_edit_the_composers_input_line() {
    let mut m = entered_ai_panel_model();

    for ch in ["h", "i"] {
        let effects = update(&mut m, key(ch));
        assert!(effects.is_empty(), "typing emits no effect of its own");
    }
    assert_eq!(m.ai_panel().input(), "hi");
    assert!(m.dirty);

    m.dirty = false;
    let effects = update(&mut m, key("<BS>"));
    assert!(effects.is_empty());
    assert_eq!(m.ai_panel().input(), "h");
    assert!(m.dirty);
}

/// `<lt>` is nvim's own escape for a literal `<`, which cannot arrive as a
/// bare single-character notation the way every other printable character
/// does -- without this arm it would silently fall into the swallowed-key
/// case instead of ever reaching the composer line.
#[test]
fn lt_notation_inserts_a_literal_angle_bracket() {
    let mut m = entered_ai_panel_model();
    let _ = update(&mut m, key("<lt>"));
    assert_eq!(m.ai_panel().input(), "<");
}

/// A named key with no composer meaning (`<Up>`) is swallowed exactly as
/// every key on this panel always was before composer input existed --
/// never inserted, never forwarded to the engine.
#[test]
fn an_unmapped_named_key_on_the_composer_is_swallowed() {
    let mut m = entered_ai_panel_model();
    m.dirty = false;
    let effects = update(&mut m, key("<Up>"));
    assert!(effects.is_empty());
    assert_eq!(m.ai_panel().input(), "");
    assert!(!m.dirty, "an unmapped key changes nothing to repaint");
}

/// `<CR>` on an empty composer has nothing to submit: no effect, no
/// `turn_in_flight`, exactly the same as any other no-op key here. Without
/// the emptiness guard, every `<CR>` -- including one against a composer
/// nobody has typed into -- would spawn a session.
#[test]
fn enter_on_an_empty_composer_submits_nothing() {
    let mut m = entered_ai_panel_model();
    let effects = update(&mut m, key("<CR>"));
    assert!(effects.is_empty());
    assert!(!m.ai_panel().turn_in_flight);
}

/// `<CR>` on a non-empty composer emits `Effect::AiPromptSubmit`, clears the
/// input line so the next turn starts from empty, and sets `turn_in_flight`
/// so the cancel key below has something to gate on. `update()` hands off
/// only the text -- `view-core` cannot assemble context itself (see
/// `Effect::AiPromptSubmit`'s own doc); the executor's context worker
/// performs the four reads and assembles `AiCommand::Prompt` off this pure
/// path entirely, proved end-to-end against a live engine in
/// `view::ai_context_worker`'s own
/// `build_prompt_against_a_live_engine_carries_real_buffer_and_cursor_context`
/// test.
#[test]
fn enter_on_a_non_empty_composer_submits_a_prompt_and_clears_the_input() {
    let mut m = entered_ai_panel_model();
    let _ = update(&mut m, key("h"));
    let _ = update(&mut m, key("i"));
    m.dirty = false;

    let effects = update(&mut m, key("<CR>"));

    let [Effect::AiPromptSubmit { text }] = effects.as_slice() else {
        panic!("expected one AiPromptSubmit, got {effects:?}");
    };
    assert_eq!(text, "hi");
    assert_eq!(m.ai_panel().input(), "", "the composer clears on submit");
    assert!(m.ai_panel().turn_in_flight);
    assert!(m.dirty);
}

/// The composer's other way to a multi-line prompt, now that a paste is not
/// the only one: the bound key inserts the same `\n` a paste carries, the
/// text after it paints on a row of its own with the caret on that row's
/// first cell, and `<CR>` still sends the whole thing.
#[test]
fn a_typed_line_break_opens_a_row_and_enter_still_submits() {
    let mut m = entered_ai_panel_model();
    for ch in ["o", "n", "e"] {
        let _ = update(&mut m, key(ch));
    }
    m.dirty = false;

    let effects = update(&mut m, key("<M-CR>"));

    assert!(effects.is_empty(), "a line break submits nothing");
    assert!(m.dirty, "and the panel repaints for it");
    assert_eq!(m.ai_panel().input(), "one\n");
    let view = m.ai_panel().view(24, 40, m.ai_panel().focused);
    assert_eq!(view.input, vec!["one".to_string(), String::new()]);
    assert_eq!(
        view.composer_cursor(),
        (1, 0),
        "the caret is on the first cell of the row the break opened"
    );

    for ch in ["t", "w", "o"] {
        let _ = update(&mut m, key(ch));
    }
    let view = m.ai_panel().view(24, 40, m.ai_panel().focused);
    assert_eq!(view.input, vec!["one".to_string(), "two".to_string()]);

    let effects = update(&mut m, key("<CR>"));
    let [Effect::AiPromptSubmit { text }] = effects.as_slice() else {
        panic!("expected one AiPromptSubmit, got {effects:?}");
    };
    assert_eq!(text, "one\ntwo", "the agent is sent the break as typed");
    assert_eq!(m.ai_panel().input(), "");
}

/// Shift+Enter is the same binding by default, and a permission prompt
/// standing in front of the composer is not something a line break reaches
/// past -- the composer is exactly what the prompt is standing in front of.
#[test]
fn shift_enter_breaks_the_line_too_and_neither_key_reaches_past_a_question() {
    let mut m = entered_ai_panel_model();
    let _ = update(&mut m, key("<S-CR>"));
    assert_eq!(m.ai_panel().input(), "\n");

    let mut m = pending_permission_model();
    m.ai_panel_mut().push_input("\n");
    m.dirty = false;
    for notation in ["<M-CR>", "<S-CR>"] {
        let effects = update(&mut m, key(notation));
        assert!(effects.is_empty(), "{notation} answers no request");
        assert_eq!(
            m.ai_panel().input(),
            "\n",
            "{notation} types nothing under an unanswered question"
        );
    }
    assert!(!m.dirty);
}

/// An `<Esc>` typed quickly before `:` arrives as `<M-:>`. It leaves the
/// entered panel, and nvim gets the Meta key whole, which it reads as the
/// two keys when nothing maps it. A Meta key the panel binds keeps its
/// binding.
#[test]
fn an_unbound_meta_key_on_the_panel_leaves_it_and_reaches_nvim_whole() {
    let mut m = entered_ai_panel_model();
    let effects = update(&mut m, key("<M-:>"));
    assert!(!m.ai_panel().focused, "the escape leaves the panel");
    assert_eq!(
        meta_inputs(&effects),
        ["<M-:>"],
        "nvim gets the Meta key and no bare key: {effects:?}"
    );
    assert!(
        m.ai_panel().input().is_empty(),
        "the composer typed nothing"
    );

    let mut m = entered_ai_panel_model();
    let _ = update(&mut m, key("<M-CR>"));
    assert!(m.ai_panel().focused, "a bound Meta key stays in the panel");
    assert_eq!(m.ai_panel().input(), "\n");
}

/// Every `RpcCall::Input` notation among `effects`, in order.
fn meta_inputs(effects: &[Effect]) -> Vec<&str> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect()
}

/// The desktop close chord pressed in the entered floating panel is the
/// chord: nvim holds its mapping, so it gets `<M-w>` whole, and a bare `w`
/// would move the cursor a word in the buffer beside the panel.
#[test]
fn a_desktop_meta_chord_on_the_floating_panel_reaches_nvim_as_the_chord() {
    let mut m = entered_ai_panel_model();
    let effects = update(&mut m, key("<M-w>"));
    assert_eq!(meta_inputs(&effects), ["<M-w>"], "{effects:?}");
}

/// On the windowed panel the `<Esc>` moves nvim's cursor out of the
/// panel's window, and `focus()` still names the panel until nvim redraws
/// the cursor. The `:` behind it goes to nvim with the `<Esc>`, and the
/// composer stays empty.
#[test]
fn an_unbound_meta_key_on_the_windowed_panel_leaves_its_window_whole() {
    let mut m = focused_windowed_agent();
    let effects = update(&mut m, key("<M-:>"));
    assert!(
        matches!(
            &effects[..],
            [
                Effect::Rpc(RpcCall::FocusPreviousWindow),
                Effect::Rpc(RpcCall::Input { notation }),
                ..,
                Effect::Rpc(RpcCall::ConfirmWindowLeave),
            ] if notation == "<M-:>"
        ),
        "{effects:?}"
    );
    assert_eq!(meta_inputs(&effects), ["<M-:>"], "{effects:?}");
    assert!(
        m.ai_panel().input().is_empty(),
        "the composer typed the `:`"
    );
}

/// At a pending permission the question keeps the keyboard. An Alt chord
/// answers nothing, types nothing and sends nvim nothing, the way a letter
/// does, on the entered floating panel and on the windowed one alike.
#[test]
fn a_meta_key_at_a_pending_permission_answers_nothing_and_types_nothing() {
    let windowed = || {
        let mut m = focused_windowed_agent();
        let _ = update(&mut m, permission_requested_msg(7, everyday_options()));
        m
    };
    for (placement, build) in [
        ("floating", pending_permission_model as fn() -> Model),
        ("windowed", windowed),
    ] {
        for notation in ["<M-:>", "<M-1>", "<M-w>"] {
            let mut m = build();
            assert!(m.ai_panel().pending_permission.is_some(), "{placement}");
            let effects = update(&mut m, key(notation));
            assert!(
                effects.is_empty(),
                "{placement} {notation} did something: {effects:?}"
            );
            assert!(m.ai_panel().pending_permission.is_some(), "{placement}");
            assert_eq!(m.ai_panel().input(), "", "{placement} {notation}");
            assert_ne!(m.focus(), Focus::Engine, "{placement} {notation}");
        }
    }
}

/// An Alt chord nvim maps to one of view's verbs reaches nvim whole at a
/// pending permission, and the question stays unanswered with the panel
/// kept.
#[test]
fn a_view_chord_at_a_pending_permission_reaches_nvim_and_answers_nothing() {
    let windowed = || {
        let mut m = focused_windowed_agent();
        let _ = update(&mut m, permission_requested_msg(7, everyday_options()));
        m
    };
    for (placement, build) in [
        ("floating", pending_permission_model as fn() -> Model),
        ("windowed", windowed),
    ] {
        let mut m = build();
        let mut claims = LEADER_CLAIMS.to_vec();
        claims.push(("window", "<M-1>"));
        claim_invocations(&mut m, &claims);
        let effects = update(&mut m, key("<M-1>"));
        assert_eq!(meta_inputs(&effects), ["<M-1>"], "{placement}: {effects:?}");
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Ai(AiCommand::AnswerPermission { .. }))),
            "{placement}: {effects:?}"
        );
        assert!(m.ai_panel().pending_permission.is_some(), "{placement}");
        if let Some(win) = m
            .engine
            .grids()
            .native_window(crate::native::geometry::NativeSurface::Agent)
        {
            // the tabpage chord leaves the window until nvim answers that
            // it moved nothing, the one tabpage already being current
            let _ = update(&mut m, Msg::WindowLeft { win: Some(win) });
        }
        assert_ne!(m.focus(), Focus::Engine, "{placement}");
    }
}

/// A prompt nvim relays is nvim's own input loop, so an Alt chord goes to
/// it whole, in the `<Esc>`'s place: splitting it cancelled the prompt and
/// then handed nvim a bare key in normal mode, where `d` waits for a
/// motion.
#[test]
fn a_meta_key_at_a_relayed_prompt_reaches_nvim_whole() {
    for (shape, open) in [
        (
            "input()",
            open_free_text_prompt as fn(&mut Model) -> OverlayId,
        ),
        ("confirm()", open_overlay),
    ] {
        let mut m = model();
        let _ = open(&mut m);
        let effects = update(&mut m, key("<M-d>"));
        assert_eq!(meta_inputs(&effects), ["<M-d>"], "{shape}: {effects:?}");
    }
}

/// `claims` as the invoking keys nvim reported at registration, each a
/// feature and the keys it is matched on.
fn claim_invocations(m: &mut Model, claims: &[(&str, &str)]) {
    let claimed = claims
        .iter()
        .map(|(feature, keys)| {
            crate::native::mappings::MappingClaim::new(*feature, *keys, false)
                .with_keys(Some((*keys).to_string()))
        })
        .collect();
    let _ = update(
        m,
        Msg::MappingsClaimed {
            claimed,
            colon_mapped: false,
            generation: 0,
        },
    );
}

/// The defaults the sequence tests type, with the leader resolved to
/// `<Space>`.
const LEADER_CLAIMS: [(&str, &str); 5] = [
    ("window", "<Space>uf"),
    ("window", "<Space>wz"),
    ("ai", "<Space>ai"),
    ("tree", "<Space>e"),
    ("window", "<D-t>"),
];

fn typed(m: &mut Model, keys: &[&str]) -> Vec<Effect> {
    keys.iter().flat_map(|k| update(m, key(k))).collect()
}

/// A leader default typed in the windowed tree reaches nvim with the
/// cursor still in the tree, and the hold is armed behind it the way it is
/// from a buffer tile. The `a` of `<Space>ai` belongs to the sequence and
/// raises no create prompt.
#[test]
fn a_leader_default_in_the_windowed_tree_reaches_nvim() {
    for sequence in [[" ", "u", "f"], [" ", "a", "i"]] {
        let mut m = focused_windowed_tree();
        m.engine.mode.current = "normal".to_string();
        claim_invocations(&mut m, &LEADER_CLAIMS);
        let effects = typed(&mut m, &sequence);
        assert_eq!(meta_inputs(&effects), sequence, "{effects:?}");
        assert!(
            !effects.iter().any(|effect| matches!(
                effect,
                Effect::Rpc(RpcCall::FocusPreviousWindow | RpcCall::TreeCreatePrompt { .. })
            )),
            "{sequence:?}: {effects:?}"
        );
        assert!(m.submit_hold.is_holding(), "{sequence:?}");
    }
}

/// Keys that part from every sequence are the tree's own again: `<Space>a`
/// begins `<Space>ai`, and an `x` after it leaves the `a` to open the
/// create prompt, with nothing sent to nvim.
#[test]
fn keys_that_part_from_every_sequence_are_the_trees_own() {
    let mut m = focused_windowed_tree();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let effects = typed(&mut m, &[" ", "a", "x"]);
    assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::TreeCreatePrompt { .. }))),
        "{effects:?}"
    );
}

/// A command line typed inside one round trip in any surface that answers
/// keys of its own is nvim's, key for key, and a submitted `:View` holds
/// what follows it the way it does from a buffer. A line left with `<Esc>`
/// gives the keys back to the tree.
#[test]
fn a_command_line_typed_in_the_windowed_tree_reaches_nvim() {
    let line = [
        ":", "V", "i", "e", "w", " ", "a", "i", " ", "o", "p", "e", "n", "<CR>",
    ];
    for (name, build) in [
        ("windowed tree", focused_windowed_tree as fn() -> Model),
        ("floating tree", tree_sidebar_model),
        ("windowed stream", focused_windowed_notifications),
        ("message history", || model_with_history(&[])),
    ] {
        let mut m = build();
        m.engine.mode.current = "normal".to_string();
        let effects = typed(&mut m, &line);
        assert_eq!(meta_inputs(&effects), line, "{name}: {effects:?}");
        assert!(m.submit_hold.is_holding(), "{name}: {effects:?}");
    }

    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let effects = typed(&mut m, &[":", "a", "<Esc>", "a"]);
    assert_eq!(meta_inputs(&effects), [":", "a", "<Esc>"], "{effects:?}");
    assert!(
        matches!(
            effects.last(),
            Some(Effect::Rpc(RpcCall::TreeCreatePrompt { .. }))
        ),
        "{effects:?}"
    );
}

/// A `:` nvim would type as text reaches the surface: behind a floating
/// tree opened from insert mode it is no command line, so the keys after
/// it stay the tree's.
#[test]
fn a_colon_nvim_would_type_as_text_opens_no_line_from_the_tree() {
    let mut m = tree_sidebar_model();
    m.engine.mode.current = "insert".to_string();
    let effects = typed(&mut m, &[":", "a"]);
    assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
    assert!(!m.submit_hold.types_a_line());
}

/// A line nvim ends on its own, a mapping that submits it here, stops
/// taking the tree's keys once nvim has answered every key and shows no
/// command line.
#[test]
fn a_line_nvim_ended_on_its_own_gives_the_keys_back_to_the_tree() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let effects = typed(&mut m, &[":", "<C-s>"]);
    assert_eq!(meta_inputs(&effects), [":", "<C-s>"], "{effects:?}");
    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    let closed = line_closed(&m);
    answer_batch(&mut m, closed);

    let effects = typed(&mut m, &["a"]);
    assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
    assert!(
        matches!(
            effects.last(),
            Some(Effect::Rpc(RpcCall::TreeCreatePrompt { .. }))
        ),
        "{effects:?}"
    );
}

/// The `cmdline_show` of a `:` line holding `text`.
fn colon_line(text: &str) -> UiEvent {
    UiEvent::CmdlineShow {
        content: vec![(0, text.into())],
        pos: text.len() as u64,
        firstc: ":".into(),
        prompt: String::new(),
        indent: 0,
        level: 1,
    }
}

/// The batch nvim sends when a command line closes: the line hidden and
/// the cursor's line redrawn.
fn line_closed(m: &Model) -> Vec<UiEvent> {
    vec![
        UiEvent::CmdlineHide { level: 1 },
        UiEvent::GridLine {
            grid: m.engine.grids().cursor_local().0 .0,
            row: 0,
            col_start: 0,
            cells: vec![crate::events::GridCell {
                text: "x".into(),
                hl_id: 0,
                repeat: 1,
            }],
        },
        UiEvent::Flush,
    ]
}

/// Hands `batch` to the model the way the loop does, folded into
/// speculation first with a key still unanswered.
fn answer_batch(m: &mut Model, batch: Vec<UiEvent>) {
    answer_batch_at(m, batch, SpecStamp::new(Duration::ZERO));
}

/// [`answer_batch`] arriving at `stamp`, with the key it answers sent then.
fn answer_batch_at(m: &mut Model, batch: Vec<UiEvent>, stamp: SpecStamp) {
    m.engine.key_unanswered = Some(stamp);
    let _ = crate::native::speculate::fold_redraw(m, &batch, stamp);
    let _ = update(m, Msg::Redraw(batch));
}

/// nvim answering the last key with a cursor move on its cursor grid.
fn answered(m: &mut Model) {
    let grid = m.engine.grids().cursor_local().0 .0;
    let goto = UiEvent::GridCursorGoto {
        grid,
        row: 0,
        col: 0,
    };
    answer_batch(m, vec![goto, UiEvent::Flush]);
}

/// A redraw that answers the `:` before nvim shows the line, a timer's
/// cursor move, leaves the rest of the line nvim's.
#[test]
fn a_redraw_before_the_line_is_shown_keeps_the_line_nvims() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = typed(&mut m, &[":"]);
    let cursor_grid = m.engine.grids().cursor_local().0 .0;
    answer_batch(
        &mut m,
        vec![
            UiEvent::GridCursorGoto {
                grid: cursor_grid,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ],
    );
    let effects = typed(&mut m, &["V"]);
    assert_eq!(meta_inputs(&effects), ["V"], "{effects:?}");
}

/// The close of the line before reaches view after the next `:` went out,
/// and the new line stays nvim's.
#[test]
fn the_previous_line_closing_keeps_the_next_line_nvims() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = typed(&mut m, &[":", "w", "<CR>", ":"]);
    answer_batch(&mut m, vec![colon_line("w"), UiEvent::Flush]);
    let closed = line_closed(&m);
    answer_batch(&mut m, closed);
    let effects = typed(&mut m, &["V"]);
    assert_eq!(meta_inputs(&effects), ["V"], "{effects:?}");
}

fn normal_mode_change() -> UiEvent {
    UiEvent::ModeChange {
        mode: "normal".into(),
        mode_idx: 0,
    }
}

fn gives_the_tree_its_key(effects: &[Effect]) -> bool {
    meta_inputs(effects).is_empty()
        && matches!(
            effects.last(),
            Some(Effect::Rpc(RpcCall::TreeCreatePrompt { .. }))
        )
}

/// Types `keys`, each key nvim is sent folded in at the start of the
/// session's clock the way the loop folds a call it sends.
fn sent_at_zero(m: &mut Model, keys: &[&str]) -> Vec<Effect> {
    let mut all = Vec::new();
    for k in keys {
        let effects = update(m, key(k));
        for effect in &effects {
            if let Effect::Rpc(call) = effect {
                crate::native::speculate::fold_engine_call(m, call, SpecStamp::new(Duration::ZERO));
            }
        }
        all.extend(effects);
    }
    all
}

/// A search shown and closed while the previous `:` line is still to be
/// hidden spends none of the count, so the next line stays nvim's.
#[test]
fn a_search_closing_ahead_of_the_previous_line_keeps_the_next_line_nvims() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = typed(&mut m, &[":", "w", "<CR>", ":"]);
    let search = UiEvent::CmdlineShow {
        content: vec![(0, "foo".into())],
        pos: 3,
        firstc: "/".into(),
        prompt: String::new(),
        indent: 0,
        level: 1,
    };
    answer_batch(&mut m, vec![search, UiEvent::Flush]);
    answer_batch(
        &mut m,
        vec![
            UiEvent::CmdlineHide { level: 1 },
            normal_mode_change(),
            UiEvent::Flush,
        ],
    );
    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    answer_batch(&mut m, vec![colon_line("w"), UiEvent::Flush]);
    let mut closed = line_closed(&m);
    closed.insert(2, normal_mode_change());
    answer_batch(&mut m, closed);
    let effects = typed(&mut m, &["q"]);
    assert_eq!(meta_inputs(&effects), ["q"], "{effects:?}");
}

/// The first of two submitted lines reporting normal mode leaves the
/// second's hide counted, so a line typed after both stays nvim's.
#[test]
fn a_mode_reported_ahead_of_a_counted_hide_keeps_the_next_line_nvims() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = sent_at_zero(&mut m, &[":", "w", "<CR>", ":", "w", "<CR>"]);
    let submitted = |m: &mut Model| {
        answer_batch(m, vec![colon_line(""), UiEvent::Flush]);
        answer_batch(m, vec![colon_line("w"), UiEvent::Flush]);
        let mut closed = line_closed(m);
        closed.insert(2, normal_mode_change());
        answer_batch(m, closed);
    };
    submitted(&mut m);
    let _ = sent_at_zero(&mut m, &[":"]);
    submitted(&mut m);
    let effects = typed(&mut m, &["q"]);
    assert_eq!(meta_inputs(&effects), ["q"], "{effects:?}");
}

/// `<Del>` on an empty line leaves it the way a backspace does, and the
/// tree has its keys back once nvim has hidden the line.
#[test]
fn a_delete_on_an_empty_line_gives_the_keys_back_to_the_tree() {
    for del in ["<Del>", "<kDel>"] {
        let mut m = focused_windowed_tree();
        m.engine.mode.current = "normal".to_string();
        let _ = typed(&mut m, &[":", del]);
        answer_batch(
            &mut m,
            vec![
                UiEvent::CmdlineHide { level: 1 },
                normal_mode_change(),
                UiEvent::Flush,
            ],
        );
        let effects = typed(&mut m, &["a"]);
        assert!(gives_the_tree_its_key(&effects), "{del}: {effects:?}");
    }
}

/// `<CR>` in the expression line a `<C-r>` `=` opens returns to the line
/// beneath it, which stays nvim's. That second-level line closing while
/// the line before is still to be hidden spends none of the count.
#[test]
fn an_expression_line_ending_returns_to_the_line_beneath() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let line = [":", "<C-r>", "=", "1", "<CR>", "x"];
    let effects = typed(&mut m, &line);
    assert_eq!(meta_inputs(&effects), line, "{effects:?}");

    let _ = typed(&mut m, &["<CR>", ":", "1"]);
    let expression = UiEvent::CmdlineShow {
        content: vec![(0, "1".into())],
        pos: 1,
        firstc: "=".into(),
        prompt: String::new(),
        indent: 0,
        level: 2,
    };
    answer_batch(&mut m, vec![expression, colon_line(""), UiEvent::Flush]);
    answer_batch(
        &mut m,
        vec![
            UiEvent::CmdlineHide { level: 2 },
            colon_line("1"),
            UiEvent::Flush,
        ],
    );
    answer_batch(&mut m, vec![colon_line("1x"), UiEvent::Flush]);
    let mut closed = line_closed(&m);
    closed.insert(2, normal_mode_change());
    answer_batch(&mut m, closed);
    let effects = typed(&mut m, &["q"]);
    assert_eq!(meta_inputs(&effects), ["q"], "{effects:?}");
}

/// The line before, shown and closed after the next line went out holding
/// the same text, leaves the next line nvim's.
#[test]
fn the_previous_line_shown_and_closed_late_keeps_the_next_line_nvims() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = typed(&mut m, &[":", "w", "<CR>", ":", "w"]);
    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    answer_batch(&mut m, vec![colon_line("w"), UiEvent::Flush]);
    let mut closed = line_closed(&m);
    closed.insert(2, normal_mode_change());
    answer_batch(&mut m, closed);
    let effects = typed(&mut m, &["q"]);
    assert_eq!(meta_inputs(&effects), ["q"], "{effects:?}");

    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    let effects = typed(&mut m, &["q"]);
    assert_eq!(meta_inputs(&effects), ["q"], "{effects:?}");
}

/// A line left with `<Esc>` is hidden with no show before it, and that
/// hide leaves the next line nvim's.
#[test]
fn a_line_left_unshown_keeps_the_next_line_nvims() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = typed(&mut m, &[":", "<Esc>", ":"]);
    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    answer_batch(
        &mut m,
        vec![UiEvent::CmdlineHide { level: 1 }, UiEvent::Flush],
    );
    let effects = typed(&mut m, &["V"]);
    assert_eq!(meta_inputs(&effects), ["V"], "{effects:?}");
}

/// A line end nvim never hides, a `:` it read as text, is forgotten at
/// the next mode outside the command line, and a later line nvim ends on
/// its own still gives the keys back to the tree.
#[test]
fn a_line_end_nvim_never_hid_is_forgotten_at_the_next_mode() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = sent_at_zero(&mut m, &[":", "<Esc>"]);
    let aged = SpecStamp::new(crate::native::speculate::cmdline_backstop(&m));
    answer_batch_at(&mut m, vec![normal_mode_change(), UiEvent::Flush], aged);
    crate::native::speculate::fold_expiry(&mut m, aged);
    let _ = typed(&mut m, &[":", "<C-s>"]);
    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    let closed = line_closed(&m);
    answer_batch(&mut m, closed);
    let effects = typed(&mut m, &["a"]);
    assert!(gives_the_tree_its_key(&effects), "{effects:?}");
}

/// A line end nvim never hides, whose modes were all reported before it
/// aged, is forgotten on the loop's pass once it is older than the
/// backstop, so a later line nvim ends on its own gives the keys back to
/// the tree.
#[test]
fn a_line_end_nvim_never_hid_is_forgotten_once_it_ages() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = sent_at_zero(&mut m, &["i", ":", "<Esc>"]);
    let insert = UiEvent::ModeChange {
        mode: "insert".into(),
        mode_idx: 1,
    };
    answer_batch(&mut m, vec![insert, UiEvent::Flush]);
    answer_batch(&mut m, vec![normal_mode_change(), UiEvent::Flush]);
    let aged = SpecStamp::new(crate::native::speculate::cmdline_backstop(&m));
    crate::native::speculate::fold_expiry(&mut m, aged);
    let _ = typed(&mut m, &[":", "<C-s>"]);
    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    let closed = line_closed(&m);
    answer_batch(&mut m, closed);
    let effects = typed(&mut m, &["a"]);
    assert!(gives_the_tree_its_key(&effects), "{effects:?}");
}

/// The same aged line end is forgotten when the next `:` reaches the
/// tracker before the loop's pass does.
#[test]
fn a_line_end_nvim_never_hid_is_forgotten_when_a_colon_comes_first() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = sent_at_zero(&mut m, &["i", ":", "<Esc>"]);
    let insert = UiEvent::ModeChange {
        mode: "insert".into(),
        mode_idx: 1,
    };
    answer_batch(&mut m, vec![insert, UiEvent::Flush]);
    answer_batch(&mut m, vec![normal_mode_change(), UiEvent::Flush]);
    let aged = SpecStamp::new(crate::native::speculate::cmdline_backstop(&m));
    let _ = typed(&mut m, &[":"]);
    crate::native::speculate::fold_expiry(&mut m, aged);
    let _ = typed(&mut m, &["<C-s>"]);
    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    let closed = line_closed(&m);
    answer_batch(&mut m, closed);
    let effects = typed(&mut m, &["a"]);
    assert!(gives_the_tree_its_key(&effects), "{effects:?}");
}

/// A second-level line opened inside the tracked one leaves it shown
/// open, so the two closing together give the keys back to the tree.
#[test]
fn a_nested_line_leaves_the_tracked_line_shown_open() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    let _ = typed(&mut m, &[":", "<C-r>", "="]);
    answer_batch(&mut m, vec![colon_line(""), UiEvent::Flush]);
    let nested = UiEvent::CmdlineShow {
        content: vec![],
        pos: 0,
        firstc: "=".into(),
        prompt: String::new(),
        indent: 0,
        level: 2,
    };
    answer_batch(&mut m, vec![nested, UiEvent::Flush]);
    answer_batch(
        &mut m,
        vec![
            UiEvent::CmdlineHide { level: 2 },
            UiEvent::CmdlineHide { level: 1 },
            UiEvent::Flush,
        ],
    );
    let effects = typed(&mut m, &["a"]);
    assert!(gives_the_tree_its_key(&effects), "{effects:?}");
}

/// One question of each kind view shows, opened and handed the key that
/// answers it.
struct Question {
    name: &'static str,
    open: fn(&mut Model),
    key: &'static str,
    answered: fn(&Model, &[Effect]) -> bool,
    still_open: fn(&Model) -> bool,
}

fn a_prompt_is_on_top(m: &Model) -> bool {
    matches!(
        m.overlays().last().map(|ov| &ov.kind),
        Some(OverlayKind::Prompt(_))
    )
}

const QUESTIONS: [Question; 5] = [
    Question {
        name: "nvim-relayed confirm",
        open: |m| {
            let _ = update(m, Msg::Redraw(vec![confirm_question(), UiEvent::Flush]));
            let _ = update(m, Msg::Redraw(vec![confirm_choices(), UiEvent::Flush]));
        },
        key: "y",
        answered: |_, effects| {
            effects
                .iter()
                .any(|e| matches!(e, Effect::Rpc(RpcCall::Input { notation }) if notation == "y"))
        },
        still_open: a_prompt_is_on_top,
    },
    Question {
        name: "AI trust",
        open: |m| {
            let _ = update(
                m,
                Msg::FeatureInvoke {
                    generation: None,
                    feature: "ai".to_string(),
                    verb: "panel".to_string(),
                },
            );
        },
        key: "y",
        answered: |_, effects| {
            effects
                .iter()
                .any(|e| matches!(e, Effect::AiTrustSet { trusted: true, .. }))
        },
        still_open: a_prompt_is_on_top,
    },
    Question {
        name: "external write conflict",
        open: |m| {
            let _ = update(
                m,
                Msg::CheckTimeReply {
                    request_id: 1,
                    results: vec![(
                        std::path::PathBuf::from("/proj/src/lib.rs"),
                        crate::msg::CheckTimeOutcome::Conflict,
                    )],
                },
            );
        },
        key: "<CR>",
        answered: |_, effects| {
            effects
                .iter()
                .any(|e| matches!(e, Effect::Rpc(RpcCall::Checktime { force: true, .. })))
        },
        still_open: a_prompt_is_on_top,
    },
    Question {
        name: "agent permission",
        open: |m| {
            *m = entered_ai_panel_model();
            let _ = update(m, permission_requested_msg(7, everyday_options()));
        },
        key: "1",
        answered: |_, effects| {
            effects.iter().any(|e| {
                matches!(
                    e,
                    Effect::Ai(AiCommand::AnswerPermission {
                        request_id: 7,
                        outcome: PermissionOutcome::Selected { option_id },
                    }) if option_id == "allow-once"
                )
            })
        },
        still_open: |m| m.ai_panel().pending_permission.is_some(),
    },
    Question {
        name: "dvr branch",
        open: |m| {
            m.dvr.enable(1 << 20);
            m.dvr.note_frame(5, 1);
            m.dvr.open_scrub();
            let _ = update(m, key("b"));
            let _ = update(
                m,
                Msg::DvrIo(crate::native::dvr::DvrIoReply::DiskChecked {
                    changed: Vec::new(),
                    unverifiable: false,
                }),
            );
        },
        key: "y",
        answered: |m, _| m.dvr.is_branching(),
        still_open: a_prompt_is_on_top,
    },
];

/// Every question view shows reads no key typed before a frame showing it
/// reached the terminal, and reads its answer once one has.
#[test]
fn every_question_reads_keys_only_after_it_was_painted() {
    for question in &QUESTIONS {
        let name = question.name;
        let mut m = model();
        (question.open)(&mut m);
        assert!((question.still_open)(&m), "{name}: the question opens");

        let early = update(&mut m, key(question.key));
        assert!(
            !(question.answered)(&m, &early),
            "{name}: a key typed before the question was painted answered it: {early:?}"
        );
        assert!((question.still_open)(&m), "{name}: {early:?}");

        m.note_frame_painted();
        let answer = update(&mut m, key(question.key));
        assert!((question.answered)(&m, &answer), "{name}: {answer:?}");
    }
}

/// A question stacked beneath the focused one is covered in every frame
/// until the one above it closes, so a quick second `y` after answering
/// the top prompt does not trust the project.
#[test]
fn a_question_under_another_reads_keys_only_once_it_is_on_top() {
    let mut m = model();
    (QUESTIONS[0].open)(&mut m);
    (QUESTIONS[1].open)(&mut m);
    assert_eq!(m.overlays().len(), 2, "the trust question waits underneath");
    m.note_frame_painted();

    let first = update(&mut m, key("y"));
    assert!((QUESTIONS[0].answered)(&m, &first), "{first:?}");
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }, UiEvent::Flush]),
    );
    let second = update(&mut m, key("y"));
    assert!(!(QUESTIONS[1].answered)(&m, &second), "{second:?}");

    m.note_frame_painted();
    let third = update(&mut m, key("y"));
    assert!((QUESTIONS[1].answered)(&m, &third), "{third:?}");
}

/// A frame painted with the picker over the agent panel may not show its
/// permission question, so the `1` typed right after closing the picker
/// answers nothing.
#[test]
fn a_permission_question_under_the_picker_reads_keys_only_once_uncovered() {
    let permission = &QUESTIONS[3];
    let mut m = model();
    (permission.open)(&mut m);
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: String::new(),
        },
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Picker(_))
        ),
        "{:?}",
        m.overlays()
    );
    m.note_frame_painted();

    let early = typed(&mut m, &["<Esc>", "1"]);
    assert!(!(permission.answered)(&m, &early), "{early:?}");
    assert!((permission.still_open)(&m), "{early:?}");

    m.note_frame_painted();
    let answer = update(&mut m, key("1"));
    assert!((permission.answered)(&m, &answer), "{answer:?}");
}

/// A paste landing on a free-text prompt before it was painted types
/// nothing into it.
#[test]
fn a_paste_before_the_question_was_painted_types_nothing() {
    let mut m = model();
    let cmdline = CmdlineState {
        content: vec![],
        pos: 0,
        firstc: String::new(),
        prompt: "New file: ".into(),
        indent: 0,
        level: 1,
    };
    let mut kind = some_overlay_kind();
    let OverlayKind::Prompt(p) = &mut kind else {
        unreachable!("some_overlay_kind always returns OverlayKind::Prompt")
    };
    p.learn_cmdline(&cmdline);
    m.engine.cmdline = Some(cmdline);
    let _ = m.push_overlay(OverlayBox::new(50, 50), kind);

    let early = update(&mut m, Msg::Paste("src/main.rs".into()));
    assert!(rpc_calls(&early).is_empty(), "{early:?}");

    m.note_frame_painted();
    let pasted = update(&mut m, Msg::Paste("src/main.rs".into()));
    assert!(
        matches!(
            &pasted[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "src/main.rs"
        ),
        "{pasted:?}"
    );
}

/// `keys` as the user's own normal-mode mappings, with nvim waiting
/// `timeoutlen` on a prefix.
fn user_mappings(m: &mut Model, keys: &[&str], timeoutlen: Option<Duration>) {
    let _ = update(
        m,
        Msg::UserMappingsRead {
            keys: keys.iter().map(|keys| (*keys).to_string()).collect(),
            timeoutlen,
            cmdline: Vec::new(),
        },
    );
}

/// A user's own mapping typed in the windowed tree or the windowed message
/// stream reaches nvim the way it does from a buffer tile, and arms no
/// hold, since nothing of view's answers it. What it does is nvim's to
/// know, so the keys go with it until nvim answers where the cursor is:
/// back to the surface when the cursor stayed, with nvim when it moved.
/// The floating tree keeps the keys its own.
#[test]
fn a_users_own_mapping_in_a_windowed_surface_reaches_nvim() {
    for (name, build) in [
        ("windowed tree", focused_windowed_tree as fn() -> Model),
        ("windowed stream", focused_windowed_notifications),
    ] {
        for moved in [false, true] {
            let mut m = build();
            let Focus::Pane(surface) = m.focus() else {
                panic!("{name}: the fixture focuses no surface");
            };
            let win = m
                .engine
                .grids()
                .native_window(surface)
                .expect("a windowed surface has its window");
            m.engine.mode.current = "normal".to_string();
            claim_invocations(&mut m, &LEADER_CLAIMS);
            user_mappings(&mut m, &["<Space>fg"], Some(Duration::from_millis(1000)));
            let effects = typed(&mut m, &[" ", "f", "g"]);
            assert_eq!(
                meta_inputs(&effects),
                [" ", "f", "g"],
                "{name}: {effects:?}"
            );
            assert!(
                matches!(
                    effects.last(),
                    Some(Effect::Rpc(RpcCall::ConfirmWindowLeave))
                ),
                "{name}: nvim is not asked where the mapping left the cursor: {effects:?}"
            );
            assert!(!m.submit_hold.is_holding(), "{name}");
            assert_eq!(
                m.focus(),
                Focus::Engine,
                "{name}: the mapping's keys stayed"
            );
            let answer = if moved {
                crate::events::WinHandle(1000)
            } else {
                win
            };
            let _ = update(&mut m, Msg::WindowLeft { win: Some(answer) });
            let want = if moved {
                Focus::Engine
            } else {
                Focus::Pane(surface)
            };
            assert_eq!(m.focus(), want, "{name}, moved {moved}");
        }
    }

    let mut m = tree_sidebar_model();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(&mut m, &["<Space>fg"], Some(Duration::from_millis(1000)));
    let effects = typed(&mut m, &[" ", "f", "g"]);
    assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
}

/// A reading of the user's keys taken again after registration, the way a
/// config mapping on `VeryLazy` arrives, replaces the first one, and its
/// new key reaches nvim from the windowed tree.
#[test]
fn a_users_mapping_read_after_registration_reaches_nvim_from_the_windowed_tree() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(&mut m, &[], Some(Duration::from_millis(1000)));
    user_mappings(&mut m, &["<Space>fz"], Some(Duration::from_millis(1000)));
    let effects = typed(&mut m, &[" ", "f", "z"]);
    assert_eq!(meta_inputs(&effects), [" ", "f", "z"], "{effects:?}");
}

/// The generation of the last sequence bound `effects` armed.
fn sequence_bound(effects: &[Effect]) -> Option<(Duration, u64)> {
    effects.iter().rev().find_map(|effect| match effect {
        Effect::ScheduleSequenceExpiry { after, generation } => Some((*after, *generation)),
        _ => None,
    })
}

/// Held keys wait as long as nvim's own `'timeoutlen'` and then go where
/// nvim sends them: a prefix that spells nothing whole is the surface's own
/// again, and one that spells a shorter mapping runs it. A key held since
/// re-arms the bound, and `'timeout'` off waits for the next key.
#[test]
fn a_held_sequence_resolves_at_nvims_timeoutlen() {
    let mut m = focused_windowed_tree();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(&mut m, &[], Some(Duration::from_millis(300)));
    let effects = typed(&mut m, &[" ", "a"]);
    let (after, generation) = sequence_bound(&effects).expect("the prefix armed no bound");
    assert_eq!(after, Duration::from_millis(300));
    let stale = update(
        &mut m,
        Msg::SequenceExpired {
            generation: generation.wrapping_sub(1),
        },
    );
    assert!(stale.is_empty(), "{stale:?}");
    let expired = update(&mut m, Msg::SequenceExpired { generation });
    assert!(meta_inputs(&expired).is_empty(), "{expired:?}");
    assert!(
        expired
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::TreeCreatePrompt { .. }))),
        "the tree's own `a` never ran: {expired:?}"
    );

    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(
        &mut m,
        &["<Space>f", "<Space>fg"],
        Some(Duration::from_millis(300)),
    );
    let effects = typed(&mut m, &[" ", "f"]);
    assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
    let (_, generation) = sequence_bound(&effects).expect("the prefix armed no bound");
    let expired = update(&mut m, Msg::SequenceExpired { generation });
    assert_eq!(meta_inputs(&expired), [" ", "f"], "{expired:?}");

    let mut m = focused_windowed_tree();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(&mut m, &[], None);
    let effects = typed(&mut m, &[" ", "a"]);
    assert_eq!(sequence_bound(&effects), None, "{effects:?}");
}

/// nvim putting the cursor in `grid`, which is what moves the keyboard
/// between windows.
fn cursor_to(grid: u64) -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridCursorGoto {
            grid,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ])
}

/// The windowed tree holding `<Space>`, the start of its `<Space>e`, with
/// the bound that hold armed.
fn tree_holding_the_leader() -> (Model, u64) {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let effects = typed(&mut m, &[" "]);
    let (_, generation) = sequence_bound(&effects).expect("the leader armed no bound");
    (m, generation)
}

/// The cursor back in the tree and an `e` typed there: a `<Space>` still
/// held from before would complete `<Space>e` and send it to nvim.
fn assert_back_in_the_tree_e_completes_nothing(m: &mut Model, route: &str) {
    let _ = update(m, cursor_to(TREE_GRID));
    assert_eq!(
        m.focus(),
        Focus::Pane(crate::native::geometry::NativeSurface::Tree),
        "{route}"
    );
    let effects = typed(m, &["e"]);
    assert!(meta_inputs(&effects).is_empty(), "{route}: {effects:?}");
}

/// A click in a buffer tile takes the keyboard from the tree, and the
/// `<Space>` it was holding goes with it.
#[test]
fn a_held_sequence_dies_when_a_click_leaves_its_surface() {
    let (mut m, _) = tree_holding_the_leader();
    let _ = update(&mut m, click(5, 40));
    let _ = update(&mut m, cursor_to(2));
    assert_eq!(m.focus(), Focus::Engine);
    assert_back_in_the_tree_e_completes_nothing(&mut m, "click");
}

/// `:View ai open` takes the keyboard from the tree, and `:View ai close`
/// hands it back with nothing held, though no key reached the panel.
#[test]
fn a_held_sequence_dies_when_a_view_command_takes_the_keyboard() {
    let (mut m, _) = tree_holding_the_leader();
    m.ai_trusted = true;
    let ai = |verb: &str| Msg::FeatureInvoke {
        generation: None,
        feature: "ai".to_string(),
        verb: verb.to_string(),
    };
    let _ = update(&mut m, ai("open"));
    assert!(matches!(m.focus(), Focus::Native(_)), "{:?}", m.focus());
    let _ = update(&mut m, ai("close"));
    assert_back_in_the_tree_e_completes_nothing(&mut m, ":View ai open");
}

/// An agent's review comes to the user in the reviewed buffer, which moves
/// nvim's cursor out of the tree with no key of the user's.
#[test]
fn a_held_sequence_dies_when_an_agent_review_takes_the_keyboard() {
    let (mut m, _) = tree_holding_the_leader();
    m.ai_trusted = true;
    open_review(&mut m);
    let _ = update(&mut m, cursor_to(2));
    assert_eq!(m.focus(), Focus::Engine);
    assert_back_in_the_tree_e_completes_nothing(&mut m, "agent review");
}

/// A restart closes the windowed tree outside any update, and the keys
/// it was holding go with it.
#[test]
fn a_held_sequence_dies_when_the_engine_restarts() {
    let (mut m, _) = tree_holding_the_leader();
    let _ = restart(&mut m);
    assert_eq!(m.submit_hold.take_sequence(), Vec::<String>::new());
}

/// The bound a held sequence armed drops the keys wherever the keyboard
/// went in the meantime, so none of them is left for a later key.
#[test]
fn a_held_sequence_expires_wherever_the_keyboard_went() {
    let (mut m, generation) = tree_holding_the_leader();
    let _ = update(&mut m, cursor_to(2));
    let expired = update(&mut m, Msg::SequenceExpired { generation });
    assert!(meta_inputs(&expired).is_empty(), "{expired:?}");
    assert_back_in_the_tree_e_completes_nothing(&mut m, "expiry");
}

/// A replayed key the tree holds as the start of a sequence reaches nvim
/// only once a later key completes it, so the replay drains until nvim
/// answers a flush sent behind the whole sequence.
#[test]
fn a_replayed_key_held_in_a_sequence_drains_until_the_sequence_goes_out() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    m.dvr.enable(1 << 20);
    m.dvr.branched(0, vec![key(" ")]);
    let flushes = |effects: &[Effect]| -> Vec<u64> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Rpc(RpcCall::FlushReplay { generation, .. }) => Some(*generation),
                _ => None,
            })
            .collect()
    };
    let answer = |m: &mut Model, generation: u64| {
        let _ = update(m, Msg::ReplayFlushed { generation });
    };
    let replay = m.dvr.take_replay((80, 24));
    assert_eq!(replay.len(), 2, "the key and the resize: {replay:?}");
    let mut folded = Vec::new();
    for msg in replay {
        folded.extend(update(&mut m, msg));
    }
    assert!(meta_inputs(&folded).is_empty(), "{folded:?}");
    let closing = flushes(&folded);
    assert_eq!(closing.len(), 1, "{folded:?}");
    answer(&mut m, closing[0]);
    assert!(m.dvr.draining(), "the held key has not reached nvim");

    let sent = typed(&mut m, &["e"]);
    assert_eq!(meta_inputs(&sent), [" ", "e"], "{sent:?}");
    let behind = flushes(&sent);
    assert_eq!(behind.len(), 1, "a flush behind the sequence: {sent:?}");
    answer(&mut m, closing[0]);
    assert!(m.dvr.draining(), "the answer before the sequence went out");
    answer(&mut m, behind[0]);
    assert!(!m.dvr.draining());
}

/// The windowed tree a branch replays `keys` into under `timeoutlen`,
/// `None` for `'timeout'` off, with the replay still to fold.
fn tree_replaying(keys: &[&str], timeoutlen: Option<Duration>) -> (Model, Vec<Msg>) {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(&mut m, &[], timeoutlen);
    m.dvr.enable(1 << 20);
    m.dvr.branched(0, keys.iter().map(|k| key(k)).collect());
    let replay = m.dvr.take_replay((80, 24));
    (m, replay)
}

/// The generations of the replay flushes `effects` asks for, in order.
fn replay_flushes(effects: &[Effect]) -> Vec<u64> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Rpc(RpcCall::FlushReplay { generation, .. }) => Some(*generation),
            _ => None,
        })
        .collect()
}

/// A replayed key held as the start of a sequence counts as sent once it
/// goes out, and the sequence the person's own key starts after it holds
/// no drain. With `'timeout'` off only the person's next key sends it, so
/// it counts as sent once it is held.
#[test]
fn a_held_replayed_key_counts_as_sent_once_it_goes_out() {
    let (mut m, replay) = tree_replaying(&[" "], Some(Duration::from_millis(1000)));
    let folded: Vec<Effect> = replay
        .into_iter()
        .flat_map(|msg| update(&mut m, msg))
        .collect();
    let closing = replay_flushes(&folded);
    let _ = update(
        &mut m,
        Msg::ReplayFlushed {
            generation: closing[0],
        },
    );
    assert!(m.dvr.draining(), "the replayed `<Space>` is held");
    let person = typed(&mut m, &[" "]);
    assert!(
        m.submit_hold.holds_sequence(),
        "the person's `<Space>` is held"
    );
    let behind = replay_flushes(&person);
    assert_eq!(behind.len(), 1, "{person:?}");
    let _ = update(
        &mut m,
        Msg::ReplayFlushed {
            generation: behind[0],
        },
    );
    assert!(!m.dvr.draining(), "the person's own prefix holds no drain");

    let (mut m, replay) = tree_replaying(&[" "], None);
    let folded: Vec<Effect> = replay
        .into_iter()
        .flat_map(|msg| update(&mut m, msg))
        .collect();
    let closing = replay_flushes(&folded);
    assert_eq!(closing.len(), 1, "{folded:?}");
    let _ = update(
        &mut m,
        Msg::ReplayFlushed {
            generation: closing[0],
        },
    );
    assert!(m.submit_hold.holds_sequence(), "only the next key sends it");
    assert!(!m.dvr.draining(), "a key held with no bound counts as sent");
}

/// A replayed key that completes a held sequence after the closing resize
/// sends the whole sequence and one flush behind it, whose answer ends the
/// drain.
#[test]
fn a_replayed_key_sending_a_held_sequence_asks_one_flush_behind_it() {
    let (mut m, replay) = tree_replaying(&[" ", "e"], Some(Duration::from_millis(1000)));
    let [leader, completes, resize] = <[Msg; 3]>::try_from(replay).unwrap();
    let mut early = update(&mut m, leader);
    early.extend(update(&mut m, resize));
    let closing = replay_flushes(&early);
    assert_eq!(closing.len(), 1, "{early:?}");
    let late = update(&mut m, completes);
    assert_eq!(meta_inputs(&late), [" ", "e"], "{late:?}");
    let behind = replay_flushes(&late);
    assert_eq!(behind.len(), 1, "one flush: {late:?}");
    let sent = late
        .iter()
        .rposition(|e| matches!(e, Effect::Rpc(RpcCall::Input { .. })));
    let flushed = late
        .iter()
        .position(|e| matches!(e, Effect::Rpc(RpcCall::FlushReplay { .. })));
    assert!(flushed > sent, "behind the sequence: {late:?}");
    let _ = update(
        &mut m,
        Msg::ReplayFlushed {
            generation: closing[0],
        },
    );
    assert!(m.dvr.draining(), "the answer before the sequence went out");
    let _ = update(
        &mut m,
        Msg::ReplayFlushed {
            generation: behind[0],
        },
    );
    assert!(!m.dvr.draining());
}

/// The windowed message stream passes a leader default on the same way.
#[test]
fn a_leader_default_in_the_windowed_stream_reaches_nvim() {
    let mut m = focused_windowed_notifications();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let effects = typed(&mut m, &[" ", "w", "z"]);
    assert_eq!(meta_inputs(&effects), [" ", "w", "z"], "{effects:?}");
}

/// The composer types the leader as text, the way insert mode does, on
/// the windowed panel and the floating one.
#[test]
fn a_leader_key_in_the_composer_stays_text() {
    for build in [
        focused_windowed_agent as fn() -> Model,
        entered_ai_panel_model,
    ] {
        let mut m = build();
        claim_invocations(&mut m, &LEADER_CLAIMS);
        let effects = typed(&mut m, &[" ", "a", "i"]);
        assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
        assert_eq!(m.ai_panel().input(), " ai");
    }
}

/// A Super chord for a verb on another feature leaves the floating tree
/// the way its `<Esc>` does, then reaches nvim whole. The tree's own
/// toggle stays, since that toggle is what closes it.
#[test]
fn a_view_chord_on_the_floating_tree_leaves_it_unless_it_is_the_trees_own() {
    let mut m = tree_sidebar_model();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let effects = update(&mut m, key("<D-t>"));
    assert!(
        matches!(
            &effects[..],
            [Effect::TreeClose, Effect::Rpc(RpcCall::Input { notation }), ..] if notation == "<D-t>"
        ),
        "{effects:?}"
    );

    let mut m = tree_sidebar_model();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let effects = typed(&mut m, &[" ", "e"]);
    assert_eq!(meta_inputs(&effects), [" ", "e"], "{effects:?}");
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::TreeClose)),
        "{effects:?}"
    );
}

/// Whether the walk below covers a surface of this kind. Every kind is
/// named, so a new one fails to compile here until it is walked or given
/// its reason.
fn walked(kind: &OverlayKind) -> bool {
    match kind {
        OverlayKind::Picker(_)
        | OverlayKind::Tree(_)
        | OverlayKind::MessageHistory(_)
        | OverlayKind::KeyLog(_)
        | OverlayKind::Image(_)
        | OverlayKind::Ai => true,
        // nvim's own input loop reads every key
        // (`a_meta_key_at_a_relayed_prompt_reaches_nvim_whole`)
        OverlayKind::Prompt(_) => false,
        // takes no keyboard
        OverlayKind::EngineBusy(_) => false,
    }
}

/// A model with the picture viewer open on one picture, in a window of its
/// own when `windowed`.
fn image_viewer(windowed: bool) -> Model {
    use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
    let mut m = model();
    m.open.image = true;
    if windowed {
        m.surfaces.set_layout(
            NativeSurface::Image,
            SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 40),
        );
    }
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let effects = update(
        &mut m,
        Msg::OpenPaths {
            paths: vec!["a.png".into()],
        },
    );
    if windowed {
        let _ = update(
            &mut m,
            Msg::NativeWindowOpened {
                generation: opened_generation(&effects),
                surface: NativeSurface::Image,
                win: IMAGE_WIN,
            },
        );
    }
    m
}

/// nvim's window for the picture viewer in the fixtures below.
const IMAGE_WIN: crate::events::WinHandle = crate::events::WinHandle(7272);

/// The picture viewer in a window of its own, placed, with the cursor in it.
fn focused_windowed_image() -> Model {
    const IMAGE_GRID: u64 = 12;
    let mut m = image_viewer(true);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: IMAGE_GRID,
                width: 40,
                height: 24,
            },
            UiEvent::WinPos {
                grid: IMAGE_GRID,
                win: IMAGE_WIN,
                startrow: 0,
                startcol: 40,
                width: 40,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: IMAGE_GRID,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    m
}

/// Every surface of view's own that takes the keyboard, on each placement
/// it has, and whether it types text.
fn keyboard_surfaces() -> Vec<(&'static str, Model, bool)> {
    use crate::native::geometry::NativeSurface;
    let invoked = |feature: &str, verb: &str| {
        let mut m = model();
        let _ = update(
            &mut m,
            Msg::FeatureInvoke {
                generation: None,
                feature: feature.to_string(),
                verb: verb.to_string(),
            },
        );
        m
    };
    let mut surfaces = Vec::new();
    for surface in NativeSurface::ALL {
        match surface {
            NativeSurface::Tree => {
                surfaces.push(("windowed tree", focused_windowed_tree(), false));
                surfaces.push(("floating tree", tree_sidebar_model(), false));
            }
            NativeSurface::Agent => {
                surfaces.push(("windowed agent panel", focused_windowed_agent(), true));
                surfaces.push(("floating agent panel", entered_ai_panel_model(), true));
            }
            NativeSurface::Notifications => {
                surfaces.push((
                    "windowed message stream",
                    focused_windowed_notifications(),
                    false,
                ));
                surfaces.push((
                    "message history float",
                    invoked("notifications", "history"),
                    false,
                ));
            }
            NativeSurface::Image => {
                surfaces.push(("windowed picture viewer", focused_windowed_image(), false));
                surfaces.push(("picture viewer float", image_viewer(false), false));
            }
            // nvim's own command line under either placement: every key is
            // the engine's
            NativeSurface::Palette => {}
        }
    }
    surfaces.push(("picker", invoked("picker", "files"), true));
    surfaces.push(("entered key log", invoked("keys", "focus"), false));
    for (name, m, _) in &surfaces {
        assert_ne!(
            m.focus(),
            Focus::Engine,
            "{name} does not hold the keyboard"
        );
        if let Some(overlay) = m.focused_overlay() {
            assert!(walked(&overlay.kind), "{name}");
        }
    }
    surfaces
}

/// A key a surface of view's own does not answer reaches the router the
/// buffer tiles use, on every surface: a desktop chord goes to nvim whole,
/// an Alt key no one maps goes to nvim whole, and a leader default goes to
/// nvim key by key where the surface types no text, as does a user's own
/// mapping where that surface has a window of its own. A surface that
/// types text keeps the leader as text, as insert mode does.
#[test]
fn every_surface_passes_on_the_keys_it_does_not_answer() {
    let composer = |m: &Model, name: &str| match name {
        "picker" => m
            .focused_overlay()
            .and_then(|overlay| match &overlay.kind {
                OverlayKind::Picker(p) => Some(p.query().to_string()),
                _ => None,
            })
            .unwrap_or_default(),
        _ => m.ai_panel().input().to_string(),
    };
    for (index, (name, _, types_text)) in keyboard_surfaces().into_iter().enumerate() {
        let fresh = || {
            let mut m = keyboard_surfaces().swap_remove(index).1;
            claim_invocations(&mut m, &LEADER_CLAIMS);
            m
        };

        let mut m = fresh();
        let effects = update(&mut m, key("<D-t>"));
        assert_eq!(meta_inputs(&effects), ["<D-t>"], "{name}: {effects:?}");

        let mut m = fresh();
        let effects = update(&mut m, key("<M-x>"));
        assert_eq!(meta_inputs(&effects), ["<M-x>"], "{name}: {effects:?}");

        let mut m = fresh();
        let effects = typed(&mut m, &[" ", "u", "f"]);
        if types_text {
            assert!(meta_inputs(&effects).is_empty(), "{name}: {effects:?}");
            assert_eq!(composer(&m, name), " uf", "{name}");
        } else {
            assert_eq!(
                meta_inputs(&effects),
                [" ", "u", "f"],
                "{name}: {effects:?}"
            );
        }

        // a surface with a window of its own passes the user's own
        // mappings on as a buffer tile does
        let mut m = fresh();
        user_mappings(&mut m, &["<Space>fg"], Some(Duration::from_millis(1000)));
        let effects = typed(&mut m, &[" ", "f", "g"]);
        if matches!(m.focus(), Focus::Pane(_)) && !types_text {
            assert_eq!(
                meta_inputs(&effects),
                [" ", "f", "g"],
                "{name}: {effects:?}"
            );
        }
    }
}

/// Keys typed behind the `<Esc>` that leaves a windowed surface reach nvim
/// as typed, on every surface that has a window of its own, though nvim's
/// redraw of the cursor leaving the window has not arrived: a command line,
/// read as one whatever mode nvim last reported, and normal-mode keys.
/// Typed quickly, `<Esc>` and `:` arrive as `<M-:>`, which nvim reads as
/// both. A floating surface answers its own `<Esc>`, closing or leaving
/// itself on the spot, so nothing is handed off and nvim is never sent it.
#[test]
fn keys_typed_behind_leaving_a_windowed_surface_reach_nvim() {
    let line = [
        ":", "V", "i", "e", "w", " ", "t", "r", "e", "e", " ", "t", "o", "g", "g", "l", "e", "<CR>",
    ];
    let mut left = Vec::new();
    for (index, (name, ..)) in keyboard_surfaces().into_iter().enumerate() {
        for mode in ["normal", "replace"] {
            for (first, rest) in [
                ("<Esc>", &["j", "x", "d", "d"][..]),
                ("<Esc>", &line[..]),
                ("<M-:>", &line[1..]),
            ] {
                let mut m = keyboard_surfaces().swap_remove(index).1;
                m.engine.mode.current = mode.to_string();
                let windowed = matches!(m.focus(), Focus::Pane(_));
                let mut effects = update(&mut m, key(first));
                let handed_off = effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::Rpc(RpcCall::FocusPreviousWindow)));
                assert_eq!(handed_off, windowed, "{name}, {mode}, {first}: {effects:?}");
                assert_eq!(
                    effects
                        .iter()
                        .filter(|effect| matches!(effect, Effect::Rpc(RpcCall::ConfirmWindowLeave)))
                        .count(),
                    usize::from(windowed),
                    "{name}, {mode}, {first}: {effects:?}"
                );
                if !windowed {
                    assert!(
                        !meta_inputs(&effects).contains(&"<Esc>"),
                        "{name}, {mode}: nvim was sent the <Esc> the surface answers: {effects:?}"
                    );
                    if first == "<Esc>" {
                        assert_eq!(
                            m.focus(),
                            Focus::Engine,
                            "{name}, {mode}: <Esc> kept the keys"
                        );
                    }
                }
                let mut expected = if first == "<Esc>" {
                    Vec::new()
                } else {
                    vec![first]
                };
                expected.extend_from_slice(rest);
                effects.extend(typed(&mut m, rest));
                assert_eq!(
                    meta_inputs(&effects),
                    expected,
                    "{name}, {mode}, behind {first}: {effects:?}"
                );
                assert_eq!(m.focus(), Focus::Engine, "{name}, {mode}, behind {first}");
                if windowed {
                    left.push(name);
                }
            }
        }
    }
    left.dedup();
    assert_eq!(
        left,
        [
            "windowed tree",
            "windowed agent panel",
            "windowed message stream",
            "windowed picture viewer"
        ]
    );
}

/// Every follower `:help CTRL-W` lists, typed behind `<C-w>` in each
/// surface's own window. `T` moves the window to a tabpage of its own the
/// way `window to_tabpage` does, keeping it view's. A follower that opens a
/// second window on the surface's scratch buffer (a split, a new window, a
/// split onto a tag, a file or an include) does nothing, since view draws
/// only the window it opened and the copy would show an empty buffer.
/// A follower that only resizes windows (`=`, `_`, `|`, `+`, `-`) reaches
/// nvim as one input with its count and keeps the keys. Every other
/// follower reaches nvim as one input and hands the keys off.
/// A count typed between `<C-w>` and the follower is held with the prefix
/// and goes the follower's way: dropped with a refused one, sent ahead of a
/// passed one. `<C-z>` is left out: view suspends on it wherever it is
/// typed.
#[test]
fn every_window_command_from_a_view_window_is_moved_refused_or_passed_on() {
    let refused = [
        "s", "S", "<C-s>", "v", "<C-v>", "n", "<C-n>", "^", "<C-^>", "<C-6>", "]", "<C-]>", "f",
        "<C-f>", "F", "i", "<C-i>", "<Tab>", "d", "<C-d>", "}", "g]", "g<C-]>", "g}", "3s", "12v",
        "2g]",
    ];
    let passed = [
        ":", "q", "<C-q>", "c", "<C-c>", "o", "<C-o>", "j", "<C-j>", "<Down>", "k", "<C-k>",
        "<Up>", "h", "<C-h>", "<BS>", "<Left>", "l", "<C-l>", "<Right>", "w", "W", "t", "<C-t>",
        "b", "<C-b>", "p", "<C-p>", "P", "x", "<C-x>", "r", "<C-r>", "R", "K", "J", "H", "L", "z",
        "gf", "gF", "gt", "gT", "g<Tab>", "2w", "3j", "10l", "2gt",
    ];
    let resized = ["=", "-", "+", "_", "<C-_>", "|", "3_", "12|", "2=", "4-"];
    // the count's digits, then the follower's keys, each its own keypress
    let split = |follower: &'static str| -> Vec<&'static str> {
        let digits = follower.len()
            - follower
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .len();
        let (count, follower) = follower.split_at(digits);
        let mut keys: Vec<&str> = (0..count.len()).map(|at| &count[at..=at]).collect();
        match follower.strip_prefix('g').filter(|rest| !rest.is_empty()) {
            Some(rest) => keys.extend(["g", rest]),
            None => keys.push(follower),
        }
        keys
    };
    let keys_of = |follower: &'static str| -> Vec<Msg> {
        std::iter::once("<C-w>")
            .chain(split(follower))
            .map(key)
            .collect()
    };
    let mut walked = Vec::new();
    for (index, (name, ..)) in keyboard_surfaces().into_iter().enumerate() {
        let fresh = || keyboard_surfaces().swap_remove(index).1;
        let Focus::Pane(surface) = fresh().focus() else {
            continue;
        };
        walked.push(name);
        for follower in refused {
            let mut m = fresh();
            let effects: Vec<Effect> = keys_of(follower)
                .into_iter()
                .flat_map(|msg| update(&mut m, msg))
                .collect();
            assert!(
                effects.is_empty(),
                "{name}, <C-w>{follower} was not refused: {effects:?}"
            );
            assert_eq!(m.focus(), Focus::Pane(surface), "{name}, <C-w>{follower}");
            assert_eq!(m.pending_chord, None, "{name}, <C-w>{follower}");
        }
        for follower in passed {
            let mut m = fresh();
            let effects: Vec<Effect> = keys_of(follower)
                .into_iter()
                .flat_map(|msg| update(&mut m, msg))
                .collect();
            assert_eq!(
                meta_inputs(&effects),
                [format!("<C-w>{}", split(follower).concat())],
                "{name}, <C-w>{follower}: {effects:?}"
            );
            assert!(
                matches!(
                    effects.last(),
                    Some(Effect::Rpc(RpcCall::ConfirmWindowLeave))
                ),
                "{name}, <C-w>{follower}: {effects:?}"
            );
            assert_eq!(m.focus(), Focus::Engine, "{name}, <C-w>{follower}");
        }
        for follower in resized {
            let mut m = fresh();
            let effects: Vec<Effect> = keys_of(follower)
                .into_iter()
                .flat_map(|msg| update(&mut m, msg))
                .collect();
            assert_eq!(
                meta_inputs(&effects),
                [format!("<C-w>{follower}")],
                "{name}, <C-w>{follower}: {effects:?}"
            );
            assert!(
                !effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::Rpc(RpcCall::ConfirmWindowLeave))),
                "{name}, <C-w>{follower} moves no cursor, so nvim is not asked where it went: \
                 {effects:?}"
            );
            assert_eq!(m.focus(), Focus::Pane(surface), "{name}, <C-w>{follower}");
            assert_eq!(
                m.engine.grids().native_pane_focus(),
                Some(surface),
                "{name}, <C-w>{follower}"
            );
        }
        // with the narrowing or widening resize unbound, the chord is
        // nvim's
        for (direction, follower) in [
            (Direction::Narrower, "<lt>"),
            (Direction::Narrower, "3<lt>"),
            (Direction::Wider, ">"),
            (Direction::Wider, "2>"),
        ] {
            let mut m = fresh();
            assert!(m.key_bindings.rebind(Action::Resize(direction), &[]));
            let effects: Vec<Effect> = keys_of(follower)
                .into_iter()
                .flat_map(|msg| update(&mut m, msg))
                .collect();
            assert_eq!(
                meta_inputs(&effects),
                [format!("<C-w>{follower}")],
                "{name}, unbound <C-w>{follower}: {effects:?}"
            );
            assert!(
                !effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::Rpc(RpcCall::ConfirmWindowLeave))),
                "{name}, unbound <C-w>{follower} moves no cursor: {effects:?}"
            );
            assert_eq!(
                m.focus(),
                Focus::Pane(surface),
                "{name}, unbound <C-w>{follower}"
            );
        }
        for (follower, want) in [
            ("T", TabpageDestination::NewAfterCurrent),
            ("3T", TabpageDestination::NewBefore(3)),
        ] {
            let mut m = fresh();
            let win = m.engine.grids().native_window(surface);
            let effects: Vec<Effect> = keys_of(follower)
                .into_iter()
                .flat_map(|msg| update(&mut m, msg))
                .collect();
            assert!(
                effects.iter().any(|effect| matches!(
                    effect,
                    Effect::Rpc(RpcCall::MoveWindowToTabpage { win: moved, destination })
                        if Some(*moved) == win.map(|win| win.0) && *destination == want
                )),
                "{name}, <C-w>{follower} moved no window to {want:?}: {effects:?}"
            );
            assert!(meta_inputs(&effects).is_empty(), "{name}: {effects:?}");
        }
    }
    assert_eq!(
        walked,
        [
            "windowed tree",
            "windowed agent panel",
            "windowed message stream",
            "windowed picture viewer"
        ]
    );
}

/// The tabpage `<C-w>T` gives each surface's window is labelled with the
/// surface's title in the pill row: nvim names the tabpage after the
/// window's buffer, which the surface's scratch buffer carries.
#[test]
fn the_tabpage_a_view_window_moves_to_is_labelled_with_the_surface() {
    use crate::events::{TabEntry, TabHandle};
    let mut walked = Vec::new();
    for (index, (name, ..)) in keyboard_surfaces().into_iter().enumerate() {
        let mut m = keyboard_surfaces().swap_remove(index).1;
        let Focus::Pane(surface) = m.focus() else {
            continue;
        };
        walked.push(surface.title());
        let effects: Vec<Effect> = [key("<C-w>"), key("T")]
            .into_iter()
            .flat_map(|msg| update(&mut m, msg))
            .collect();
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Rpc(RpcCall::MoveWindowToTabpage { .. }))),
            "{name}: {effects:?}"
        );
        let _ = update(
            &mut m,
            Msg::Redraw(vec![
                UiEvent::TablineUpdate {
                    current: TabHandle(2),
                    tabs: vec![
                        TabEntry {
                            tab: TabHandle(1),
                            name: "a.rs".into(),
                        },
                        TabEntry {
                            tab: TabHandle(2),
                            name: format!(
                                "{}{}",
                                crate::native::geometry::SCRATCH_NAME_PREFIX,
                                surface.id()
                            ),
                        },
                    ],
                },
                UiEvent::Flush,
            ]),
        );
        let labels: Vec<String> = crate::native::pill::PillView::from_model(&m)
            .entries
            .into_iter()
            .map(|entry| entry.label)
            .collect();
        assert_eq!(labels, ["a.rs", surface.title()], "{name}");
    }
    assert_eq!(walked, ["Tree", "Agent", "Notifications", "Pictures"]);
}

/// A window command typed in an editor window is nvim's own: it reaches
/// nvim, asks nothing about where the cursor went, and leaves the window
/// view acts on where it was.
#[test]
fn a_window_command_typed_in_the_editor_asks_nvim_nothing() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let before = m.engine.grids().focused_window_grid();
    for follower in ["s", "j", "T", "p"] {
        let effects: Vec<Effect> = [key("<C-w>"), key(follower)]
            .into_iter()
            .flat_map(|msg| update(&mut m, msg))
            .collect();
        assert_eq!(meta_inputs(&effects), ["<C-w>", follower], "{effects:?}");
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, Effect::Rpc(RpcCall::ConfirmWindowLeave))),
            "<C-w>{follower} in the editor asked nvim where the cursor went: {effects:?}"
        );
        assert_eq!(
            m.engine.grids().focused_window_grid(),
            before,
            "<C-w>{follower}"
        );
    }
}

/// A press on the second tab of a two-tab pill row, or on the first of two
/// listed buffers, set up on `m` the way the pill row tests set it up.
fn pill_press(m: &mut Model, buffer: bool) -> Msg {
    use crate::native::pill::TablineShows;
    if !m.owns(crate::native::ext::Ext::Tabline) {
        m.attach_surfaces(crate::native::ext::ALL_MULTIGRID.to_vec());
    }
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
    let mut tabs = vec![crate::events::TabEntry {
        tab: crate::events::TabHandle(1),
        name: "work".into(),
    }];
    if buffer {
        m.tabline_shows = TablineShows::Buffers;
        m.buffers = vec![
            crate::model::BufferEntry::new(7, "a.rs".into(), false, false),
            crate::model::BufferEntry::new(8, "b.rs".into(), false, true),
        ];
    } else {
        m.tabline_shows = TablineShows::Tabs;
        tabs.push(crate::events::TabEntry {
            tab: crate::events::TabHandle(2),
            name: "docs".into(),
        });
    }
    m.engine.tabline = Some(crate::model::TablineState {
        current: crate::events::TabHandle(1),
        tabs,
    });
    let slots = crate::native::pill::PillView::from_model(m).row_slots();
    let slot = if buffer { &slots[0] } else { &slots[1] };
    click(0, slot.col)
}

/// Every way out of a windowed surface through nvim hands the keyboard to
/// nvim and asks nvim where its cursor went, on every surface with a window
/// of its own: `<Esc>`, each window command passed on behind `<C-w>`, `<C-w>T`,
/// a desktop chord nvim answers with window keys, `window to_tabpage`, a
/// user's own mapping, a click in another window, a press on a tab in the
/// pill row. An answer naming the window left gives it the
/// keys back; one naming another window keeps them with nvim.
#[test]
fn every_way_out_of_a_windowed_surface_hands_off_until_nvim_answers() {
    let followers = [
        "h", "j", "k", "l", "w", "W", "p", "t", "b", "c", "q", "o", "x", "T",
    ];
    let mut exits: Vec<(String, Vec<Msg>)> = vec![("<Esc>".to_string(), vec![key("<Esc>")])];
    for follower in followers {
        exits.push((
            format!("<C-w>{follower}"),
            vec![key("<C-w>"), key(follower)],
        ));
    }
    exits.push(("a user's own mapping".to_string(), Vec::new()));
    exits.push(("a press on a pill tab".to_string(), Vec::new()));
    // claimed as nvim reports them at startup, so each reaches nvim as the
    // mapping it is
    let chords: Vec<(&str, &str)> = crate::native::chords::desktop_chords()
        .iter()
        .filter(|chord| matches!(chord.rhs, crate::native::mappings::Rhs::Keys(_)))
        .map(|chord| (chord.feature, chord.with_alt))
        .collect();
    for (_, chord) in &chords {
        exits.push(((*chord).to_string(), vec![key(chord)]));
    }
    exits.push((
        "window to_tabpage_2".to_string(),
        vec![Msg::FeatureInvoke {
            generation: None,
            feature: "window".to_string(),
            verb: "to_tabpage_2".to_string(),
        }],
    ));
    exits.push(("a click in another window".to_string(), Vec::new()));
    let mut walked = Vec::new();
    for (index, (name, ..)) in keyboard_surfaces().into_iter().enumerate() {
        let fresh = || {
            let mut m = keyboard_surfaces().swap_remove(index).1;
            claim_invocations(&mut m, &chords);
            m
        };
        let Focus::Pane(surface) = fresh().focus() else {
            continue;
        };
        walked.push(name);
        for (exit, msgs) in &exits {
            for moved in [false, true] {
                let mut m = fresh();
                let win = m
                    .engine
                    .grids()
                    .native_window(surface)
                    .expect("a windowed surface has its window");
                let mut msgs = msgs.clone();
                if exit == "a click in another window" {
                    let (_, col, ..) = m
                        .engine
                        .grids()
                        .native_pane_text(surface)
                        .expect("the window is placed");
                    let startcol = if col > 40 { 0 } else { 60 };
                    let _ = update(
                        &mut m,
                        Msg::Redraw(vec![
                            UiEvent::GridResize {
                                grid: 99,
                                width: 20,
                                height: 24,
                            },
                            UiEvent::WinPos {
                                grid: 99,
                                win: crate::events::WinHandle(1001),
                                startrow: 0,
                                startcol,
                                width: 20,
                                height: 24,
                            },
                            UiEvent::Flush,
                        ]),
                    );
                    msgs = vec![click(5, startcol as u16 + 5)];
                }
                if exit == "a user's own mapping" {
                    if surface == crate::native::geometry::NativeSurface::Agent {
                        // the composer types the keys of a mapping
                        continue;
                    }
                    m.engine.mode.current = "normal".to_string();
                    claim_invocations(&mut m, &LEADER_CLAIMS);
                    user_mappings(&mut m, &["<Space>fg"], Some(Duration::from_millis(1000)));
                    msgs = vec![key(" "), key("f"), key("g")];
                }
                if exit == "a press on a pill tab" {
                    msgs = vec![pill_press(&mut m, false)];
                }
                let mut effects = Vec::new();
                for msg in msgs {
                    effects.extend(update(&mut m, msg));
                }
                assert!(
                    matches!(
                        effects.last(),
                        Some(Effect::Rpc(RpcCall::ConfirmWindowLeave))
                    ),
                    "{name}, {exit}: nvim is not asked where the cursor went: {effects:?}"
                );
                assert_eq!(m.focus(), Focus::Engine, "{name}, {exit}: the keys stayed");
                assert_eq!(
                    meta_inputs(&update(&mut m, key("j"))),
                    ["j"],
                    "{name}, {exit}"
                );
                let answer = if moved {
                    crate::events::WinHandle(1000)
                } else {
                    win
                };
                let _ = update(&mut m, Msg::WindowLeft { win: Some(answer) });
                let want = if moved {
                    Focus::Engine
                } else {
                    Focus::Pane(surface)
                };
                assert_eq!(m.focus(), want, "{name}, {exit}, moved {moved}");
            }
        }
    }
    assert_eq!(
        walked,
        [
            "windowed tree",
            "windowed agent panel",
            "windowed message stream",
            "windowed picture viewer"
        ]
    );
}

/// A press on a buffer in the pill row, from each surface's own window,
/// opens the buffer the way the picker's Enter opens it: the windows view
/// claims go with the open, and the keys typed behind it wait for nvim's
/// answer and the cursor's move. From an editor window the press is the
/// pill's own switch.
#[test]
fn a_buffer_picked_from_the_pill_in_a_view_window_opens_the_way_the_picker_does() {
    let mut walked = Vec::new();
    for (index, (name, ..)) in keyboard_surfaces().into_iter().enumerate() {
        let mut m = keyboard_surfaces().swap_remove(index).1;
        let Focus::Pane(surface) = m.focus() else {
            continue;
        };
        walked.push(name);
        let win = m
            .engine
            .grids()
            .native_window(surface)
            .expect("a windowed surface has its window");
        let press = pill_press(&mut m, true);
        let effects = update(&mut m, press);
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Rpc(RpcCall::OpenPicked {
                    target: crate::native::picker::Picked::Buffer { handle: 7 },
                    how: crate::msg::OpenIn::Current,
                    claimed,
                    generation,
                }) if claimed.contains(&win) => Some(*generation),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{name}: the press opened no picked buffer: {effects:?}"));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Rpc(RpcCall::SelectBuffer { .. }))),
            "{name}: {effects:?}"
        );
        assert!(sent_inputs(&update(&mut m, key("j"))).is_empty(), "{name}");
        let answered = update(&mut m, opened_in(generation, EDITOR_WIN));
        assert!(sent_inputs(&answered).is_empty(), "{name}: {answered:?}");
        let released = update(&mut m, cursor_to(2));
        assert_eq!(sent_inputs(&released), ["j"], "{name}: {released:?}");
    }
    assert_eq!(
        walked,
        [
            "windowed tree",
            "windowed agent panel",
            "windowed message stream",
            "windowed picture viewer"
        ]
    );
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, cursor_to(2));
    assert_eq!(m.focus(), Focus::Engine);
    let press = pill_press(&mut m, true);
    let effects = update(&mut m, press);
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::SelectBuffer { buf: 7 })]
        ),
        "the editor's press: {effects:?}"
    );
}

/// A `wincmd p` with nowhere to go moves nothing and sends no cursor move:
/// the tree alone in its tabpage, or the window it came from closed. nvim's
/// answer naming the tree gives the tree its keys back, where the unmoved
/// cursor nvim re-sends cannot; an answer view could not read does too.
#[test]
fn a_leave_that_moves_nothing_gives_the_window_its_keys_back() {
    use crate::native::geometry::NativeSurface;
    let unmoved = || {
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: TREE_GRID,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ])
    };
    for answer in [Some(TREE_WIN), None] {
        let mut m = focused_windowed_tree();
        let _ = update(&mut m, key("<Esc>"));
        let _ = update(&mut m, unmoved());
        assert_eq!(m.focus(), Focus::Engine);
        let _ = update(&mut m, Msg::WindowLeft { win: answer });
        assert_eq!(
            m.focus(),
            Focus::Pane(NativeSurface::Tree),
            "{answer:?}: the tree nvim never left does not hold the keys"
        );
        let effects = update(&mut m, key("j"));
        assert!(meta_inputs(&effects).is_empty(), "{answer:?}: {effects:?}");
    }

    // a move answered ahead of its redraw keeps the keys with nvim until
    // the cursor report lands
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, key("<Esc>"));
    let _ = update(
        &mut m,
        Msg::WindowLeft {
            win: Some(crate::events::WinHandle(1000)),
        },
    );
    assert_eq!(m.focus(), Focus::Engine);
    assert_eq!(meta_inputs(&update(&mut m, key("j"))), ["j"]);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(m.focus(), Focus::Engine);
}

/// Opening another surface's window right behind leaving the tree keeps the
/// keys away from the tree: it is not entered again, and a key typed behind
/// the open waits for the window being opened and reaches it once nvim
/// puts the cursor there.
#[test]
fn opening_another_window_behind_a_leave_keeps_the_hand_off() {
    use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
    let mut m = focused_windowed_tree();
    m.ai_trusted = true;
    m.surfaces.set_layout(
        NativeSurface::Agent,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 30),
    );
    let _ = update(&mut m, key("<Esc>"));
    let effects = update(&mut m, agent_toggle());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::OpenNativeWindow {
                surface: NativeSurface::Agent,
                enter: true,
                ..
            })
        )),
        "{effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Engine,
        "the agent panel's open gave the keys back to the tree"
    );
    let generation = opened_generation(&effects);
    let effects = update(&mut m, key("j"));
    assert!(
        meta_inputs(&effects).is_empty(),
        "a key typed behind the open reached nvim before the panel was placed: {effects:?}"
    );
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );
    let _ = update(&mut m, agent_window_placed());
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Agent));
    assert_eq!(
        m.ai_panel().input(),
        "j",
        "the key typed behind the open did not reach the panel"
    );
}

/// Opening the agent panel from the windowed tree leaves the tree: the tree
/// gives up the keys at once, and a `j` typed behind the open reaches the
/// panel once nvim places its window.
#[test]
fn opening_the_agent_panel_from_the_tree_hands_its_keys_to_the_panel() {
    use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
    let mut m = focused_windowed_tree();
    m.ai_trusted = true;
    m.surfaces.set_layout(
        NativeSurface::Agent,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 30),
    );
    let effects = update(&mut m, agent_toggle());
    let generation = opened_generation(&effects);
    assert_eq!(
        m.focus(),
        Focus::Engine,
        "the tree kept the keys behind the panel's open"
    );
    let effects = update(&mut m, key("j"));
    assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );
    let _ = update(&mut m, agent_window_placed());
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Agent));
    assert_eq!(m.ai_panel().input(), "j");
}

/// A key typed behind an open nvim refuses goes where the cursor still is,
/// the editor here, at the refusal.
#[test]
fn a_key_held_behind_a_refused_open_reaches_where_the_cursor_stayed() {
    let mut m = windowed_agent_model();
    let effects = update(&mut m, agent_toggle());
    let generation = opened_generation(&effects);
    let effects = update(&mut m, key("x"));
    assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
    let effects = update(
        &mut m,
        Msg::NativeWindowOpenFailed {
            generation,
            surface: crate::native::geometry::NativeSurface::Agent,
        },
    );
    assert_eq!(meta_inputs(&effects), ["x"], "{effects:?}");
    assert!(!m.submit_hold.is_holding());
}

/// A key typed right behind opening the agent panel from the editor lands
/// in the panel's composer once nvim places the window.
#[test]
fn a_key_typed_behind_opening_the_agent_panel_lands_in_its_composer() {
    use crate::native::geometry::NativeSurface;
    let mut m = windowed_agent_model();
    assert_eq!(m.focus(), Focus::Engine);
    let effects = update(&mut m, agent_toggle());
    let generation = opened_generation(&effects);
    let effects = update(&mut m, key("x"));
    assert!(meta_inputs(&effects).is_empty(), "{effects:?}");
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );
    let _ = update(&mut m, agent_window_placed());
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Agent));
    assert_eq!(m.ai_panel().input(), "x");
}

/// The hand-off `<Esc>` makes stands until nvim reports the cursor anywhere
/// other than where it stood. An unmoved cursor, which nvim re-sends when
/// it lays the window out again, keeps it; a cursor moved inside the
/// window gives the keyboard back to the surface; one moved out and back
/// in again finds the surface holding it.
#[test]
fn a_hand_off_ends_where_nvim_next_puts_the_cursor() {
    use crate::native::geometry::NativeSurface;
    let goto = |grid: u64, row: u64| {
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto { grid, row, col: 0 },
            UiEvent::Flush,
        ])
    };
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, key("<Esc>"));
    assert_eq!(m.focus(), Focus::Engine);
    let _ = update(&mut m, goto(TREE_GRID, 0));
    assert_eq!(m.focus(), Focus::Engine, "an unmoved cursor ended it");
    let _ = update(&mut m, goto(TREE_GRID, 1));
    assert_eq!(
        m.focus(),
        Focus::Pane(NativeSurface::Tree),
        "a cursor moved inside the tree left the keys with nvim"
    );

    let mut m = focused_windowed_tree();
    let _ = update(&mut m, key("<Esc>"));
    let _ = update(&mut m, goto(2, 0));
    assert_eq!(m.focus(), Focus::Engine);
    let _ = update(&mut m, goto(TREE_GRID, 0));
    assert_eq!(
        m.focus(),
        Focus::Pane(NativeSurface::Tree),
        "the tree entered again does not hold the keys"
    );
}

/// A window view enters again after leaving it takes the keys back at once:
/// `tree focus` from outside the tree enters it, ahead of nvim's redraw of
/// the move out.
#[test]
fn entering_a_window_again_cancels_the_hand_off() {
    use crate::native::geometry::NativeSurface;
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, key("<Esc>"));
    assert_eq!(m.focus(), Focus::Engine);
    let effects = update(&mut m, tree_focus());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::OpenNativeWindow { enter: true, .. })
        )),
        "{effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Pane(NativeSurface::Tree),
        "the tree entered again does not hold the keys"
    );
}

/// Every surface of view's own that can hold the keyboard, with the
/// prompts the walk above leaves to nvim, one of each origin and each
/// named by [`PromptState::origin_name`](crate::native::prompt::PromptState::origin_name).
fn suspending_surfaces() -> Vec<(&'static str, Model)> {
    use crate::native::prompt::PromptState;
    let mut surfaces: Vec<_> = keyboard_surfaces()
        .into_iter()
        .map(|(name, m, _)| (name, m))
        .collect();
    let mut relayed = model();
    let _ = open_overlay(&mut relayed);
    let mut prompts = vec![relayed];
    for mut prompt in [
        PromptState::ai_trust_prompt("/p".into(), String::new(), "Trust?".into()),
        PromptState::external_write_conflict_prompt("/f".into(), "Reload?".into()),
        PromptState::dvr_branch_prompt(3, &[], &[], 0, false),
    ] {
        let mut m = model();
        prompt.note_shown();
        let _ = m.push_overlay(OverlayBox::new(50, 50), OverlayKind::Prompt(prompt));
        prompts.push(m);
    }
    let mut origins = Vec::new();
    for m in prompts {
        let Some(OverlayKind::Prompt(prompt)) = m.focused_overlay().map(|overlay| &overlay.kind)
        else {
            panic!("a prompt sample holds no prompt");
        };
        let origin = prompt.origin_name();
        assert!(!origins.contains(&origin), "two samples of {origin}");
        origins.push(origin);
        surfaces.push((origin, m));
    }
    let mut scrub = model();
    scrub.dvr.enable(1 << 20);
    scrub.dvr.note_frame(9, 2);
    assert!(scrub.dvr.open_scrub());
    surfaces.push(("screen rewind", scrub));
    surfaces
}

/// `<C-z>` lends the terminal to the shell from every surface of view's
/// own that holds the keyboard, and once the shell gives it back the same
/// surface holds it, its state as it was.
#[test]
fn ctrl_z_suspends_from_every_surface_and_fg_returns_to_it() {
    let mut failed = Vec::new();
    for (name, mut m) in suspending_surfaces() {
        let focus = m.focus();
        let overlays = m.overlays().to_vec();
        let scrubbed = m.dvr.scrub_frame();
        let effects = update(&mut m, key("<C-z>"));
        if !matches!(
            &effects[..],
            [Effect::LendTerminal(crate::msg::TerminalLoan::Shell)]
        ) {
            failed.push(format!("{name} does not suspend: {effects:?}"));
            continue;
        }
        let _ = update(
            &mut m,
            Msg::TerminalReturned(crate::msg::LoanOutcome::Resumed),
        );
        if m.focus() != focus || m.overlays() != &overlays[..] || m.dvr.scrub_frame() != scrubbed {
            failed.push(format!("{name} does not hold the keyboard after fg"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// In a buffer `<C-z>` is nvim's, whose `suspend` lends the terminal, and
/// a recording replayed into a branch suspends nothing.
#[test]
fn ctrl_z_in_a_buffer_reaches_nvim_and_a_replayed_one_stops_nothing() {
    let mut m = model();
    let effects = update(&mut m, key("<C-z>"));
    assert_eq!(meta_inputs(&effects), ["<C-z>"], "{effects:?}");

    let mut m = image_viewer(false);
    let effects = update(&mut m, Msg::Replayed(Box::new(key("<C-z>"))));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::LendTerminal(_))),
        "{effects:?}"
    );
}

/// On nvim's command line `<C-z>` reaches nvim, as it does in a buffer.
#[test]
fn ctrl_z_on_the_command_line_reaches_nvim() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineShow {
            content: vec![(0, "e".into())],
            pos: 1,
            firstc: ":".into(),
            prompt: String::new(),
            indent: 0,
            level: 1,
        }]),
    );
    assert!(m.engine.cmdline.is_some());
    let effects = update(&mut m, key("<C-z>"));
    assert_eq!(meta_inputs(&effects), ["<C-z>"], "{effects:?}");
}

/// A view binding on `<C-z>` keeps the key on view's own surfaces: the
/// action runs and nothing is suspended.
#[test]
fn a_view_binding_on_ctrl_z_keeps_the_key() {
    let mut m = tree_sidebar_model();
    assert!(m
        .key_bindings
        .rebind(Action::ResizeMode, &["<C-z>".to_string()]));
    let effects = update(&mut m, key("<C-z>"));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::LendTerminal(_))),
        "{effects:?}"
    );
    assert!(m.resize_mode().is_some(), "the bound action did not run");
}

/// `<C-z>` drops the chord prefix and the held key sequence it arrived
/// behind, so the key typed after `fg` starts afresh.
#[test]
fn ctrl_z_drops_a_pending_chord_and_a_held_sequence() {
    let resumed = |m: &mut Model| {
        let effects = update(m, key("<C-z>"));
        assert!(
            matches!(
                &effects[..],
                [Effect::LendTerminal(crate::msg::TerminalLoan::Shell)]
            ),
            "{effects:?}"
        );
        let _ = update(m, Msg::TerminalReturned(crate::msg::LoanOutcome::Resumed));
    };

    let mut m = tree_sidebar_model();
    let _ = update(&mut m, key("<C-w>"));
    assert!(m.pending_chord.is_some());
    resumed(&mut m);
    let _ = update(&mut m, key("m"));
    assert!(
        m.resize_mode().is_none(),
        "the `<C-w>` typed before the suspend completed a chord after it"
    );

    let mut m = tree_sidebar_model();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let held = typed(&mut m, &[" ", "u"]);
    assert!(meta_inputs(&held).is_empty(), "{held:?}");
    resumed(&mut m);
    let effects = update(&mut m, key("f"));
    assert!(
        meta_inputs(&effects).is_empty(),
        "the sequence held before the suspend completed after it: {effects:?}"
    );
}

/// While nvim is not answering, under the wedge banner and under the busy
/// modal alike, `<C-z>` from a buffer lends the terminal as it does from
/// view's own surfaces, and `fg` comes back to the screen it left.
#[test]
fn ctrl_z_under_the_wedge_banner_or_the_busy_modal_suspends_without_the_engine() {
    let banner = ENGINE_BUSY_MODAL_THRESHOLD / 10;
    for (wedge, observed_for) in [
        (WedgeKind::ReadSide, ENGINE_BUSY_MODAL_THRESHOLD),
        (WedgeKind::WriteSide, ENGINE_BUSY_MODAL_THRESHOLD),
        (WedgeKind::ReadSide, banner),
        (WedgeKind::WriteSide, banner),
    ] {
        let mut m = model();
        let _ = update(
            &mut m,
            Msg::EngineLiveness {
                wedge: Some(wedge),
                observed_for,
            },
        );
        let modal = observed_for >= ENGINE_BUSY_MODAL_THRESHOLD;
        assert_eq!(
            m.engine_busy().is_some(),
            modal,
            "the modal opens past the bound and not before it"
        );
        let effects = update(&mut m, key("<C-z>"));
        assert!(
            matches!(
                &effects[..],
                [Effect::LendTerminal(crate::msg::TerminalLoan::Shell)]
            ),
            "{wedge:?} {observed_for:?}: {effects:?}"
        );
        let _ = update(
            &mut m,
            Msg::TerminalReturned(crate::msg::LoanOutcome::Resumed),
        );
        assert_eq!(
            m.engine_busy().is_some(),
            modal,
            "{wedge:?} {observed_for:?}: fg changed the modal"
        );
    }
}

/// A `<C-w>` the windowed tree was holding, with the count or `g` typed
/// behind it, is dropped by a chord passed on from it: nvim receives the
/// chord alone, no window leave is recorded or confirmed, the tree keeps
/// the keyboard, and nothing is left armed for the tree's next key.
#[test]
fn a_held_window_prefix_is_dropped_by_a_chord() {
    for prefix in [
        &["<C-w>"][..],
        &["<C-w>", "3"],
        &["<C-w>", "g"],
        &["<C-w>", "1", "2", "g"],
    ] {
        let mut m = focused_windowed_tree();
        claim_invocations(&mut m, &[("window", "<M-f>")]);
        for held in prefix {
            let _ = update(&mut m, key(held));
        }
        let effects = update(&mut m, key("<M-f>"));
        assert_eq!(meta_inputs(&effects), ["<M-f>"], "{prefix:?}: {effects:?}");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Rpc(RpcCall::ConfirmWindowLeave))),
            "{prefix:?}: a dropped prefix is no window leave: {effects:?}"
        );
        assert_eq!(
            m.engine.grids().native_pane_focus(),
            Some(crate::native::geometry::NativeSurface::Tree),
            "{prefix:?}: the tree lost the keyboard"
        );
        assert_eq!(m.pending_chord, None, "{prefix:?}");
        let effects = update(&mut m, key(">"));
        assert!(
            effects.is_empty(),
            "{prefix:?}: the `>` after the chord resized the tree: {effects:?}"
        );
    }
}

/// A count reaches view's own window keys: `<C-w>3>` in each surface's own
/// window steps its share three times, sending nothing to nvim, and leaves
/// the share and the resize exactly where three single `<C-w>>` presses
/// leave them. `<C-w>3m` enters the resize mode as `<C-w>m` does.
#[test]
fn a_count_reaches_view_s_own_window_keys() {
    use crate::native::geometry::{clamp_panel_width, PANEL_WIDTH_STEP_PCT};
    let mut walked = Vec::new();
    for (index, (name, ..)) in keyboard_surfaces().into_iter().enumerate() {
        let fresh = || keyboard_surfaces().swap_remove(index).1;
        let Focus::Pane(surface) = fresh().focus() else {
            continue;
        };
        walked.push(name);
        let mut counted = fresh();
        let start = counted.sidebar_share(surface);
        let effects: Vec<Effect> = ["<C-w>", "3", ">"]
            .into_iter()
            .flat_map(|k| update(&mut counted, key(k)))
            .collect();
        assert!(meta_inputs(&effects).is_empty(), "{name}: {effects:?}");
        let want = clamp_panel_width(i64::from(start) + 3 * i64::from(PANEL_WIDTH_STEP_PCT));
        assert!(
            want > start,
            "{name}: the fixture leaves no room for three steps"
        );
        assert_eq!(counted.sidebar_share(surface), want, "{name}: {effects:?}");
        let mut single = fresh();
        let mut last = Vec::new();
        for _ in 0..3 {
            last = ["<C-w>", ">"]
                .into_iter()
                .flat_map(|k| update(&mut single, key(k)))
                .collect();
        }
        assert_eq!(single.sidebar_share(surface), want, "{name}");
        // each request carries its own generation, which the counted resize
        // spends once and the single steps three times
        let unnumbered = |effects: &[Effect]| -> Vec<Effect> {
            effects
                .iter()
                .cloned()
                .map(|effect| match effect {
                    Effect::Rpc(RpcCall::SetWindowSize {
                        win, width, height, ..
                    }) => Effect::Rpc(RpcCall::SetWindowSize {
                        win,
                        width,
                        height,
                        generation: 0,
                    }),
                    other => other,
                })
                .collect()
        };
        assert_eq!(
            format!("{:?}", unnumbered(&effects)),
            format!("{:?}", unnumbered(&last)),
            "{name}: the counted resize differs from a single step's"
        );
        assert_eq!(counted.focus(), Focus::Pane(surface), "{name}");

        let mut mode = fresh();
        let effects: Vec<Effect> = ["<C-w>", "3", "m"]
            .into_iter()
            .flat_map(|k| update(&mut mode, key(k)))
            .collect();
        assert!(effects.is_empty(), "{name}, <C-w>3m: {effects:?}");
        assert!(
            mode.resize_mode().is_some(),
            "{name}: <C-w>3m entered no resize mode"
        );
    }
    assert_eq!(
        walked,
        [
            "windowed tree",
            "windowed agent panel",
            "windowed message stream",
            "windowed picture viewer"
        ]
    );
}

/// `0` right behind `<C-w>` starts no count, as in nvim, where `<C-w>0` is
/// no command: the pair goes to nvim at once and the next key follows it
/// alone. Behind a digit `0` extends the count.
#[test]
fn a_zero_behind_the_window_prefix_starts_no_count() {
    let mut m = focused_windowed_tree();
    let effects: Vec<Effect> = ["<C-w>", "0"]
        .into_iter()
        .flat_map(|k| update(&mut m, key(k)))
        .collect();
    assert_eq!(meta_inputs(&effects), ["<C-w>0"], "{effects:?}");
    assert!(
        matches!(
            effects.last(),
            Some(Effect::Rpc(RpcCall::ConfirmWindowLeave))
        ),
        "<C-w>0: {effects:?}"
    );
    assert_eq!(m.pending_chord, None);
    let effects = update(&mut m, key("s"));
    assert_eq!(meta_inputs(&effects), ["s"], "<C-w>0s: {effects:?}");
    let mut m = focused_windowed_tree();
    let effects: Vec<Effect> = ["<C-w>", "1", "0", "j"]
        .into_iter()
        .flat_map(|k| update(&mut m, key(k)))
        .collect();
    assert_eq!(meta_inputs(&effects), ["<C-w>10j"], "<C-w>10j: {effects:?}");
}

/// The windowed tree's own `d`, `a` and `r` raise its delete, create and
/// rename prompts. Alt with the same letter is a chord for nvim and opens
/// none of them.
#[test]
fn a_meta_letter_on_the_windowed_tree_raises_none_of_its_prompts() {
    for notation in ["<M-d>", "<M-a>", "<M-r>"] {
        let mut m = focused_windowed_tree();
        let effects = update(&mut m, key(notation));
        assert!(
            matches!(
                &effects[..],
                [
                    Effect::Rpc(RpcCall::FocusPreviousWindow),
                    Effect::Rpc(RpcCall::Input { notation: sent }),
                    Effect::Rpc(RpcCall::ConfirmWindowLeave),
                ] if sent == notation
            ),
            "{notation}: {effects:?}"
        );
    }
}

/// A chord nvim maps to one of view's verbs, pressed in a windowed tree,
/// agent panel or message stream, reaches nvim with the cursor still in
/// that window, which is the tile the verb acts on. A Meta chord and a
/// Super chord alike.
#[test]
fn a_view_chord_in_a_windowed_surface_runs_on_that_surface() {
    for (build, notation) in [
        focused_windowed_tree as fn() -> Model,
        focused_windowed_agent,
        focused_windowed_notifications,
    ]
    .into_iter()
    .flat_map(|build| [(build, "<M-t>"), (build, "<D-t>")])
    {
        let mut m = build();
        let claimed = vec![
            crate::native::mappings::MappingClaim::new("window", notation, false)
                .with_keys(Some(notation.to_string())),
        ];
        let _ = update(
            &mut m,
            Msg::MappingsClaimed {
                claimed,
                colon_mapped: false,
                generation: 0,
            },
        );
        let effects = update(&mut m, key(notation));
        assert!(
            matches!(
                effects.first(),
                Some(Effect::Rpc(RpcCall::Input { notation: sent })) if sent == notation
            ),
            "{notation}: {effects:?}"
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Rpc(RpcCall::FocusPreviousWindow))),
            "{notation} left the tree before its verb ran: {effects:?}"
        );
    }
}

/// The cancel half of the same producer: `<C-c>` with nothing in flight has
/// no turn to cancel, so it is a no-op rather than reaching
/// `AiWorker::dispatch`'s own "no active session" surface for a key the
/// panel itself could have refused instead.
#[test]
fn ctrl_c_with_no_turn_in_flight_cancels_nothing() {
    let mut m = entered_ai_panel_model();
    let effects = update(&mut m, key("<C-c>"));
    assert!(effects.is_empty());
}

/// `<C-c>` while a turn is in flight emits `Effect::Ai(AiCommand::Cancel)`
/// -- the key `<Esc>` cannot serve, since `<Esc>` already un-enters the
/// panel on this same match arm.
#[test]
fn ctrl_c_with_a_turn_in_flight_emits_cancel() {
    let mut m = entered_ai_panel_model();
    let _ = update(&mut m, key("h"));
    let _ = update(&mut m, key("<CR>"));
    assert!(m.ai_panel().turn_in_flight);

    let effects = update(&mut m, key("<C-c>"));

    assert!(
        matches!(effects.as_slice(), [Effect::Ai(AiCommand::Cancel)]),
        "expected one AiCommand::Cancel, got {effects:?}"
    );
}

/// The in-panel route to the same slot the `dismiss` verb clears: the crash
/// banner's reader is by construction inside an entered panel, where the
/// composer consumes every printable, so dismissal needs a named notation
/// the composer excludes.
#[test]
fn ctrl_d_while_entered_clears_a_set_local_error() {
    let mut m = entered_ai_panel_model();
    m.ai_panel_mut().local_error = Some("the agent exited".to_string());
    m.dirty = false;

    let effects = update(&mut m, key("<C-d>"));

    assert!(effects.is_empty());
    assert_eq!(m.ai_panel().local_error, None);
    assert!(m.dirty);
}

/// `<C-d>` with no banner set is swallowed like any other unmapped named
/// key: no effect, no repaint, and nothing lands in the composer.
#[test]
fn ctrl_d_with_no_local_error_is_a_noop_and_types_nothing() {
    let mut m = entered_ai_panel_model();
    m.dirty = false;

    let effects = update(&mut m, key("<C-d>"));

    assert!(effects.is_empty());
    assert_eq!(m.ai_panel().input(), "");
    assert!(!m.dirty);
}

/// A request auto-opens the panel without taking focus (see
/// `auto_opened_permission_model`'s doc): `AiPanelState::focused` stays
/// `false`, so `Model::takes_focus_now` never names the AI overlay and
/// `model.focus()` reports `Focus::Engine` here exactly as if the panel
/// were not on the stack at all -- a `y` typed right after must still
/// reach the engine as ordinary input. Dropping `takes_focus_now`'s
/// `ai_entered` check (making `Ai` unconditionally focus-taking) is
/// exactly the mutation this fails under.
#[test]
fn a_y_typed_while_the_panel_is_auto_opened_but_not_focused_reaches_the_engine() {
    let mut m = auto_opened_permission_model();
    assert!(m.ai_panel_overlay_open());
    assert!(!m.ai_panel().focused);

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".to_string(),
        }),
    );

    assert!(
        matches!(effects.as_slice(), [Effect::Rpc(RpcCall::Input { .. })]),
        "an auto-opened, unfocused panel must never intercept a keystroke: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_permission.is_some(),
        "the prompt is untouched by a keystroke that reached the engine instead"
    );
}

/// Closing the panel while a request is still pending (the user can always
/// dismiss the sidebar without answering) must not leave the intercept
/// live. `route_key`'s guard no longer names the overlay's own presence at
/// all -- it is `close_ai_panel` that must clear `AiPanelState::focused` at
/// the single point every close goes through (see `Model::close_ai_panel`'s
/// doc); dropping that line is exactly the mutation this fails under, not
/// any check inside `route_key` itself.
#[test]
fn a_y_typed_after_closing_the_panel_with_a_permission_still_pending_reaches_the_engine() {
    let mut m = pending_permission_model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "close".to_string(),
        },
    );
    assert!(!m.ai_panel_overlay_open());
    assert!(!m.ai_panel().focused, "close_ai_panel clears focused too");
    assert!(
        m.ai_panel().pending_permission.is_some(),
        "closing the sidebar does not answer the request it leaves behind"
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".to_string(),
        }),
    );

    assert!(
        matches!(effects.as_slice(), [Effect::Rpc(RpcCall::Input { .. })]),
        "a closed, unfocused panel must never intercept a keystroke: {effects:?}"
    );
}

/// A picker (or any other focus-taking overlay) opened on top of an
/// entered, pending permission must take the key for itself: overlay
/// stack order, not which overlay was entered first, decides
/// `model.focus()` (`focused_overlay` walks the stack topmost-first), so
/// the tree pushed on top outranks the AI panel underneath it even though
/// `AiPanelState::focused` is still `true`. This is what would break if
/// `focused_overlay`/`focused_overlay_mut`/`pop_focused_overlay` stopped
/// walking the stack in order.
#[test]
fn a_y_typed_while_another_overlay_holds_focus_reaches_that_overlay_not_the_permission() {
    let mut m = pending_permission_model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(matches!(m.focus(), Focus::Native(_)));
    assert!(
        m.ai_panel().focused,
        "the ai panel's own focused flag is untouched by another overlay opening on top of it"
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".to_string(),
        }),
    );

    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Ai(AiCommand::AnswerPermission { .. }))),
        "a key reaching another focus-taking overlay must never answer the \
         permission underneath it: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_permission.is_some(),
        "the request stays open; the tree overlay took the key instead"
    );
}

/// The round-3 hazard, generalized: excluding only `"insert"` left `y`/`n`
/// live in every other mode too -- visual, replace, operator-pending,
/// terminal -- because the old guard asked what mode the engine was in
/// instead of who owned the keyboard. The new gate never reads
/// `model.engine.mode` at all: real focus is the only thing that decides,
/// so an un-entered panel lets `y` reach the engine identically no matter
/// what mode it is left in, unlike the guard this replaces which would
/// have passed a mode-only exclusion list no matter how long it grew.
#[test]
fn a_y_typed_while_not_entered_reaches_the_engine_in_every_engine_mode() {
    for mode in [
        "",
        "normal",
        "insert",
        "visual",
        "replace",
        "cmdline_normal",
        "terminal",
    ] {
        let mut m = auto_opened_permission_model();
        m.engine.mode.current = mode.to_string();

        let effects = update(
            &mut m,
            Msg::Key(Key {
                notation: "y".to_string(),
            }),
        );

        assert!(
            matches!(effects.as_slice(), [Effect::Rpc(RpcCall::Input { .. })]),
            "mode {mode:?}: an un-entered panel must never intercept a keystroke: {effects:?}"
        );
        assert!(
            m.ai_panel().pending_permission.is_some(),
            "mode {mode:?}: the prompt stays open; the keystroke reached nvim instead"
        );
    }
}

#[test]
fn an_unmatched_key_leaves_the_trust_prompt_open() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "z".to_string(),
        }),
    );
    assert!(
        effects.is_empty(),
        "an unmatched key must not resolve the prompt: {effects:?}"
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Prompt(_))
        ),
        "the trust prompt must stay open on an unmatched key"
    );
}

#[test]
fn ai_trust_resolved_true_re_dispatches_the_interrupted_feature_invoke() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::AiTrustResolved {
            trusted: true,
            verb: "toggle".to_string(),
        },
    );
    assert!(m.ai_trusted);
    assert!(
        m.overlays()
            .iter()
            .all(|o| !matches!(o.kind, OverlayKind::Prompt(_))),
        "a successful resolution must not reopen the gate: {:?}",
        m.overlays()
    );
    // the re-dispatched invoke must reach the real panel toggle, not the
    // "must not go quiet" notice a still-unregistered verb falls to (see
    // `a_trusted_ai_invoke_never_opens_the_trust_prompt`) -- proving that is
    // the whole point of this test, not merely that the gate stays shut
    assert!(
        matches!(m.overlays().last().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "answering Yes must complete the interrupted `ai` invoke in one flow, \
             not close the prompt with nothing behind it: {:?}",
        m.overlays()
    );
    assert!(
        effects.is_empty(),
        "opening the agent panel issues no effect of its own: {effects:?}"
    );
}

#[test]
fn ai_trust_resolved_false_toasts_the_way_back_in() {
    let mut m = model();
    m.ai_trusted = true; // prove the fold actually runs, not just reads a default
    let effects = update(
        &mut m,
        Msg::AiTrustResolved {
            trusted: false,
            verb: String::new(),
        },
    );
    assert!(!m.ai_trusted);
    assert!(
        !effects.is_empty(),
        "a false resolution must notify the user"
    );
    let entry = m
        .engine
        .messages
        .entries
        .last()
        .expect("the notice must reach the message surface");
    let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
    assert!(
        text.contains(":View ai"),
        "the notice must name the way back in, got {text:?}"
    );
}

#[test]
fn a_trusted_project_never_reprompts_within_the_same_session() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: String::new(),
        },
    );
    m.note_frame_painted();
    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".to_string(),
        }),
    );
    // the executor's own round trip is out of this crate's reach; the bin
    // feeds this back once TrustStore::set_trusted succeeds (see
    // crates/view/src/runtime.rs) -- "toggle" is what the bare invoke
    // above already resolved before opening the trust prompt
    let _ = update(
        &mut m,
        Msg::AiTrustResolved {
            trusted: true,
            verb: "toggle".to_string(),
        },
    );
    assert!(m.ai_trusted);
    assert!(
        matches!(m.overlays().last().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "the resolved re-dispatch must complete the interrupted invoke and \
             open the panel in the same flow: {:?}",
        m.overlays()
    );

    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        m.overlays()
            .iter()
            .all(|o| !matches!(o.kind, OverlayKind::Prompt(_))),
        "a second ai invoke in the same session must not reopen the gate: {:?}",
        m.overlays()
    );
    assert!(
        effects.is_empty(),
        "toggling the agent panel issues no effect of its own: {effects:?}"
    );
}

#[test]
fn a_prompt_opening_over_an_open_picker_takes_focus_and_returns_it_on_resolve() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let picker_id = match m.focus() {
        Focus::Native(id) => id,
        other => unreachable!("FeatureInvoke picker files must open a Picker overlay: {other:?}"),
    };

    // the same real msg_show + cmdline_show pairing
    // a_confirm_questions_toast_lives_exactly_as_long_as_the_prompt_does
    // captured against the pinned engine
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::MsgShow {
                kind: "confirm".into(),
                content: vec![(0, "Save changes?".into())],
                replace_last: false,
            },
            UiEvent::Flush,
        ]),
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::CmdlineShow {
                content: vec![],
                pos: 0,
                firstc: String::new(),
                prompt: "[Y]es, (N)o: ".into(),
                indent: 0,
                level: 1,
            },
            UiEvent::Flush,
        ]),
    );

    let prompt_id = match m.focus() {
        Focus::Native(id) => id,
        other => unreachable!("MsgShow must open a Prompt overlay over the picker: {other:?}"),
    };
    assert_ne!(
        prompt_id, picker_id,
        "the prompt must be a distinct, new overlay"
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "the prompt must stack over the picker, not replace it"
    );
    assert!(
        matches!(m.overlays()[0].kind, OverlayKind::Picker(_)),
        "the picker must remain underneath the prompt: {:?}",
        m.overlays()
    );

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }, UiEvent::Flush]),
    );
    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".into(),
        }),
    );

    assert_eq!(
        m.focus(),
        Focus::Native(picker_id),
        "resolving the prompt must return focus to the picker underneath it"
    );
    assert_eq!(
        m.overlays().len(),
        1,
        "the resolved prompt must be gone from the stack"
    );
}

/// The real close path a user takes to abandon a picker: `<Esc>` routed
/// through `update()`, not a direct `model.pop_focused_overlay()` call, must
/// emit `Effect::PickerClose` so the matcher worker drops its live
/// `Session` and stops any `Files` scan still walking a huge tree (see
/// `Effect::PickerClose`'s own doc). Disabling the emission at the
/// `Msg::Key` `<Esc>`-on-Picker arm makes this fail by name.
#[test]
fn esc_on_an_open_picker_emits_picker_close() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Picker(_))
        ),
        "FeatureInvoke picker/files must open a Picker overlay on top"
    );

    // cleared so the dirty assertion below can only be satisfied by the
    // close arm itself, not by the open that preceded it
    m.dirty = false;
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".into(),
        }),
    );

    assert!(m.overlays().is_empty(), "Esc must close the picker overlay");
    assert!(
        matches!(effects.as_slice(), [Effect::PickerClose]),
        "closing the picker via Esc must emit exactly Effect::PickerClose: \
             {effects:?}"
    );
    // the paint loop repaints only when dirty, and a pop produces no
    // engine redraw: without this the closed picker stays on screen
    // until some unrelated event repaints (observed as a bench desync
    // whose failure screen still showed the popped overlay)
    assert!(m.dirty, "closing the picker must mark the model dirty");
}

/// A candidate landing in `Msg::PickerResults` must itself trigger a
/// preview request for the now-selected row: the first selection is
/// established there, before any selection key is pressed. Disabling
/// `picker_preview_request`'s call in that arm makes this fail by name.
#[test]
fn picker_results_issues_a_preview_request_for_the_selected_candidate() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let generation = m.picker_mut().expect("picker must be open").generation();

    let effects = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![crate::native::picker::PickerItem::new("a.rs")],
        },
    );

    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::PreviewBufferWindow { path, first_line: 1, .. })]
                if path.ends_with("a.rs")
        ),
        "a fresh result set must issue exactly one preview request for \
             the selected candidate: {effects:?}"
    );
}

/// A `LiveGrep` query commonly streams several result batches while the
/// scan is still running, and a later batch reordering rows without
/// changing the *selected* candidate must not re-issue a preview
/// request for a path already current or in flight -- two successive
/// `PickerResults` batches selecting the same first row must together
/// issue exactly one `PreviewBufferWindow` request, not two. Reverting
/// `PickerState::refresh_preview`'s dedupe check makes this fail by
/// name (it would then see two).
#[test]
fn two_result_batches_with_the_same_selection_issue_one_preview_request() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let generation = m.picker_mut().expect("picker must be open").generation();

    let first = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![
                crate::native::picker::PickerItem::new("a.rs"),
                crate::native::picker::PickerItem::new("b.rs"),
            ],
        },
    );
    assert!(
        matches!(
            first.as_slice(),
            [Effect::Rpc(RpcCall::PreviewBufferWindow { path, .. })] if path.ends_with("a.rs")
        ),
        "the first batch must issue the usual single preview request: {first:?}"
    );

    // a second, streamed batch: still selecting the first row (`a.rs`),
    // just a longer result list -- the selection itself never changed
    let second = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![
                crate::native::picker::PickerItem::new("a.rs"),
                crate::native::picker::PickerItem::new("b.rs"),
                crate::native::picker::PickerItem::new("c.rs"),
            ],
        },
    );
    assert!(
        second.is_empty(),
        "a second batch that keeps the same selection must issue no new \
             preview request: {second:?}"
    );
}

/// The falsifiable check `PickerState::apply_preview`'s own doc names,
/// driven through `update()`: a reply tagged with a preview generation
/// this session has since superseded (a newer selection issued its own
/// preview request before the old one answered) must be dropped, not
/// merged -- a naive always-apply handler passes every other preview
/// test and only this one catches it.
#[test]
fn a_preview_reply_for_a_stale_generation_is_dropped() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let generation = m.picker_mut().expect("picker must be open").generation();
    let _ = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![crate::native::picker::PickerItem::new("a.rs")],
        },
    );
    let stale_generation = m
        .picker_mut()
        .expect("picker must be open")
        .preview_generation();

    // a second result set whose first row now names a *different*
    // candidate (`b.rs`, not `a.rs`) -- the dedupe `refresh_preview`
    // applies (see its own doc) only skips a request for a path
    // already current, so a genuinely new selection still allocates a
    // fresh preview generation, superseding the one just captured
    let _ = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![crate::native::picker::PickerItem::new("b.rs")],
        },
    );

    let _ = update(
        &mut m,
        Msg::PickerPreviewReply {
            generation: stale_generation,
            path: "/tmp/a.rs".to_string(),
            loaded: true,
            lines: vec!["stale content".to_string()],
        },
    );

    assert!(
        m.picker_mut()
            .expect("picker must still be open")
            .view()
            .preview
            .is_empty(),
        "a reply tagged with a superseded preview generation must never reach \
             the pane"
    );
}

/// `loaded: true` is applied straight to the preview pane, with no disk
/// fallback issued -- the RPC answer already carries nvim's own
/// authoritative content, modified-but-unsaved or not (see
/// `docs/picker-preview-wire-capture.md` case 3).
#[test]
fn a_loaded_preview_reply_applies_its_lines_and_issues_no_fallback() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let generation = m.picker_mut().expect("picker must be open").generation();
    let _ = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![crate::native::picker::PickerItem::new("a.rs")],
        },
    );
    let preview_generation = m
        .picker_mut()
        .expect("picker must be open")
        .preview_generation();

    let effects = update(
        &mut m,
        Msg::PickerPreviewReply {
            generation: preview_generation,
            path: "/tmp/a.rs".to_string(),
            loaded: true,
            lines: vec![
                "modified line one".to_string(),
                "modified line two".to_string(),
            ],
        },
    );

    assert!(
        effects.is_empty(),
        "a loaded reply must not also issue a disk-fallback effect: {effects:?}"
    );
    assert_eq!(
        *m.picker_mut()
            .expect("picker must still be open")
            .view()
            .preview,
        [
            "modified line one".to_string(),
            "modified line two".to_string()
        ]
    );
}

/// `loaded: false` means nvim has no buffer open for the candidate; the
/// only remaining source of truth is disk, handed off to
/// `Effect::PickerPreviewFallbackWindow` rather than treated as "nothing
/// to preview" (see `update`'s `Msg::PickerPreviewReply` arm doc).
#[test]
fn an_unloaded_preview_reply_issues_a_disk_fallback_effect() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let generation = m.picker_mut().expect("picker must be open").generation();
    let _ = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![crate::native::picker::PickerItem::new("a.rs")],
        },
    );
    let preview_generation = m
        .picker_mut()
        .expect("picker must be open")
        .preview_generation();

    let effects = update(
        &mut m,
        Msg::PickerPreviewReply {
            generation: preview_generation,
            path: "/tmp/a.rs".to_string(),
            loaded: false,
            lines: Vec::new(),
        },
    );

    assert!(
        matches!(
            effects.as_slice(),
            [Effect::PickerPreviewFallbackWindow {
                generation,
                path,
                first_line: 1,
                line_count: crate::native::picker::PREVIEW_WINDOW_LINES,
            }]
                if *generation == preview_generation && path == "/tmp/a.rs"
        ),
        "loaded: false must hand off to the disk-fallback effect, echoing the \
             same generation, path and window: {effects:?}"
    );
}

/// `Msg::PickerPreviewFile` is the disk-fallback read's own answer,
/// gated on the same preview generation as an RPC reply -- a stale
/// fallback landing after a newer selection's own request is issued
/// must be dropped on the identical terms.
#[test]
fn a_picker_preview_file_reply_applies_disk_fallback_lines() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    let generation = m.picker_mut().expect("picker must be open").generation();
    let _ = update(
        &mut m,
        Msg::PickerResults {
            generation,
            items: vec![crate::native::picker::PickerItem::new("a.rs")],
        },
    );
    let preview_generation = m
        .picker_mut()
        .expect("picker must be open")
        .preview_generation();

    let effects = update(
        &mut m,
        Msg::PickerPreviewFile {
            generation: preview_generation,
            lines: Some(vec!["disk line one".to_string()]),
        },
    );

    assert!(effects.is_empty());
    assert_eq!(
        *m.picker_mut()
            .expect("picker must still be open")
            .view()
            .preview,
        ["disk line one".to_string()]
    );
}

#[test]
fn a_bare_view_command_is_answered_with_what_it_could_have_asked_for() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: String::new(),
            verb: String::new(),
        },
    );
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::ScheduleToastExpiry { .. }, Effect::Rpc(RpcCall::Input { notation })]
                if notation == ":View "
        ),
        "a bare :View's usage notice must schedule its own expiry the same way \
             every other locally-synthesized notice does, and reopen the cmdline \
             pre-seeded with the command name so its own completion is one <Tab> \
             away inside the palette: {effects:?}"
    );
    let entry = m
        .engine
        .messages
        .entries
        .last()
        .expect("a bare :View must still reach the user");
    let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
    assert!(
        !text.contains("  "),
        "a bare invocation must not render its two empty tokens as a gap, got {text:?}"
    );
    for form in crate::native::mappings::invocations() {
        assert!(
            text.contains(&form),
            "the usage line must offer {form}, got {text:?}"
        );
    }
    assert!(m.dirty);
}

#[test]
fn a_bare_view_command_reopens_the_cmdline_seeded_with_the_command_name() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: String::new(),
            verb: String::new(),
        },
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Input { notation }) if notation == ":View ")),
        "a bare :View must reopen the cmdline pre-seeded with its own command \
             name, so :View<Tab> completion is one keystroke away: {effects:?}"
    );
}

#[test]
fn an_unmatched_named_invocation_gets_only_the_notice_not_a_cmdline_reopen() {
    // only the truly bare (feature="", verb="") case is discoverability;
    // a typo'd or not-yet-handled named form (e.g. a stale default map)
    // must not replay itself back into the cmdline, since there is
    // nothing about it a reopened `:View ` prompt would fix
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "nonexistent".to_string(),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Input { .. }))),
        "an unmatched named invocation must not reopen the cmdline: {effects:?}"
    );
}

#[test]
fn a_native_invoke_notice_is_wired_through_the_same_choke_point_as_a_wire_toast() {
    // a native notice must flow through the same classify/expire/history
    // path a wire toast does: it must schedule the identical
    // ScheduleToastExpiry effect and land in ToastHistory that a
    // wire-decoded UiEvent::MsgShow transient toast gets, or an idle
    // editor keeps the notice on screen forever and it's invisible to
    // a future :messages view
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: String::new(),
            verb: String::new(),
        },
    );
    let entry = m
        .engine
        .messages
        .entries
        .last()
        .expect("the invoke notice must reach the message surface");
    assert!(
        matches!(
            &effects[..],
            [Effect::ScheduleToastExpiry { id, after }, Effect::Rpc(RpcCall::Input { .. })]
                if *id == entry.id() && *after == crate::native::toast::TRANSIENT_TOAST_TIMEOUT
        ),
        "expected a ScheduleToastExpiry for {:?} after {:?}, followed by the bare \
             invocation's cmdline-reopen effect, got {effects:?}",
        entry.id(),
        crate::native::toast::TRANSIENT_TOAST_TIMEOUT
    );
    let recorded = m
        .engine
        .toast_history
        .entries()
        .next()
        .expect("the invoke notice must land in scrollback history, not just on screen");
    assert_eq!(
        recorded.id(),
        entry.id(),
        "history must record the same entry that's on screen, not a stale one"
    );
}

/// The `MessageId`s the effects in `effects` arm a dismissal timer for, in
/// order. The slot model's whole claim is about *how many* timers are armed
/// and *which* entry each names, so every slot test reads both out of the
/// same place.
fn armed_slots(effects: &[Effect]) -> Vec<crate::model::MessageId> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::ScheduleToastExpiry { id, .. } => Some(*id),
            _ => None,
        })
        .collect()
}

fn echomsg(text: &str) -> UiEvent {
    UiEvent::MsgShow {
        kind: "echomsg".into(),
        content: vec![(0, text.into())],
        replace_last: false,
    }
}

#[test]
fn a_toast_behind_another_starts_its_timer_when_it_reaches_the_top() {
    // the rule, as a test: a notice that arrived behind
    // another has not been read yet, so its timer must not have been
    // running while it was queued -- it starts on the expiry that promotes
    // it, at the full timeout, not at whatever was left of one armed when
    // it arrived
    let mut m = started_model();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![echomsg("first"), echomsg("second")]),
    );
    let first = m.engine.messages.entries[0].id();
    let second = m.engine.messages.entries[1].id();
    assert_eq!(
        armed_slots(&effects),
        vec![first],
        "two toasts in one flush must arm one timer, for the one at the top \
         of the stack: {effects:?}"
    );

    let effects = update(&mut m, Msg::ToastExpired { id: first });
    assert_eq!(
        visible_texts(&m),
        vec!["second".to_string()],
        "the top slot's expiry must retire that entry alone"
    );
    assert_eq!(
        armed_slots(&effects),
        vec![second],
        "the entry promoted into the top slot must have its timer armed \
         there and then: {effects:?}"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ScheduleToastExpiry { after, .. }
                if *after == crate::native::toast::TRANSIENT_TOAST_TIMEOUT)),
        "the promoted entry gets a full timeout, not the remainder of \
         anything: {effects:?}"
    );
}

#[test]
fn only_the_top_slot_arms_a_timer() {
    // one timer thread for the whole stack, however deep it gets: a timer
    // per entry is what expires a notice the user has not reached yet
    let mut m = started_model();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            echomsg("one"),
            echomsg("two"),
            echomsg("three"),
            echomsg("four"),
        ]),
    );
    let top = m.engine.messages.entries[0].id();
    assert_eq!(
        armed_slots(&effects),
        vec![top],
        "four toasts must arm exactly one timer, for the top slot: {effects:?}"
    );

    let effects = update(&mut m, Msg::Redraw(vec![echomsg("five")]));
    assert_eq!(
        armed_slots(&effects),
        Vec::new(),
        "a toast arriving at the bottom of a stack whose top slot is \
         already armed must arm nothing at all: {effects:?}"
    );
}

/// `<leader>fp`, as the model sees it.
fn invoke_pause() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "notifications".to_string(),
        verb: "pause".to_string(),
    }
}

#[test]
fn an_expiry_arriving_while_paused_is_ignored() {
    // `Effect::ScheduleToastExpiry` has no cancellation, so the timer armed
    // before the key was pressed is still asleep and still lands. Obeying it
    // retires the notice the user paused in order to read, which is the
    // complaint pause exists to answer.
    let mut m = started_model();
    let _ = update(&mut m, Msg::Redraw(vec![echomsg("read me")]));
    let top = m.engine.messages.entries[0].id();

    let _ = update(&mut m, invoke_pause());
    let _ = update(&mut m, Msg::ToastExpired { id: top });

    assert_eq!(
        visible_texts(&m),
        vec!["read me".to_string()],
        "a timer armed before the pause key must not retire the notice it \
         was armed for"
    );
}

#[test]
fn pausing_disarms_the_slot_timer() {
    let mut m = started_model();
    let effects = update(&mut m, invoke_pause());
    assert_eq!(
        armed_slots(&effects),
        Vec::new(),
        "the pause key itself arms nothing: {effects:?}"
    );

    let effects = update(&mut m, Msg::Redraw(vec![echomsg("frozen")]));
    assert_eq!(
        armed_slots(&effects),
        Vec::new(),
        "a notice reaching the top slot while pause is on gets no timer: \
         {effects:?}"
    );
    assert_eq!(
        visible_texts(&m),
        vec!["frozen".to_string()],
        "pause freezes the timing, it does not stop the stack from taking \
         new notices"
    );
}

#[test]
fn unpausing_arms_the_full_timeout_not_the_remainder() {
    // a notice that was paused mid-read has not been read yet, so it gets
    // the whole window back rather than whatever was left of the timer that
    // was running when the key was pressed
    let mut m = started_model();
    let effects = update(&mut m, Msg::Redraw(vec![echomsg("read me")]));
    let top = m.engine.messages.entries[0].id();
    assert_eq!(armed_slots(&effects), vec![top]);

    let _ = update(&mut m, invoke_pause());
    let effects = update(&mut m, invoke_pause());

    assert_eq!(
        armed_slots(&effects),
        vec![top],
        "leaving pause must re-arm the entry still holding the top slot: \
         {effects:?}"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ScheduleToastExpiry { after, .. }
                if *after == crate::native::toast::TRANSIENT_TOAST_TIMEOUT)),
        "the re-armed slot gets a full timeout: {effects:?}"
    );
}

#[test]
fn unpausing_arms_whichever_slot_the_stack_ended_up_with() {
    // the stack keeps moving while pause is on -- a keypress dismisses the
    // top notice, an `msg_clear` empties it -- so the entry armed on the way
    // out is whichever one is at the front then, not the one that was there
    // when the key was pressed
    let mut m = started_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("first"), echomsg("second")]),
    );
    let first = m.engine.messages.entries[0].id();
    let second = m.engine.messages.entries[1].id();

    let _ = update(&mut m, invoke_pause());
    m.engine.messages.entries.retain(|e| e.id() != first);
    let effects = update(&mut m, invoke_pause());

    assert_eq!(
        armed_slots(&effects),
        vec![second],
        "the slot armed on unpause is the one the stack actually holds: \
         {effects:?}"
    );
}

#[test]
fn a_sticky_entry_does_not_hold_the_slot_queue() {
    // a sticky notice is dismissed deliberately, never by a timer, so it
    // takes no slot -- parked at the top of the stack it would otherwise
    // freeze every transient behind it forever
    let mut m = started_model();
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::MsgShow {
                kind: "emsg".into(),
                content: vec![(0, "boom".into())],
                replace_last: false,
            },
            echomsg("after"),
            echomsg("later"),
        ]),
    );
    let after = m.engine.messages.entries[1].id();
    let later = m.engine.messages.entries[2].id();
    assert_eq!(
        armed_slots(&effects),
        vec![after],
        "the oldest transient behind a sticky entry owns the top slot, and \
         it is the only slot armed: {effects:?}"
    );

    let effects = update(&mut m, Msg::ToastExpired { id: after });
    assert_eq!(
        armed_slots(&effects),
        vec![later],
        "the sticky entry sits ahead of both transients and must not have \
         held the queue: {effects:?}"
    );

    let effects = update(&mut m, Msg::ToastExpired { id: later });
    assert_eq!(
        armed_slots(&effects),
        Vec::new(),
        "nothing is armed once only the sticky entry is left: {effects:?}"
    );
    assert_eq!(
        visible_texts(&m),
        vec!["boom".to_string()],
        "the sticky entry stands through both transients' whole lifetimes"
    );
}

/// The pre-attach key-overflow counter's own family and wording, so these
/// tests read the mechanism `startup.rs`'s `PreAttach::absorb` uses rather
/// than a paraphrase of it.
const OVERFLOW_FAMILY: &str = "view: startup key buffer full";

fn overflow_count(m: &mut Model, dropped: u32) {
    let _ = m.engine.record_native_notice_once(
        OVERFLOW_FAMILY,
        format!("{OVERFLOW_FAMILY}, dropped {dropped} keystrokes"),
    );
}

#[test]
fn a_native_running_count_occupies_one_line() {
    // one line whose text changes, not one entry per update: under slot
    // timers a stacked counter is one full timeout per dropped keystroke
    // before the last of them is even reached
    let mut m = started_model();
    overflow_count(&mut m, 1);
    overflow_count(&mut m, 2);
    overflow_count(&mut m, 3);
    assert_eq!(
        visible_texts(&m),
        vec![format!("{OVERFLOW_FAMILY}, dropped 3 keystrokes")],
        "a native running count must occupy one line, not one per update"
    );
}

#[test]
fn a_native_running_count_steps_over_an_unrelated_notice_standing_behind_it() {
    // the arrangement that tells a family withdrawal apart from "overwrite
    // whatever native line happens to stand last": with an unrelated notice
    // between the counter's two lines, the last-entry rule destroys the
    // unrelated line AND stacks the counter anyway -- both defects at once,
    // in the choke point every message in the editor routes through
    let mut m = started_model();
    overflow_count(&mut m, 1);
    let _ = m
        .engine
        .record_native_notice("view: theme cache rebuilt".to_string(), false);
    overflow_count(&mut m, 2);
    assert_eq!(
        visible_texts(&m),
        vec![
            "view: theme cache rebuilt".to_string(),
            format!("{OVERFLOW_FAMILY}, dropped 2 keystrokes"),
        ],
        "an unrelated native notice must survive the count's next update, \
         and the count must still occupy one line"
    );
}

#[test]
fn a_native_running_count_never_takes_down_a_sticky_notice() {
    // a line that stands until it is dismissed belongs to no other notice's
    // family, so the count lands beside it rather than on top of it
    let mut m = started_model();
    let _ = m.engine.record_native_notice_sticky_once(
        "view: conflict",
        "view: conflict on the toast row".into(),
    );
    overflow_count(&mut m, 1);
    assert_eq!(
        visible_texts(&m),
        vec![
            "view: conflict on the toast row".to_string(),
            format!("{OVERFLOW_FAMILY}, dropped 1 keystrokes"),
        ],
        "a sticky notice must survive an unrelated family's withdrawal"
    );
}

/// A session that handed the messages surface back to a config whose
/// notifier is a plugin's, which is the pair that routes view's notices
/// away from the toast stack.
fn handed_back_model_with_a_plugin_notifier() -> Model {
    let mut m = started_model();
    m.attach_surfaces(vec![Ext::LineGrid, Ext::Multigrid]);
    let _ = update(&mut m, Msg::NotifySinkRead { foreign: true });
    m
}

/// The reading names a `vim.notify` inside a process, and a restart ends
/// that process. Kept across one, the flag sends the restart window's own
/// notices -- the engine-down condition, the recovery report -- through a
/// notifier that is not there any more, and view paints nothing in their
/// place. The replacement's takeover answers again.
#[test]
fn a_restart_forgets_the_notifier_the_dead_engine_was_speaking_to() {
    let mut m = handed_back_model_with_a_plugin_notifier();
    assert!(
        m.engine.messages.speaks_notices(),
        "the fixture must be the speaking session for this to prove anything"
    );

    m.engine.forget_overlays();

    assert!(
        !m.engine.messages.speaks_notices(),
        "a notice raised in the restart window has nowhere to be spoken, so \
         view paints it"
    );
    let effects = m
        .engine
        .record_native_notice("view: the editor process stopped".to_string(), false);
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Notify { .. }))),
        "nothing may be handed to a vim.notify inside a process that is \
         gone: {effects:?}"
    );
}

/// The claimant notice re-worded by a late hand-back is the same notice
/// saying something else, so a session speaking through a plugin's
/// notifier hears it once.
#[test]
fn a_re_worded_claimant_notice_is_not_spoken_a_second_time() {
    let family = "view: noice.nvim is using ";
    let mut m = handed_back_model_with_a_plugin_notifier();
    let raised = m.engine.record_native_notice_sticky_once(
        family,
        format!("{family}the cmdline, and the ask never reached it."),
    );
    assert!(
        raised
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Notify { .. }))),
        "the fixture must speak the first one for this to prove anything: \
         {raised:?}"
    );

    let re_worded = m
        .engine
        .record_native_notice_once(family, format!("{family}the cmdline, and it did."));

    assert!(
        !re_worded
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Notify { .. }))),
        "the user's notifier already popped this notice; a re-wording that \
         speaks again is two pop-ups for one launch: {re_worded:?}"
    );
    assert!(
        m.engine
            .native_notice_line(family)
            .is_some_and(|line| line.ends_with("and it did.")),
        "the replacement itself must still have happened"
    );
}

/// The session that kept its own notifier hears view's notices through it,
/// and sees no toast: two notifiers anchored to the same corner is the
/// occlusion the hand-back exists to avoid.
#[test]
fn a_handed_back_session_speaks_its_own_notices_through_the_users_notify() {
    let mut m = handed_back_model_with_a_plugin_notifier();

    let effects = m
        .engine
        .record_native_notice("view: theme cache rebuilt".to_string(), false);

    assert_eq!(
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Rpc(RpcCall::Notify { text }) => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec!["view: theme cache rebuilt".to_string()],
        "the notice has to reach the notifier the user kept: {effects:?}"
    );
    assert!(
        visible_texts(&m).is_empty(),
        "nothing of view's may be painted over that notifier: {:?}",
        visible_texts(&m)
    );
    assert!(
        !m.engine.messages.entries.is_empty(),
        "the notice stays on the log all the same -- it is what keeps a \
         repeat from telling the user's notifier the same thing twice"
    );

    let repeat = m
        .engine
        .record_native_notice_once("view: path", "view: path unreadable".to_string());
    assert_eq!(repeat.len(), 1, "the first raise speaks: {repeat:?}");
    assert!(
        m.engine
            .record_native_notice_once("view: path", "view: path unreadable".to_string())
            .is_empty(),
        "and the identical repeat says nothing at all"
    );
}

/// The same notice in the session that owns the surface: view draws it, and
/// nothing is sent to a `vim.notify` view itself took over.
#[test]
fn a_session_that_owns_the_messages_paints_its_notices_and_sends_nothing() {
    let mut m = started_model();
    m.attach_surfaces(vec![Ext::LineGrid, Ext::Messages, Ext::Multigrid]);

    let effects = m
        .engine
        .record_native_notice("view: theme cache rebuilt".to_string(), false);

    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Notify { .. }))),
        "view's own notify is the one standing in this session: {effects:?}"
    );
    assert_eq!(
        visible_texts(&m),
        vec!["view: theme cache rebuilt".to_string()]
    );
}

/// The one notice a handed-back session still paints: the engine being down
/// is exactly when no `vim.notify` of view's can be delivered.
#[test]
fn the_engine_down_condition_is_painted_even_by_a_handed_back_session() {
    let mut m = handed_back_model_with_a_plugin_notifier();

    assert!(m
        .engine
        .messages
        .set_native_condition(Some("view: the editor process stopped")));

    assert_eq!(
        visible_texts(&m),
        vec!["view: the editor process stopped".to_string()],
        "a condition raised while the engine is gone has nowhere else to go"
    );
}

/// The hand-back alone does not route a notice away from the stack. With
/// only nvim's own echo at `vim.notify` there is no float to collide with,
/// and echoing a multi-line notice at `cmdheight = 0` is a blocking
/// hit-enter prompt at startup -- so view keeps painting until a notifier
/// of the user's is actually there.
#[test]
fn a_handed_back_session_with_only_nvims_echo_paints_its_notices() {
    let mut m = started_model();
    m.attach_surfaces(vec![Ext::LineGrid, Ext::Multigrid]);
    let _ = update(&mut m, Msg::NotifySinkRead { foreign: false });

    let effects = m
        .engine
        .record_native_notice("view: theme cache rebuilt".to_string(), false);

    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Notify { .. }))),
        "nvim's echo is not a notifier view may hand a notice to: {effects:?}"
    );
    assert_eq!(
        visible_texts(&m),
        vec!["view: theme cache rebuilt".to_string()],
        "and with nothing else drawing it, view draws it"
    );
}

/// The reading arrives with the takeover, which is a whole config's
/// sourcing after the attach: whatever view raised in between is still on
/// the stack, and the reading is what takes it off.
#[test]
fn the_notifier_reading_settles_a_notice_raised_before_it_arrived() {
    let mut m = started_model();
    m.attach_surfaces(vec![Ext::LineGrid, Ext::Multigrid]);

    let _ = m
        .engine
        .record_native_notice("view: theme cache rebuilt".to_string(), false);
    assert_eq!(
        visible_texts(&m),
        vec!["view: theme cache rebuilt".to_string()],
        "before the reading, painting is the safe answer"
    );

    m.dirty = false;
    let effects = update(&mut m, Msg::NotifySinkRead { foreign: true });
    assert!(
        m.dirty,
        "the frame drawn before the reading is not the frame after it"
    );
    assert!(
        visible_texts(&m).is_empty(),
        "the notifier is drawing now, so view is not: {:?}",
        visible_texts(&m)
    );
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::Notify { text })
                if text == "view: theme cache rebuilt"
        )),
        "a line the reading takes off the stack goes to the notifier that \
         is drawing now, or the user never sees it: {effects:?}"
    );

    let again = update(&mut m, Msg::NotifySinkRead { foreign: true });
    assert!(
        !again
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Notify { .. }))),
        "the probe re-reads the same notifier the takeover found, and the \
         user hears each line once: {again:?}"
    );
}

/// The stack's answer and the attach's answer are one answer: a session
/// hands its notices to the user's notifier exactly when it did not ask
/// nvim for the messages surface.
#[test]
fn what_the_stack_paints_follows_the_ext_set_the_attach_asked_for() {
    let mut m = model();
    assert_eq!(
        m.engine.messages.handed_back(),
        !m.owns(Ext::Messages),
        "a model that never attached anything must already agree with \
         itself: surfaces {:?}",
        crate::native::ext::shipped_multigrid()
    );

    for surfaces in [
        vec![Ext::LineGrid],
        vec![Ext::LineGrid, Ext::Messages],
        vec![Ext::LineGrid, Ext::Messages, Ext::Cmdline, Ext::Multigrid],
        Vec::new(),
    ] {
        m.attach_surfaces(surfaces.clone());
        assert_eq!(
            m.engine.messages.handed_back(),
            !m.owns(Ext::Messages),
            "the stack and the attach disagree about who draws messages \
             for {surfaces:?}"
        );
    }
}

#[test]
fn a_native_notice_asking_for_a_replace_finds_no_nvim_line_to_take() {
    // `replace_last` is nvim's own replace and names nvim's own last line,
    // so a native notice that passes it appends rather than overwriting
    // something view wrote. No production caller passes `true`; this pins
    // the semantics the counter's family mechanism exists instead of
    let mut m = started_model();
    let _ = m
        .engine
        .record_native_notice("view: first".to_string(), false);
    let _ = m
        .engine
        .record_native_notice("view: second".to_string(), true);
    assert_eq!(
        visible_texts(&m),
        vec!["view: first".to_string(), "view: second".to_string()],
        "a native replace must not overwrite a line view raised itself"
    );
}

#[test]
fn a_wire_replace_never_overwrites_a_line_view_raised_itself() {
    // the other half of the same rule: nvim's `replace_last` names the
    // message nvim sent before this one, so a view notice standing at the
    // tail is skipped over rather than dropped for a line nvim never put
    // there
    let mut m = started_model();
    let _ = update(&mut m, Msg::Redraw(vec![echomsg("from nvim")]));
    let _ = m
        .engine
        .record_native_notice("from view".to_string(), false);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "echomsg".into(),
            content: vec![(0, "from nvim, again".into())],
            replace_last: true,
        }]),
    );
    assert_eq!(
        visible_texts(&m),
        vec!["from nvim, again".to_string(), "from view".to_string()],
        "a wire replace must overwrite nvim's own last line and leave \
         view's notice standing"
    );
}

#[test]
fn a_sticky_entry_between_two_transients_is_stepped_over_on_promotion() {
    // the arrangement that tells `find` apart from "skip a leading run":
    // promotion has to step over an entry sitting between the two
    // transients, not merely start past a prefix of excluded ones
    let mut m = started_model();
    let _ = update(&mut m, Msg::Redraw(vec![echomsg("first")]));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "emsg".into(),
            content: vec![(0, "boom".into())],
            replace_last: false,
        }]),
    );
    let _ = update(&mut m, Msg::Redraw(vec![echomsg("second")]));
    let first = m.engine.messages.entries[0].id();
    let second = m.engine.messages.entries[2].id();

    let effects = update(&mut m, Msg::ToastExpired { id: first });
    assert_eq!(
        armed_slots(&effects),
        vec![second],
        "the slot must be promoted past the sticky entry between the two \
         transients: {effects:?}"
    );
    assert_eq!(
        visible_texts(&m),
        vec!["boom".to_string(), "second".to_string()],
        "only the expired transient leaves"
    );
}

#[test]
fn a_stale_expiry_for_a_lower_slot_is_ignored() {
    // only the top slot is ever armed, so an expiry naming anything else
    // came from a timer whose entry has since been overtaken; obeying it
    // would retire a notice that has not had its own turn on screen
    let mut m = started_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("first"), echomsg("second")]),
    );
    let second = m.engine.messages.entries[1].id();

    let effects = update(&mut m, Msg::ToastExpired { id: second });
    assert!(
        effects.is_empty(),
        "a stale expiry must change nothing at all: {effects:?}"
    );
    assert_eq!(
        visible_texts(&m),
        vec!["first".to_string(), "second".to_string()],
        "an expiry for an entry that is not the top slot must be ignored"
    );
}

#[test]
fn a_verb_this_build_does_not_answer_is_told_the_ones_it_does() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "nonesuch".to_string(),
        },
    );
    let entry = m.engine.messages.entries.last().expect("a notice");
    let text: String = entry.content().iter().map(|(_, t)| t.as_str()).collect();
    assert!(
        text.contains("picker files"),
        "an unanswerable verb must be told the forms that work, got {text:?}"
    );
}

#[test]
fn claimed_keys_are_recorded_for_the_handover_report() {
    use crate::native::mappings::MappingClaim;
    let mut m = model();
    let claimed = vec![MappingClaim::new("picker", "<leader>ff", true)];
    let effects = update(
        &mut m,
        Msg::MappingsClaimed {
            claimed: claimed.clone(),
            colon_mapped: false,
            generation: 0,
        },
    );
    assert!(effects.is_empty(), "{effects:?}");
    assert_eq!(
        m.claimed_keys(),
        claimed.as_slice(),
        "the report has no other source for what the keys took"
    );
}

#[test]
fn tree_toggle_opens_a_sidebar_and_issues_both_the_scan_and_the_git_scan() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Tree(_))
        ),
        "toggling tree must open a Tree overlay: {:?}",
        m.overlays()
    );
    let (mut saw_scan, mut saw_git_scan) = (false, false);
    for effect in &effects {
        match effect {
            Effect::TreeScan { .. } => saw_scan = true,
            Effect::TreeGitScan { .. } => saw_git_scan = true,
            _ => {}
        }
    }
    assert!(
        saw_scan,
        "opening a tree must issue its filesystem scan: {effects:?}"
    );
    assert!(
        saw_git_scan,
        "opening a tree must issue its git-status refresh too: {effects:?}"
    );
}

/// A tree or agent panel docked over part of a tile, left or right, gapped
/// or gapless, asks nvim to lay the tile's text out in the part it leaves
/// and places the grid there; closing it asks for the whole slot again.
#[test]
fn a_float_docked_over_a_tile_moves_its_text_beside_the_float() {
    use crate::model::{Look, Panes};
    use crate::native::geometry::{Anchor, SurfaceLayout, SurfacePlacement};
    let legs = [
        (NativeSurface::Tree, "tree", Anchor::Left),
        (NativeSurface::Tree, "tree", Anchor::Right),
        (NativeSurface::Agent, "ai", Anchor::Right),
        (NativeSurface::Agent, "ai", Anchor::Left),
    ];
    for gaps in [true, false] {
        for (surface, feature, anchor) in legs {
            let label = format!("gaps={gaps} {feature} {anchor:?}");
            let look = Look::new(Panes::Tiles, gaps);
            let mut scene =
                crate::model::notice::tests::scene((160, 40), look, &[], 1).expect("one tile fits");
            let m = &mut scene.model;
            m.ai_trusted = true;
            m.surfaces.set_layout(
                surface,
                SurfaceLayout::new(SurfacePlacement::Overlay, anchor, 30),
            );
            let grid = GridId(scene.tiles[0]);
            let (_, col, width, height) = scene.slots[0];
            let full_origin = m.engine.grids().pane_origin(grid).expect("placed").1;
            let toggle = |m: &mut Model| {
                update(
                    m,
                    Msg::FeatureInvoke {
                        generation: None,
                        feature: feature.to_string(),
                        verb: "toggle".to_string(),
                    },
                )
            };
            let requests = |effects: &[Effect]| -> Vec<(u16, u16)> {
                effects
                    .iter()
                    .filter_map(|effect| match effect {
                        Effect::Rpc(RpcCall::TryResizeGrid {
                            grid: asked,
                            width,
                            height,
                        }) if *asked == grid => Some((*width, *height)),
                        _ => None,
                    })
                    .collect()
            };
            let effects = toggle(m);
            let open = m.overlays().last().expect("the float is open");
            let offset = m.look.grid_offset();
            let dock = match m.overlay_gutter(open) {
                Some(gutter) => gutter.col,
                None => m.joined(open).expect("the float joins the lattice").col,
            } - offset;
            let ring = u16::from(gaps);
            let (shown_col, shown_width) = if anchor == Anchor::Left {
                (dock + 1, col + width - dock - 1)
            } else {
                (col, dock - col)
            };
            assert!(
                shown_width < width,
                "{label}: the float covers part of the tile"
            );
            assert_eq!(
                requests(&effects),
                vec![(shown_width - 2 * ring, height - 2 * ring)],
                "{label}: the tile asks for the part the float leaves"
            );
            assert_eq!(
                m.engine.grids().pane_origin(grid).map(|(_, col)| col),
                Some(shown_col + ring),
                "{label}: the text starts inside the part the float leaves"
            );
            let effects = toggle(m);
            assert!(m.overlays().is_empty(), "{label}: the float is closed");
            let whole = look.inner_request((width, height), 0);
            assert_eq!(
                requests(&effects),
                vec![whole],
                "{label}: the tile asks for its whole slot again"
            );
            assert_eq!(
                m.engine.grids().pane_origin(grid).map(|(_, col)| col),
                Some(full_origin),
                "{label}: the text goes back to the slot's origin"
            );
        }
    }
}

#[test]
fn tree_toggle_again_closes_the_sidebar_and_cancels_its_scan_worker() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        m.overlays().is_empty(),
        "a second toggle must close the tree it just opened: {:?}",
        m.overlays()
    );
    // `Effect::TreeClose` flips whatever scan the executor still has
    // running (see `Executor::tree_scan_cancel`'s own doc): closing
    // issues exactly this one effect, not none, so a huge tree closed
    // mid-scan does not leave its worker thread walking unobserved.
    assert!(
        matches!(effects.as_slice(), [Effect::TreeClose]),
        "closing must cancel the scan worker via Effect::TreeClose: {effects:?}"
    );
}

#[test]
fn tree_toggle_while_a_blocked_prompt_is_topmost_opens_beneath_it_without_stealing_focus() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "confirm".into(),
            content: vec![(0, "test".into())],
            replace_last: false,
        }]),
    );
    let prompt_id = match m.focus() {
        Focus::Native(id) => id,
        other => unreachable!("MsgShow must open a Prompt overlay: {other:?}"),
    };
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(OverlayKind::Prompt(_))
    ));

    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let (mut saw_scan, mut saw_git_scan) = (false, false);
    for effect in &effects {
        match effect {
            Effect::TreeScan { .. } => saw_scan = true,
            Effect::TreeGitScan { .. } => saw_git_scan = true,
            _ => {}
        }
    }
    assert!(
        saw_scan && saw_git_scan,
        "opening beneath the prompt must still issue both scans: {effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Native(prompt_id),
        "a tree opening while a blocked prompt is topmost must not \
             steal its focus"
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "the tree must open beneath the prompt, not replace it"
    );
    assert!(
        matches!(m.overlays()[0].kind, OverlayKind::Tree(_)),
        "the tree must sit beneath the prompt on the stack: {:?}",
        m.overlays()
    );
    assert!(
        matches!(m.overlays()[1].kind, OverlayKind::Prompt(_)),
        "the prompt must remain topmost: {:?}",
        m.overlays()
    );
    assert!(
        m.tree_mut().is_some(),
        "the tree must still be reachable so a streamed scan reply can \
             reach it even while the prompt holds focus"
    );
}

#[test]
fn ai_panel_toggle_pushes_then_pops_the_overlay() {
    use crate::native::geometry::Anchor;
    let mut m = model();
    m.ai_trusted = true;
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        effects.is_empty(),
        "opening the agent panel issues no effect of its own: {effects:?}"
    );
    assert!(m.dirty, "opening the panel must trigger a repaint");
    let opened = m.overlays().last().expect("the panel must be on the stack");
    assert!(
        matches!(opened.kind, OverlayKind::Ai),
        "toggling against no open overlay must push OverlayKind::Ai: {:?}",
        m.overlays()
    );
    assert_eq!(
        opened.geometry.anchor,
        Anchor::Right,
        "the panel is anchored right, the mirror of the tree's anchored-left sidebar"
    );
    assert!(
        matches!(m.focus(), Focus::Native(_)),
        "toggle is a deliberate user entry the same as open/focus, so it \
             claims the panel's keyboard focus: {:?}",
        m.focus()
    );

    m.dirty = false;
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        effects.is_empty(),
        "closing the agent panel issues no effect of its own: {effects:?}"
    );
    assert!(m.dirty, "closing the panel must trigger a repaint");
    assert!(
        m.overlays().is_empty(),
        "toggling against an open panel must pop it: {:?}",
        m.overlays()
    );
}

#[test]
fn ai_panel_toggle_re_enters_an_open_panel_the_user_has_escaped_out_of() {
    let mut m = model();
    m.ai_trusted = true;
    let toggle = || Msg::FeatureInvoke {
        generation: None,
        feature: "ai".to_string(),
        verb: "toggle".to_string(),
    };
    let _ = update(&mut m, toggle());
    assert!(m.ai_panel().focused, "the first toggle opens and enters");

    let escaped = press(&mut m, "<Esc>");
    assert!(
        escaped.is_empty(),
        "un-entering is view-local, the key reaches nobody else: {escaped:?}"
    );
    assert!(
        m.ai_panel_overlay_open() && !m.ai_panel().focused,
        "<Esc> leaves the panel open and un-entered, the state this toggle \
             has to tell apart from an entered one"
    );

    m.dirty = false;
    let effects = update(&mut m, toggle());

    assert!(
        m.ai_panel_overlay_open(),
        "a toggle against an un-entered panel re-enters it rather than \
             closing it: {:?}",
        m.overlays()
    );
    assert!(m.ai_panel().focused, "re-entering claims the keyboard back");
    // the kind, not merely "some native overlay": the panel is the only
    // thing on the stack here, so a bare `Focus::Native(_)` would pass on
    // an overlay the re-entry had raised instead of it
    let focus_names_the_panel = matches!(
        m.focused_overlay_mut().map(|overlay| &overlay.kind),
        Some(OverlayKind::Ai)
    );
    assert!(
        focus_names_the_panel,
        "the re-entered panel owns focus the way an opened one does: {:?}",
        m.overlays()
    );
    assert!(m.dirty, "taking focus back must trigger a repaint");
    assert!(
        effects.is_empty(),
        "re-entering issues no effect of its own: {effects:?}"
    );

    let effects = update(&mut m, toggle());

    assert!(
        m.overlays().is_empty(),
        "the next toggle, entered again, closes: {:?}",
        m.overlays()
    );
    assert!(
        effects.is_empty(),
        "closing issues no effect of its own: {effects:?}"
    );
}

#[test]
fn ai_panel_toggle_while_a_blocked_prompt_is_topmost_opens_beneath_it_without_stealing_focus() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "confirm".into(),
            content: vec![(0, "test".into())],
            replace_last: false,
        }]),
    );
    let prompt_id = match m.focus() {
        Focus::Native(id) => id,
        other => unreachable!("MsgShow must open a Prompt overlay: {other:?}"),
    };
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(OverlayKind::Prompt(_))
    ));

    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        effects.is_empty(),
        "opening beneath the prompt issues no effect of its own: {effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Native(prompt_id),
        "an agent panel opening while a blocked prompt is topmost must not \
             steal its focus"
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "the panel must open beneath the prompt, not replace it"
    );
    assert!(
        matches!(m.overlays()[0].kind, OverlayKind::Ai),
        "the panel must sit beneath the prompt on the stack: {:?}",
        m.overlays()
    );
    assert!(
        matches!(m.overlays()[1].kind, OverlayKind::Prompt(_)),
        "the prompt must remain topmost: {:?}",
        m.overlays()
    );
    assert!(
        m.ai_panel_overlay_open(),
        "the panel must still be reachable so a streamed transcript chunk \
             can reach it even while the prompt holds focus"
    );
    // The one state where the entered flag and effective focus disagree:
    // the invoke enters the panel, and the prompt above it outranks that
    // until it pops. Pinned because the toggle reads this flag to decide
    // close from re-enter, so what it holds here decides what a second
    // press does.
    assert!(
        m.ai_panel().focused,
        "the invoke enters the panel even while the prompt outranks it, so \
             the panel is the user's the moment that prompt pops"
    );
}

/// The other side of the flag the test above pins: a second press under the
/// same prompt closes, rather than re-entering a panel the user escaped
/// nothing to leave. Deriving the direction from effective focus instead
/// would make the panel uncloseable for as long as anything outranks it.
#[test]
fn a_second_ai_panel_toggle_under_the_same_blocked_prompt_closes_the_panel_it_entered() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "confirm".into(),
            content: vec![(0, "test".into())],
            replace_last: false,
        }]),
    );
    let prompt_id = match m.focus() {
        Focus::Native(id) => id,
        other => unreachable!("MsgShow must open a Prompt overlay: {other:?}"),
    };
    let toggle = || Msg::FeatureInvoke {
        generation: None,
        feature: "ai".to_string(),
        verb: "toggle".to_string(),
    };
    let _ = update(&mut m, toggle());
    assert!(m.ai_panel_overlay_open() && m.ai_panel().focused);

    let effects = update(&mut m, toggle());

    assert!(
        !m.ai_panel_overlay_open(),
        "the second press closes the panel the first one entered: {:?}",
        m.overlays()
    );
    assert!(
        effects.is_empty(),
        "closing beneath the prompt issues no effect of its own: {effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Native(prompt_id),
        "and the prompt still holds the keyboard it never gave up"
    );
}

#[test]
fn ai_panel_toggle_while_a_picker_is_topmost_goes_over_it_and_takes_the_keys() {
    let mut m = model();
    m.ai_trusted = true;
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    assert!(matches!(effects.as_slice(), [Effect::PickerQuery { .. }]));
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(OverlayKind::Picker(_))
    ));

    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        effects.is_empty(),
        "opening over the picker issues no effect of its own: {effects:?}"
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "the panel must open over the picker, not replace it"
    );
    assert!(
        matches!(m.overlays()[1].kind, OverlayKind::Ai),
        "the panel the person asked for goes on top: {:?}",
        m.overlays()
    );
    assert!(
        matches!(m.focused_overlay().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "the entered panel takes the keys the picker held: {:?}",
        m.overlays()
    );

    let closed = m.pop_focused_overlay();
    assert!(
        matches!(closed.map(|o| o.kind), Some(OverlayKind::Ai)),
        "closing the focused overlay closes the entered panel"
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::Picker(_))
        ),
        "the picker is still open beneath it: {:?}",
        m.overlays()
    );
}

#[test]
fn ai_panel_toggle_while_engine_busy_is_topmost_opens_beneath_it_without_occluding_the_warning() {
    let mut m = attended_model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(OverlayKind::EngineBusy(_))
    ));

    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(
        effects.is_empty(),
        "opening beneath the busy modal issues no effect of its own: {effects:?}"
    );
    assert_eq!(
        m.overlays().len(),
        2,
        "the panel must open beneath the busy modal, not replace it"
    );
    assert!(
        matches!(m.overlays()[0].kind, OverlayKind::Ai),
        "the panel must sit beneath the busy modal on the stack: {:?}",
        m.overlays()
    );
    assert!(
        matches!(m.overlays()[1].kind, OverlayKind::EngineBusy(_)),
        "the busy modal must remain topmost and visible, since it cannot \
             be reached any other way while the connection is down: {:?}",
        m.overlays()
    );
}

#[test]
fn ai_open_while_the_tree_sidebar_is_topmost_goes_over_it_and_takes_the_keys() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(OverlayKind::Tree(_))
    ));

    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    assert!(
        matches!(m.overlays().last().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "an explicit open goes on top of the tree, which stays open beneath it: {:?}",
        m.overlays()
    );
    assert!(
        matches!(m.focused_overlay().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "the entered panel takes the keys the tree held: {:?}",
        m.overlays()
    );
}

#[test]
fn ai_panel_overlay_opens_at_the_edge_its_own_surfaces_anchor_names() {
    let mut left = model();
    left.ai_trusted = true;
    left.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Overlay,
            crate::native::geometry::Anchor::Left,
            30,
        ),
    );
    let _ = update(
        &mut left,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut left,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let left_overlay = left.overlays().last().expect("panel opened");
    let left_rect = left.overlay_rect(left_overlay);

    let mut right = model();
    right.ai_trusted = true;
    right.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Overlay,
            crate::native::geometry::Anchor::Right,
            30,
        ),
    );
    let _ = update(
        &mut right,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut right,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let right_overlay = right.overlays().last().expect("panel opened");
    let right_rect = right.overlay_rect(right_overlay);

    assert!(
        left_rect.col < right_rect.col,
        "[ui.surfaces.agent] anchor must move the overlay's own column, \
             not just a windowed open's: left {left_rect:?}, right {right_rect:?}"
    );
}

#[test]
fn ai_panel_open_is_a_no_op_when_the_panel_is_already_open() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    assert_eq!(m.overlays().len(), 1);

    m.dirty = false;
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    assert!(effects.is_empty());
    assert!(
        !m.dirty,
        "opening an already-open panel must not trigger a spurious repaint"
    );
    assert_eq!(
        m.overlays().len(),
        1,
        "a second open must not push a duplicate panel: {:?}",
        m.overlays()
    );
}

#[test]
fn ai_panel_close_is_a_no_op_when_the_panel_is_already_closed() {
    let mut m = model();
    m.ai_trusted = true;
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "close".to_string(),
        },
    );
    assert!(effects.is_empty());
    assert!(
        !m.dirty,
        "closing an already-closed panel must not trigger a spurious repaint"
    );
    assert!(m.overlays().is_empty());
}

#[test]
fn ai_panel_close_pops_an_open_panel_and_marks_dirty() {
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert_eq!(m.overlays().len(), 1);

    m.dirty = false;
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "close".to_string(),
        },
    );
    assert!(effects.is_empty());
    assert!(m.dirty, "closing the panel must trigger a repaint");
    assert!(m.overlays().is_empty());
}

/// Untrusted model through to an open panel, threading the one real `verb`
/// the trust prompt carries end to end rather than three independent
/// placeholders: `toggle` names the interrupted invoke, survives into
/// `Effect::AiTrustSet`, and is what `Msg::AiTrustResolved` re-dispatches.
#[test]
fn an_untrusted_toggle_answered_with_y_opens_the_panel_via_the_same_verb_it_started_with() {
    let mut m = model();
    assert!(!m.ai_trusted);

    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "toggle".to_string(),
        },
    );
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(OverlayKind::Prompt(_))
    ));
    m.note_frame_painted();

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "y".to_string(),
        }),
    );
    let carried_verb = match effects.as_slice() {
        [Effect::AiTrustSet {
            trusted: true,
            verb,
            ..
        }] => verb.clone(),
        other => panic!("expected one AiTrustSet{{trusted: true}}, got {other:?}"),
    };
    assert_eq!(carried_verb, "toggle");

    let _ = update(
        &mut m,
        Msg::AiTrustResolved {
            trusted: true,
            verb: carried_verb,
        },
    );
    assert!(
        matches!(m.overlays().last().map(|o| &o.kind), Some(OverlayKind::Ai)),
        "the interrupted toggle must re-dispatch and land the panel open: {:?}",
        m.overlays()
    );
}

#[test]
fn close_tree_releases_its_own_mouse_capture_but_not_a_different_overlays() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let tree_id = match m.overlays().last() {
        Some(overlay) if matches!(overlay.kind, OverlayKind::Tree(_)) => overlay.id,
        other => unreachable!("toggle must have opened a Tree overlay: {other:?}"),
    };
    m.capture_mouse(MouseCapture::Overlay(tree_id));
    assert_eq!(m.mouse_capture(), Some(MouseCapture::Overlay(tree_id)));

    assert!(m.close_tree(), "the open tree must be found and closed");
    assert_eq!(
        m.mouse_capture(),
        None,
        "closing the tree that owns the in-flight gesture must release \
             it, or a drag whose target just disappeared would keep \
             routing to an overlay id nothing on the stack holds anymore"
    );

    // a capture belonging to some other, unrelated overlay id must
    // survive a tree close that never held it
    let unrelated_id = OverlayId(9999);
    m.capture_mouse(MouseCapture::Overlay(unrelated_id));
    assert!(
        !m.close_tree(),
        "no tree is open at this point, so this must report nothing \
             was found to close"
    );
    assert_eq!(
        m.mouse_capture(),
        Some(MouseCapture::Overlay(unrelated_id)),
        "close_tree must never release a capture it does not own"
    );
}

/// Opens a tree on a fresh `Model` and returns the generation
/// `TreeCreatePromptReply` must echo back to be honored -- the shared
/// setup every `tree_create_prompt_reply_*` test below starts from.
fn model_with_open_tree() -> (Model, u64) {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let generation = m
        .tree_mut()
        .expect("toggle must have opened the tree")
        .generation();
    (m, generation)
}

/// The path-traversal fix's positive case: an ordinary single-component
/// name must still reach `Effect::TreeCreateFile`, unaffected by the
/// new validation -- without this, the rejection tests below would
/// prove nothing (a validator that refuses everything would also pass
/// them).
#[test]
fn tree_create_prompt_reply_with_a_plain_name_creates_beside_the_root() {
    let (mut m, generation) = model_with_open_tree();
    let effects = update(
        &mut m,
        Msg::TreeCreatePromptReply {
            generation,
            name: Some("new_file.txt".to_string()),
        },
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::TreeCreateFile { path, .. }]
                if path.file_name().and_then(|n| n.to_str()) == Some("new_file.txt")
        ),
        "a plain leaf name must still produce exactly one TreeCreateFile: {effects:?}"
    );
}

/// An absolute answer must never reach `Effect::TreeCreateFile`:
/// `PathBuf::join` with an absolute argument discards the base
/// entirely, so an unvalidated `target_dir.join(name)` would write
/// wherever the typed text names, anywhere on the filesystem the
/// process can reach, not beside the tree's own root.
#[test]
fn tree_create_prompt_reply_rejects_an_absolute_path() {
    let (mut m, generation) = model_with_open_tree();
    let evil = if cfg!(windows) {
        "C:\\evil.txt"
    } else {
        "/evil.txt"
    };
    let effects = update(
        &mut m,
        Msg::TreeCreatePromptReply {
            generation,
            name: Some(evil.to_string()),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::TreeCreateFile { .. })),
        "an absolute path must never reach TreeCreateFile: {effects:?}"
    );
    let entry = m
        .engine
        .messages
        .entries
        .last()
        .expect("the refusal must surface a visible notice");
    assert!(
        entry.content().iter().any(|(_, t)| t.contains("invalid")),
        "expected an \"invalid file name\" notice, got {:?}",
        entry.content()
    );
}

/// A `..`-laden answer must never reach `Effect::TreeCreateFile`
/// either: joined onto `target_dir`, it climbs out of the tree root
/// the same way an absolute path replaces it outright.
#[test]
fn tree_create_prompt_reply_rejects_a_parent_traversal() {
    let (mut m, generation) = model_with_open_tree();
    let effects = update(
        &mut m,
        Msg::TreeCreatePromptReply {
            generation,
            name: Some("../../etc/cron.d/evil".to_string()),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::TreeCreateFile { .. })),
        "a `..`-laden path must never reach TreeCreateFile: {effects:?}"
    );
}

/// Nested creation (a name embedding its own directory separator) was
/// never a feature this prompt supports -- its contract is one leaf
/// name beside the selection -- so a relative-but-multi-component
/// answer is refused on the same terms as an absolute or `..`-laden
/// one, not silently accepted as a new subdirectory structure.
#[test]
fn tree_create_prompt_reply_rejects_a_nested_relative_path() {
    let (mut m, generation) = model_with_open_tree();
    let effects = update(
        &mut m,
        Msg::TreeCreatePromptReply {
            generation,
            name: Some("sub/dir/file.txt".to_string()),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::TreeCreateFile { .. })),
        "a multi-component relative path must never reach TreeCreateFile: {effects:?}"
    );
}

/// The rename fix's positive case, mirroring
/// `tree_create_prompt_reply_with_a_plain_name_creates_beside_the_root`:
/// an ordinary single-component answer must still reach
/// `Effect::Rpc(RpcCall::RenameFile)`, unaffected by the new
/// validation.
#[test]
fn tree_rename_prompt_reply_with_a_plain_name_renames_beside_the_original() {
    let (mut m, generation) = model_with_open_tree();
    let effects = update(
        &mut m,
        Msg::TreeRenamePromptReply {
            generation,
            old_path: "/tree/root/old.txt".to_string(),
            name: Some("new.txt".to_string()),
        },
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::RenameFile { old_path, new_path, .. })]
                if old_path == "/tree/root/old.txt" && new_path.ends_with("new.txt")
        ),
        "a plain leaf name must still produce exactly one RenameFile call: {effects:?}"
    );
}

/// An absolute answer must never reach `Effect::Rpc(RpcCall::RenameFile)`:
/// `PathBuf::join` with an absolute argument discards `parent` entirely,
/// so an unvalidated `parent.join(new_name)` would rename the file to
/// wherever the typed text names, anywhere on the filesystem the process
/// can reach, not beside the file's own original location.
#[test]
fn tree_rename_prompt_reply_rejects_an_absolute_path() {
    let (mut m, generation) = model_with_open_tree();
    let evil = if cfg!(windows) {
        "C:\\evil.txt"
    } else {
        "/evil.txt"
    };
    let effects = update(
        &mut m,
        Msg::TreeRenamePromptReply {
            generation,
            old_path: "/tree/root/old.txt".to_string(),
            name: Some(evil.to_string()),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::RenameFile { .. }))),
        "an absolute path must never reach RenameFile: {effects:?}"
    );
    let entry = m
        .engine
        .messages
        .entries
        .last()
        .expect("the refusal must surface a visible notice");
    assert!(
        entry.content().iter().any(|(_, t)| t.contains("invalid")),
        "expected an \"invalid file name\" notice, got {:?}",
        entry.content()
    );
}

/// A `..`-laden answer must never reach `Effect::Rpc(RpcCall::RenameFile)`
/// either: joined onto `parent`, it climbs out of the tree root the same
/// way an absolute path replaces it outright.
#[test]
fn tree_rename_prompt_reply_rejects_a_parent_traversal() {
    let (mut m, generation) = model_with_open_tree();
    let effects = update(
        &mut m,
        Msg::TreeRenamePromptReply {
            generation,
            old_path: "/tree/root/old.txt".to_string(),
            name: Some("../../etc/cron.d/evil".to_string()),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::RenameFile { .. }))),
        "a `..`-laden path must never reach RenameFile: {effects:?}"
    );
}

/// Nested rename (a name embedding its own directory separator) was
/// never a feature this prompt supports -- its contract is one leaf
/// name beside the original -- so a relative-but-multi-component
/// answer is refused on the same terms as an absolute or `..`-laden
/// one, not silently accepted as a move into a new subdirectory.
#[test]
fn tree_rename_prompt_reply_rejects_a_nested_relative_path() {
    let (mut m, generation) = model_with_open_tree();
    let effects = update(
        &mut m,
        Msg::TreeRenamePromptReply {
            generation,
            old_path: "/tree/root/old.txt".to_string(),
            name: Some("sub/dir/new.txt".to_string()),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::RenameFile { .. }))),
        "a multi-component relative path must never reach RenameFile: {effects:?}"
    );
}

/// The falsifiable check for the bridge write/focus wiring this
/// module's `tree_git_refresh_effect` exists to satisfy: with a tree
/// open, a `BufferChanged` (a write callback) must reissue
/// `Effect::TreeGitScan` against a fresh generation, not merely the
/// once-at-open refresh `toggle_tree_sidebar` already issues.
///
/// The open-time refresh is answered first: `TreeState` coalesces a
/// request that arrives while one is already in flight rather than
/// spawning a second concurrent scan (see
/// `a_write_callback_while_a_refresh_is_in_flight_coalesces_into_it`
/// for that case), so this test's reissue proof needs the in-flight
/// slot free before the write callback fires.
#[test]
fn a_buffer_write_callback_with_a_tree_open_reissues_the_git_scan() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let opened_at = m
        .tree_mut()
        .expect("tree must be open after toggling it")
        .git_generation();
    let _ = update(
        &mut m,
        Msg::TreeGitResult {
            generation: opened_at,
            status: Vec::new(),
            timed_out: false,
        },
    );

    let effects = update(
        &mut m,
        Msg::BufferChanged {
            name: "a.txt".to_string(),
            modified: false,
            filetype: String::new(),
        },
    );
    let generation = match effects.as_slice() {
        [Effect::TreeGitScan { generation, .. }] => *generation,
        other => panic!(
            "a buffer-write callback with a tree open must reissue exactly                  one TreeGitScan, got {other:?}"
        ),
    };
    assert_ne!(
        generation, opened_at,
        "the reissued refresh must carry a fresh generation, not the              one the tree opened with"
    );
    assert_eq!(
        m.tree_mut().expect("tree still open").git_generation(),
        generation,
        "TreeState's own git_generation must track the effect it just issued"
    );
}

/// Same proof as the write-callback test above, for the focus-side
/// trigger (`GitBranchChanged`, fired on `BufEnter`/`DirChanged`/
/// `FocusGained`), with the same open-time refresh answered first for
/// the same reason.
#[test]
fn a_focus_callback_with_a_tree_open_reissues_the_git_scan() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let opened_at = m
        .tree_mut()
        .expect("tree must be open after toggling it")
        .git_generation();
    let _ = update(
        &mut m,
        Msg::TreeGitResult {
            generation: opened_at,
            status: Vec::new(),
            timed_out: false,
        },
    );

    let effects = update(
        &mut m,
        Msg::GitBranchChanged {
            branch: "main".to_string(),
        },
    );
    assert!(
        matches!(effects.as_slice(), [Effect::TreeGitScan { .. }]),
        "a focus callback with a tree open must reissue exactly one              TreeGitScan: {effects:?}"
    );
}

/// The coalescing falsification test: a write callback that
/// arrives while the open-time refresh is still in flight must issue no
/// second `Effect::TreeGitScan` -- coalescing it instead of spawning a
/// concurrent `git status` process for a reply the tree could only ever
/// act on once anyway. Its reply then re-arms exactly one more scan,
/// under a fresh generation, proving the coalesced request was
/// deduplicated rather than dropped.
#[test]
fn a_write_callback_while_a_refresh_is_in_flight_coalesces_into_it() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let in_flight = m
        .tree_mut()
        .expect("tree must be open after toggling it")
        .git_generation();

    let coalesced = update(
        &mut m,
        Msg::BufferChanged {
            name: "a.txt".to_string(),
            modified: false,
            filetype: String::new(),
        },
    );
    assert!(
        coalesced.is_empty(),
        "a write callback while a git refresh is already in flight must \
             coalesce into it, not issue a second concurrent scan: {coalesced:?}"
    );
    assert_eq!(
        m.tree_mut().expect("tree still open").git_generation(),
        in_flight,
        "coalescing must not allocate a new generation until the \
             in-flight one answers"
    );

    let reissued = update(
        &mut m,
        Msg::TreeGitResult {
            generation: in_flight,
            status: Vec::new(),
            timed_out: false,
        },
    );
    let reissued_generation = match reissued.as_slice() {
        [Effect::TreeGitScan { generation, .. }] => *generation,
        other => panic!(
            "the in-flight refresh's reply must re-arm the coalesced \
                 request as exactly one fresh TreeGitScan, got {other:?}"
        ),
    };
    assert_ne!(
        reissued_generation, in_flight,
        "the re-armed scan must carry a generation later than the one \
             it coalesced into"
    );
}

/// The falsifiable check for the IMPORTANT liveness fix: a `git status`
/// that hits its own bound and reports `timed_out: true` must not
/// permanently wedge `git_refresh_in_flight`. `apply_git` clears the
/// flag on every reply regardless of `timed_out`, so a later write
/// callback must still be able to issue a fresh `Effect::TreeGitScan` --
/// proving the pre-fix failure mode (one hung `git status` freezing the
/// sidebar's decorations for the rest of the session) cannot recur. The
/// timed-out reply itself must also surface a notice, so the user learns
/// the decorations they see may be stale instead of silently seeing
/// nothing update.
#[test]
fn a_timed_out_git_reply_does_not_permanently_suppress_future_refreshes() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let opened_at = m
        .tree_mut()
        .expect("tree must be open after toggling it")
        .git_generation();
    let notices_before = m.engine.messages.entries.len();

    let effects = update(
        &mut m,
        Msg::TreeGitResult {
            generation: opened_at,
            status: Vec::new(),
            timed_out: true,
        },
    );
    assert!(
        m.engine.messages.entries.len() > notices_before,
        "a timed-out git status must surface a notice, not silently \
             drop the failure"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ScheduleToastExpiry { .. })),
        "the notice must actually be recorded as a message, not merely \
             counted: {effects:?}"
    );

    // The real proof the in-flight flag was cleared: `apply_git` (which
    // the handler above called unconditionally) is the only place that
    // clears it, and `request_git_refresh` returns `None` -- coalescing
    // rather than issuing a scan -- for as long as it stays set. A write
    // callback that still gets a fresh `TreeGitScan` here is only
    // possible if the timed-out reply left the flag clear, exactly like
    // an ordinary one would have.
    let reissue = update(
        &mut m,
        Msg::BufferChanged {
            name: "a.txt".to_string(),
            modified: false,
            filetype: String::new(),
        },
    );
    assert!(
        matches!(reissue.as_slice(), [Effect::TreeGitScan { .. }]),
        "a write callback after a timed-out git reply must still be \
             able to issue a fresh TreeGitScan, proving the hang did not \
             permanently suppress future refreshes: {reissue:?}"
    );
}

/// The other half of the falsifiable check: with no tree open at all,
/// the same callbacks that must trigger a refresh while one is open
/// must issue no tree effect whatsoever -- every buffer write and
/// focus change in an ordinary editing session hits these arms, so a
/// no-tree no-op is the common case, not a corner one.
#[test]
fn bridge_callbacks_with_no_tree_open_issue_no_tree_effect() {
    let mut m = model();
    let write_effects = update(
        &mut m,
        Msg::BufferChanged {
            name: "a.txt".to_string(),
            modified: true,
            filetype: String::new(),
        },
    );
    assert!(
        !write_effects
            .iter()
            .any(|e| matches!(e, Effect::TreeGitScan { .. })),
        "no tree is open, so a write callback must issue no tree              effect: {write_effects:?}"
    );
    let focus_effects = update(
        &mut m,
        Msg::GitBranchChanged {
            branch: "main".to_string(),
        },
    );
    assert!(
        !focus_effects
            .iter()
            .any(|e| matches!(e, Effect::TreeGitScan { .. })),
        "no tree is open, so a focus callback must issue no tree              effect: {focus_effects:?}"
    );
}

#[test]
fn notifications_history_invoke_opens_a_message_history_overlay_and_marks_dirty() {
    let mut m = model();
    m.dirty = false;
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "notifications".to_string(),
            verb: "history".to_string(),
        },
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::MessageHistory(_))
        ),
        "invoking notifications/history must open a MessageHistory overlay: {:?}",
        m.overlays()
    );
    assert!(
        m.dirty,
        "opening the message history must mark the model dirty for a repaint"
    );
}

/// The generic `Focus::Native` `<Esc>` fallback pops whatever overlay is
/// on top without a per-kind arm of its own -- MessageHistory is the
/// first real inhabitant of that path. A pop that does not mark
/// `dirty` leaves the paint loop's `if model.dirty` gate (see
/// `view`'s runtime loop) never repainting the frame the overlay just
/// vacated, so the stale frame stays on screen until some unrelated
/// event happens to set `dirty` again.
#[test]
fn esc_through_the_generic_native_fallback_closes_message_history_and_marks_dirty() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "notifications".to_string(),
            verb: "history".to_string(),
        },
    );
    assert!(matches!(
        m.overlays().last().map(|o| &o.kind),
        Some(OverlayKind::MessageHistory(_))
    ));
    m.dirty = false;

    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".into(),
        }),
    );
    assert!(
        m.overlays().is_empty(),
        "<Esc> through the generic fallback must close the MessageHistory overlay: {:?}",
        m.overlays()
    );
    assert!(
        m.dirty,
        "closing the overlay must mark the model dirty for a repaint"
    );
}

/// A started 80x24 session holding `texts` in its message history, with
/// the history overlay open over the snapshot of them.
fn model_with_history(texts: &[&str]) -> Model {
    let mut m = Model::with_term_size(80, 24);
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    for text in texts {
        let _ =
            m.engine
                .record_message("echomsg".to_string(), vec![(0, (*text).to_string())], false);
    }
    open_history(&mut m);
    m
}

fn open_history(model: &mut Model) {
    let _ = update(
        model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "notifications".to_string(),
            verb: "history".to_string(),
        },
    );
}

/// The open history overlay's own rendered view.
fn history_view(model: &Model) -> crate::native::views::PaletteView {
    match model.overlays().last().map(|o| &o.kind) {
        Some(OverlayKind::MessageHistory(state)) => state.view(model.utc_offset_secs()),
        other => panic!("the history overlay must be open: {other:?}"),
    }
}

/// The open history overlay's selection, or `None` once a key closed it.
fn history_selected(model: &Model) -> Option<usize> {
    match model.overlays().last().map(|o| &o.kind) {
        Some(OverlayKind::MessageHistory(state)) => state.view(model.utc_offset_secs()).selected,
        _ => None,
    }
}

/// The item rows the open overlay's frame can actually show, by the same
/// arithmetic `view_surface::overlay` paints it with.
fn history_item_rows(model: &Model) -> usize {
    let overlay = model.overlays().last().expect("an open overlay");
    usize::from(model.overlay_rect(overlay).height.saturating_sub(4))
}

/// The overlay draws under the toast stack, so a notice raised while the
/// history is open reaches the user through the list or not at all.
#[test]
fn a_notice_raised_while_the_history_is_open_joins_the_open_list() {
    let mut m = model_with_history(&["first", "second"]);
    let before = history_view(&m).rows.len();
    let _ = press(&mut m, "j");
    assert_eq!(history_view(&m).selected, Some(1));
    m.dirty = false;

    let _ = update(
        &mut m,
        Msg::ColorSchemeMissing {
            name: "nonesuch".to_string(),
        },
    );

    let view = history_view(&m);
    assert_eq!(
        view.rows.len(),
        before + 1,
        "the notice raised over the open history must join its list: {:?}",
        view.rows
    );
    assert!(
        view.rows
            .first()
            .is_some_and(|row| row.label.contains("nonesuch")),
        "the ring reads newest-first, so the new line is the top row: {:?}",
        view.rows
    );
    assert_eq!(
        view.selected,
        Some(2),
        "the selection stays on the entry it was on when a row lands above it"
    );
    assert!(
        m.dirty,
        "a list that grew under an open overlay has to be repainted"
    );
}

/// `j`/`k`/`<C-d>`/`<C-u>`/`gg`/`G` over a snapshot taller than the box
/// drawn for it: the point of the whole gesture is reaching an entry the
/// first frame never showed, so the selection has to leave the visible
/// window rather than stop at its edge (`overlay::lay_out` scrolls the
/// window to follow it).
#[test]
fn the_history_overlay_scrolls_past_its_visible_rows() {
    let texts: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let mut m = model_with_history(&refs);
    let rows = history_item_rows(&m);
    assert!(
        rows > 0 && rows < 40,
        "the fixture must be taller than the frame for this to prove anything: {rows} rows"
    );
    assert_eq!(history_view(&m).selected, Some(0));

    let _ = press(&mut m, "j");
    assert_eq!(history_view(&m).selected, Some(1));
    let _ = press(&mut m, "k");
    assert_eq!(history_view(&m).selected, Some(0));
    let _ = press(&mut m, "k");
    assert_eq!(
        history_view(&m).selected,
        Some(0),
        "`k` saturates at the top"
    );

    let _ = press(&mut m, "<C-d>");
    let after_page = history_view(&m).selected.expect("a selection");
    assert_eq!(
        after_page,
        rows.div_ceil(2),
        "`<C-d>` moves half of what the frame shows"
    );
    let _ = press(&mut m, "<C-u>");
    assert_eq!(history_view(&m).selected, Some(0));

    let _ = press(&mut m, "G");
    assert_eq!(history_view(&m).selected, Some(39));
    assert!(
        39 >= rows,
        "`G` must reach an entry outside the {rows} rows the frame first drew"
    );
    // two separate `g` events, which is all `encode_key` can hand the
    // router: a single "gg" notation is not in its range
    let _ = press(&mut m, "g");
    assert_eq!(
        history_view(&m).selected,
        Some(39),
        "one `g` is a prefix, not a motion"
    );
    let _ = press(&mut m, "g");
    assert_eq!(history_view(&m).selected, Some(0));

    let _ = press(&mut m, "G");
    let _ = press(&mut m, "g");
    let _ = press(&mut m, "j");
    assert_eq!(
        history_view(&m).selected,
        Some(39),
        "a `j` after a `g` saturates at the bottom -- and spends the prefix"
    );
    let _ = press(&mut m, "g");
    assert_eq!(
        history_view(&m).selected,
        Some(39),
        "the spent prefix must not make this lone `g` a `gg`"
    );
}

/// The population walk behind `gg`: every key `HISTORY_KEYS` documents is
/// pressed the way the input layer actually delivers it -- one notation per
/// `KeyEvent`, a multi-character entry split into its presses -- and has to
/// change something. A key answered only by a notation `encode_key` cannot
/// build is a dead gesture with a green test, which is exactly how `gg`
/// shipped.
#[test]
fn every_documented_history_key_answers_a_real_keystroke() {
    for (key, what) in crate::update::surfaces::HISTORY_KEYS {
        // every entry carries a family of its own, so `d` has a notice to
        // retract wherever the selection lands
        let mut m = Model::with_term_size(80, 24);
        let _ = m
            .engine
            .messages
            .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
        for i in 0..40 {
            let family = format!("view: line {i} ");
            let _ = m
                .engine
                .record_native_notice_once(&family, format!("{family}is standing."));
        }
        open_history(&mut m);
        // from the middle, so a key moving either way has somewhere to go
        let _ = press(&mut m, "<C-d>");
        let before = history_view(&m).selected;
        m.dirty = false;

        let mut effects = Vec::new();
        for notation in real_key_events(key) {
            effects = press(&mut m, notation);
        }

        let after = history_selected(&m);
        assert!(
            before != after || !effects.is_empty() || m.dirty,
            "`{key}` ({what}) is documented but does nothing when pressed as the \
             key event(s) the input layer can actually build"
        );
    }
}

/// The notations `view_tui::keys::encode_key` would emit for a documented
/// key: a bracketed name is one event, anything else is one event per
/// character.
fn real_key_events(key: &str) -> Vec<&str> {
    if key.starts_with('<') {
        return vec![key];
    }
    key.char_indices()
        .map(|(at, ch)| &key[at..at + ch.len_utf8()])
        .collect()
}

/// Both effects, from the one arm, exactly as the engine-initiated
/// `EngineRequest::ClipboardSet` arm emits them: the local system-clipboard
/// write for a session with a display, and the OSC 52 escape for the
/// terminal a remote session is actually being read on. Emitting only the
/// escape would leave a local session copying nothing, and only the write
/// would leave every SSH session copying nothing.
#[test]
fn the_copy_key_emits_both_the_local_write_and_the_osc52_escape() {
    // newest-first, as `ToastHistory::entries` hands them over, so row 1 is
    // the older of the two
    let mut m = model_with_history(&["older", "newer"]);
    let _ = press(&mut m, "j");
    let effects = press(&mut m, "y");
    assert!(
        matches!(
            &effects[..],
            [
                Effect::ClipboardWrite {
                    token: None,
                    register: '+',
                    lines: ref written,
                    regtype: RegisterType::Charwise,
                },
                Effect::Osc52Copy {
                    register: '+',
                    lines: ref escaped,
                    regtype: RegisterType::Charwise,
                }
            ] if written == &vec!["older".to_string()] && escaped == written
        ),
        "the copy key must emit the local write and the escape, both carrying \
         the selected line: {effects:?}"
    );
}

/// Paths are what this key exists for, and a path is not a token: no trim,
/// no quote, no "copied 1 line" rewrite. The fixture is the shape that
/// breaks every one of those -- a path with spaces in it, inside a notice
/// with its own leading and trailing padding.
#[test]
fn the_copied_text_is_the_entry_verbatim() {
    let entry = "  view: file /home/tj/my notes/plan v2.md is no longer readable  ";
    let mut m = model_with_history(&[entry]);
    let effects = press(&mut m, "y");
    let Some(Effect::ClipboardWrite { lines, .. }) = effects.first() else {
        panic!("the copy key must emit a local write first: {effects:?}");
    };
    assert_eq!(
        lines,
        &vec![entry.to_string()],
        "the copy must be the entry's own text, byte for byte"
    );

    // nvim's own docs say a message can contain line breaks, which is why
    // `MessageEntry::lines` exists; the copy carries the break rather than
    // flattening the row it was drawn as
    let wrapped = "E5108: Error executing lua\n\tstack traceback:\n\t\t[C]: in function 'error'";
    let mut m = model_with_history(&[wrapped]);
    let effects = press(&mut m, "y");
    let Some(Effect::ClipboardWrite { lines, .. }) = effects.first() else {
        panic!("the copy key must emit a local write first: {effects:?}");
    };
    assert_eq!(
        lines,
        &vec![wrapped.to_string()],
        "an entry's embedded newlines are part of it"
    );
}

/// The worker sends one `Msg::ClipboardUnavailable` per unreachable copy;
/// the family dedupe is what turns a session's worth of them into one line
/// the user reads once.
#[test]
fn an_unreachable_system_clipboard_notices_once() {
    let mut m = started_model();
    let first = update(&mut m, Msg::ClipboardUnavailable);
    assert!(
        !first.is_empty(),
        "the first unreachable copy must raise the notice"
    );
    assert!(m.dirty, "raising a notice must ask for a repaint");

    m.dirty = false;
    let second = update(&mut m, Msg::ClipboardUnavailable);
    assert!(
        second.is_empty(),
        "a second unreachable copy must not re-record the standing line: {second:?}"
    );
    assert!(
        !m.dirty,
        "and must not spend a repaint on a screen nothing changed on"
    );

    let standing: Vec<String> = visible_texts(&m)
        .into_iter()
        .filter(|line| line.starts_with("view: no system clipboard "))
        .collect();
    assert_eq!(
        standing.len(),
        1,
        "exactly one clipboard notice may stand: {:?}",
        visible_texts(&m)
    );
    assert_eq!(
        standing[0],
        "view: no system clipboard is reachable; copies went to view's own \
         registers and to OSC 52."
    );
}

/// The text of every row the open history overlay shows, timestamps cut.
fn history_texts(m: &Model) -> Vec<String> {
    history_view(m)
        .rows
        .iter()
        .map(|row| {
            row.label
                .splitn(3, ' ')
                .nth(2)
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

/// A notice that re-words itself while it stands keeps one history entry,
/// carrying its last wording at the position its first wording took, and
/// `d` on that entry takes the notice down and leaves the entry.
#[test]
fn a_notice_reworded_three_times_keeps_one_history_entry() {
    let family = "view: noice.nvim is using ";
    let mut m = Model::with_term_size(80, 24);
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    let _ = m.engine.record_message(
        "echomsg".to_string(),
        vec![(0, "before".to_string())],
        false,
    );
    let wordings = [
        format!("{family}the cmdline, which view owns."),
        format!("{family}the cmdline and messages, which view owns."),
        format!("{family}the cmdline, messages and popupmenu, which view owns."),
    ];
    for (at, wording) in wordings.iter().enumerate() {
        let _ = m
            .engine
            .record_native_notice_sticky_once(family, wording.clone());
        if at == 0 {
            let _ = m.engine.record_message(
                "echomsg".to_string(),
                vec![(0, "after".to_string())],
                false,
            );
        }
    }
    assert!(m.engine.has_native_notice(family));
    open_history(&mut m);
    assert_eq!(
        history_texts(&m),
        ["after", wordings[2].as_str(), "before"],
        "one entry, the last wording, where the first one stood"
    );

    let _ = press(&mut m, "j");
    m.dirty = false;
    let effects = press(&mut m, "d");
    assert!(
        effects.is_empty(),
        "a dismissal issues nothing: {effects:?}"
    );
    assert!(!m.engine.has_native_notice(family));
    assert!(
        m.dirty,
        "taking a line off the screen must ask for a repaint"
    );
    assert_eq!(
        history_texts(&m),
        ["after", wordings[2].as_str(), "before"],
        "the entry stays after the notice is gone"
    );
}

/// A re-wording that arrives while the history is open replaces the row
/// in front of the user, and the selection stays on the entry it was on.
#[test]
fn a_rewording_reaches_the_open_history_in_place() {
    let family = "view: noice.nvim is using ";
    let mut m = model_with_history(&["first"]);
    let _ = m
        .engine
        .record_native_notice_sticky_once(family, format!("{family}the cmdline."));
    let _ = m.engine.record_message(
        "echomsg".to_string(),
        vec![(0, "second".to_string())],
        false,
    );
    let _ = m.refresh_message_history();
    // the selection followed "first" down to the bottom row
    let _ = press(&mut m, "k");
    assert_eq!(history_view(&m).selected, Some(1));
    let _ = m
        .engine
        .record_native_notice_sticky_once(family, format!("{family}the cmdline and messages."));
    let _ = m.refresh_message_history();
    assert_eq!(
        history_texts(&m),
        [
            "second",
            format!("{family}the cmdline and messages.").as_str(),
            "first"
        ]
    );
    assert_eq!(history_view(&m).selected, Some(1));
}

/// Two notices of two families keep two entries, and a notice raised again
/// after it was taken down is a new entry.
#[test]
fn two_notices_keep_two_history_entries() {
    let one = "view: noice.nvim is using ";
    let two = "view: a plugin is drawing over ";
    let mut m = Model::with_term_size(80, 24);
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    let _ = m
        .engine
        .record_native_notice_sticky_once(one, format!("{one}the cmdline."));
    let _ = m
        .engine
        .record_native_notice_sticky_once(two, format!("{two}the cmdline."));
    let _ = m.engine.withdraw_native_notice(one);
    let _ = m
        .engine
        .record_native_notice_sticky_once(one, format!("{one}the messages."));
    open_history(&mut m);
    assert_eq!(
        history_texts(&m),
        [
            format!("{one}the messages."),
            format!("{two}the cmdline."),
            format!("{one}the cmdline."),
        ]
    );
}

/// Dismissal retracts a standing notice; it is not a delete key. An
/// ordinary message carries no family, so there is nothing for `d` to name
/// -- and in particular it must not take down whatever notice happens to be
/// standing beside it.
#[test]
fn the_dismiss_key_on_an_ordinary_history_entry_takes_down_nothing() {
    let family = "view: noice.nvim is using ";
    let mut m = Model::with_term_size(80, 24);
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    let _ = m
        .engine
        .record_native_notice_sticky_once(family, format!("{family}the cmdline, which view owns."));
    // recorded last so the newest-first history puts it under the cursor
    let _ = m.engine.record_message(
        "echomsg".to_string(),
        vec![(0, "an ordinary message".to_string())],
        false,
    );
    open_history(&mut m);
    assert_eq!(
        history_view(&m).rows.first().map(|r| r.label.as_str()),
        Some("1970-01-01 00:00:00 an ordinary message"),
        "the selected row must be the one with no family of its own"
    );
    assert_eq!(history_view(&m).selected, Some(0));

    m.dirty = false;
    let effects = press(&mut m, "d");
    assert!(effects.is_empty(), "{effects:?}");
    assert!(
        m.engine.has_native_notice(family),
        "`d` on an entry with no family of its own must retract nothing"
    );
    assert!(!m.dirty, "and must not spend a repaint");
    assert_eq!(history_view(&m).rows.len(), 2, "history is unedited");
}

/// The escalation ladder for a wedge that may still resolve itself: the
/// sticky banner on the observation that first sees it, the modal only
/// once the wedge has outlasted `ENGINE_BUSY_MODAL_THRESHOLD`.
#[test]
fn a_wedge_raises_the_banner_first_and_the_modal_only_past_the_threshold() {
    let mut m = model();

    let effects = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: Duration::ZERO,
        },
    );
    assert!(effects.is_empty());
    assert_eq!(
        visible_texts(&m),
        banner(WedgeKind::ReadSide, Duration::ZERO),
        "the banner must raise on the observation that first saw the wedge"
    );
    assert!(
        m.overlays().is_empty(),
        "no modal may open before the escalation threshold: {:?}",
        m.overlays()
    );

    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD - Duration::from_millis(1),
        },
    );
    assert!(
        m.overlays().is_empty(),
        "a wedge one millisecond short of the threshold opened the modal"
    );

    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::EngineBusy(_))
        ),
        "the wedge outlasted the threshold and no modal opened: {:?}",
        m.overlays()
    );
    assert_eq!(
        visible_texts(&m),
        banner(WedgeKind::ReadSide, ENGINE_BUSY_MODAL_THRESHOLD),
        "the banner stays up underneath the modal"
    );
}

/// A model whose user turned automatic recovery off, so a dead connection
/// is surfaced and waited on rather than answered with a respawn -- the
/// only shape in which the dead-engine modal is ever seen.
fn attended_model() -> Model {
    let mut m = model();
    m.supervision.auto_restart = false;
    m
}

/// A closed connection spends no patience: the whole reason the
/// threshold exists is to let a possibly self-resolving condition
/// resolve, and this one never will.
#[test]
fn a_dead_connection_raises_banner_and_modal_on_the_same_observation() {
    let mut m = attended_model();

    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );

    assert_eq!(
        visible_texts(&m),
        banner(WedgeKind::Dead, Duration::ZERO),
        "a dead connection must raise the banner at once"
    );
    let Some(OverlayKind::EngineBusy(state)) = m.overlays().last().map(|o| &o.kind) else {
        panic!(
            "a dead connection must escalate with no grace period: {:?}",
            m.overlays()
        );
    };
    assert!(
        !state.offers(SupervisionChoice::Interrupt),
        "no input path survives a closed connection, so Interrupt must not be offered"
    );
    assert_eq!(
        state.choices(),
        vec![SupervisionChoice::Restart, SupervisionChoice::Quit]
    );
}

/// The switch a user sets, doing the thing it names: a connection observed
/// dead is replaced without asking, and the modal that would have asked is
/// never raised.
#[test]
fn a_dead_connection_is_recovered_without_asking_unless_the_user_said_otherwise() {
    let mut unattended = model();
    let effects = update(
        &mut unattended,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );
    assert!(
        matches!(&effects[..], [Effect::RestartEngine]),
        "automatic recovery must respawn on the reading that saw the death: {effects:?}"
    );
    assert!(
        unattended.overlays().is_empty(),
        "nothing is being asked, so nothing may be on screen asking it: {:?}",
        unattended.overlays()
    );

    let mut attended = attended_model();
    let effects = update(
        &mut attended,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );
    assert!(
        effects.is_empty(),
        "a user who turned automatic recovery off must be asked first: {effects:?}"
    );
    assert!(attended.engine_busy().is_some(), "and asked on screen");
}

/// A reconnect the runtime already has scheduled owns the banner while it
/// runs: the reading that keeps arriving every couple of seconds must not
/// ask for a second replacement on top of the one already waiting out its
/// backoff, or one outage would spend the session's whole unattended budget
/// at the cadence the readout repaints on.
#[test]
fn a_scheduled_reconnect_counts_on_the_banner_and_asks_for_no_second_attempt() {
    let mut m = model();
    for attempt in 1..=5 {
        assert!(m
            .supervision
            .note_reconnect(Some(ReconnectProgress::new(attempt, 5))));
        let effects = update(
            &mut m,
            Msg::EngineLiveness {
                wedge: Some(WedgeKind::Dead),
                observed_for: Duration::ZERO,
            },
        );
        assert!(
            effects.is_empty(),
            "attempt {attempt} is already owed, so the fold must ask for no other: {effects:?}"
        );
        assert_eq!(
            visible_texts(&m),
            vec![
                format!("connection lost, reconnecting ({attempt}/5)"),
                "<F5> restart   <C-q> quit".to_string(),
            ],
            "the banner must name the attempt the reconnect is on"
        );
        assert!(
            m.overlays().is_empty(),
            "a recovery that is still running is not a question: {:?}",
            m.overlays()
        );
    }
}

/// And once the attempts run out, the failure goes back to the user through
/// supervision's own dead-engine annunciator -- the same banner and the same
/// modal an unrecoverable engine has always raised, with no state of the
/// reconnect's own left on screen.
#[test]
fn a_spent_reconnect_lands_on_the_dead_engine_banner_and_modal() {
    let mut m = model();
    assert!(m
        .supervision
        .note_reconnect(Some(ReconnectProgress::new(6, 5))));

    let effects = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );

    assert!(
        effects.is_empty(),
        "a sequence with evidence its recovery is not working must not start another: {effects:?}"
    );
    assert_eq!(
        visible_texts(&m),
        banner(WedgeKind::Dead, Duration::ZERO),
        "the banner must stop counting attempts nobody is going to make"
    );
    let busy = m
        .engine_busy()
        .expect("a spent reconnect must ask the user");
    assert_eq!(busy.kind, WedgeKind::Dead);
    assert_eq!(
        busy.choices(),
        vec![SupervisionChoice::Restart, SupervisionChoice::Quit]
    );
}

/// The restart a user asks for is a question they are owed an answer to. An
/// attempt that fails leaves the connection exactly as closed as it was, no
/// keystroke reaches anything, and the modal is the only path to `Quit` --
/// so a modal that went away with the restart it asked for has to come back
/// when that restart did not bring an engine.
///
/// Driven with automatic recovery switched off, which is the configuration
/// that reaches this on the very first give-up: the modal is offered before
/// the sequence is ever armed, so the offer is already spent by the time the
/// attempts run out.
#[test]
fn a_restart_that_did_not_bring_an_engine_back_is_asked_again() {
    let mut m = attended_model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );
    assert!(m.engine_busy().is_some(), "the modal opens the episode");

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: RESTART_NOTATION.to_string(),
        }),
    );
    assert!(
        effects.iter().any(|e| matches!(e, Effect::RestartEngine)),
        "the modal's Restart must ask for a replacement: {effects:?}"
    );
    assert!(m.engine_busy().is_none(), "and take its modal down with it");

    // the sequence that answered it, spent: five attempts made, none of them
    // reaching an engine
    assert!(m
        .supervision
        .note_reconnect(Some(ReconnectProgress::new(6, 5))));
    let effects = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );

    assert!(
        effects.is_empty(),
        "a spent sequence must not start another by itself: {effects:?}"
    );
    let busy = m.engine_busy().expect(
        "a user whose restart did not work is left with a dead engine, and must be asked again",
    );
    assert_eq!(busy.kind, WedgeKind::Dead);
    assert_eq!(
        busy.choices(),
        vec![SupervisionChoice::Restart, SupervisionChoice::Quit],
        "and asked with both ways out, since Quit is reachable nowhere else"
    );
}

/// The same rule does not reopen a wedge the user put away: a dismissal is
/// an answer, and re-raising over it would make the annunciator unusable for
/// the conditions that resolve on their own.
#[test]
fn a_dismissed_wedge_stays_dismissed_while_its_condition_runs() {
    let mut m = model();
    let elapsed = ENGINE_BUSY_MODAL_THRESHOLD;
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: elapsed,
        },
    );
    assert!(m.engine_busy().is_some(), "the modal opens past the bound");
    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".to_string(),
        }),
    );
    assert!(m.engine_busy().is_none(), "and the dismissal closes it");

    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: elapsed + Duration::from_secs(30),
        },
    );
    assert!(
        m.engine_busy().is_none(),
        "a wedge the user dismissed must stay dismissed: {:?}",
        m.overlays()
    );
}

/// A session whose engine dies every time it starts is not one automatic
/// recovery can answer, so the automatic half stops and the modal takes
/// over.
#[test]
fn unattended_recovery_gives_up_after_the_bound_and_asks_instead() {
    let mut m = model();
    for attempt in 1..=AUTOMATIC_RECOVERY_ATTEMPTS {
        let effects = update(
            &mut m,
            Msg::EngineLiveness {
                wedge: Some(WedgeKind::Dead),
                observed_for: Duration::ZERO,
            },
        );
        assert!(
            matches!(&effects[..], [Effect::RestartEngine]),
            "recovery {attempt} was refused: {effects:?}"
        );
        // the fresh engine answers, which is what ends the episode
        let _ = update(
            &mut m,
            Msg::EngineLiveness {
                wedge: None,
                observed_for: Duration::ZERO,
            },
        );
    }

    let effects = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );
    assert!(
        effects.is_empty(),
        "a session that has spent its silent recoveries must stop taking \
         them: {effects:?}"
    );
    assert!(
        m.engine_busy().is_some(),
        "and must ask instead of failing quietly"
    );
}

/// The one way out of a dead engine that is not a restart. Nothing reaches
/// nvim any more, including the keys that would quit it, so this is view's
/// own exit and it carries nvim's own status.
#[test]
fn quitting_a_dead_engine_leaves_with_the_status_nvim_reported() {
    let mut m = attended_model();
    let _ = m.supervision.note_engine_stop(
        ExitInfo {
            code: Some(137),
            by_signal: true,
        },
        false,
    );
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: QUIT_NOTATION.to_string(),
        }),
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Quit { exit_code: 137 })),
        "quitting a dead engine must carry its own exit status: {effects:?}"
    );
    assert!(!m.running, "the session must be marked over");
}

#[test]
fn a_healthy_reading_retracts_the_banner_and_closes_the_modal() {
    let mut m = attended_model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );
    assert!(!m.overlays().is_empty());

    m.dirty = false;
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: None,
            observed_for: Duration::ZERO,
        },
    );
    assert!(
        visible_texts(&m).is_empty(),
        "the banner outlived its condition"
    );
    assert!(m.overlays().is_empty(), "the modal outlived its condition");
    assert!(m.dirty, "retracting both must mark the frame for repaint");
}

/// Re-asserting an unchanged reading must be free: this message arrives
/// on every loop pass for as long as the wedge lasts, and a repaint per
/// pass is exactly what the banner's own idempotence exists to prevent.
#[test]
fn an_unchanged_wedge_reading_marks_nothing_dirty() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: Duration::from_secs(3),
        },
    );
    m.dirty = false;
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: Duration::from_millis(3_400),
        },
    );
    assert!(
        !m.dirty,
        "a reading that renders identically repainted the frame"
    );
}

#[test]
fn the_modals_readout_follows_the_wedge_it_is_showing() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    m.dirty = false;
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD + Duration::from_secs(5),
        },
    );
    let readout = m.engine_busy().map(|s| s.since.readout());
    assert_eq!(
        readout,
        Some(ENGINE_BUSY_MODAL_THRESHOLD.as_secs() + 5),
        "the modal must show the wedge's current age, not its age at open time"
    );
    assert!(m.dirty, "a changed readout must repaint");
}

/// A wedge that turns into a closed connection is a different failure
/// with a different recovery, so the modal it is offered through is
/// rebuilt rather than left showing the old choices.
#[test]
fn a_wedge_that_becomes_dead_replaces_the_modal_it_had_opened() {
    let mut m = attended_model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );
    assert_eq!(m.overlays().len(), 1, "{:?}", m.overlays());
    assert_eq!(m.engine_busy().map(|s| s.kind), Some(WedgeKind::Dead));
    assert_eq!(visible_texts(&m), banner(WedgeKind::Dead, Duration::ZERO));
}

#[test]
fn interrupt_sends_the_live_verified_notation_and_leaves_the_modal_open() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: SupervisionChoice::Interrupt.key().to_string(),
        }),
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == INTERRUPT_NOTATION
        ),
        "Interrupt must send the interrupt notation, got {effects:?}"
    );
    assert!(
        !m.overlays().is_empty(),
        "an interrupt that may not land must leave the modal up to try again"
    );
}

/// A synchronous Lua wedge swallows `<C-c>` without a trace: the engine
/// never sees it, nothing changes on screen, and a user pressing it again
/// has no way to tell a key that did nothing from one that never arrived.
/// The modal holds the two facts that settle it -- an interrupt was routed
/// from here, and the wedge it was aimed at is still being reported -- so it
/// says so.
#[test]
fn an_interrupt_the_engine_never_reacted_to_is_reported_on_the_modal() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: INTERRUPT_NOTATION.to_string(),
        }),
    );
    assert!(
        !m.engine_busy()
            .expect("the modal stays up over an interrupt")
            .message()
            .contains("interrupt sent"),
        "an interrupt whose answer could still be in flight must not be \
         reported as unanswered"
    );

    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD + INTERRUPT_REACTION_WINDOW,
        },
    );
    let message = m
        .engine_busy()
        .expect("the wedge outlived the interrupt, so the modal is still up")
        .message();
    assert!(
        message.ends_with("interrupt sent 5s ago, nothing has answered since"),
        "the modal says nothing about an interrupt that changed nothing: {message}"
    );

    // and a session where nobody pressed it says nothing about one
    let mut untouched = model();
    let _ = update(
        &mut untouched,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD + INTERRUPT_REACTION_WINDOW,
        },
    );
    assert!(
        !untouched
            .engine_busy()
            .expect("modal")
            .message()
            .contains("interrupt"),
        "a modal nobody interrupted must not claim one was sent"
    );
}

#[test]
fn a_dead_connections_modal_does_not_answer_the_interrupt_key() {
    let mut m = attended_model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );

    let notation = SupervisionChoice::Interrupt.key().to_string();
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: notation.clone(),
        }),
    );
    // not consumed and not acted on: a key this wedge offers no choice for
    // is an ordinary keystroke, and it goes where an ordinary keystroke goes
    assert!(
        matches!(&effects[..], [Effect::Rpc(RpcCall::Input { notation: sent })] if *sent == notation),
        "a disabled choice must fall through to the engine, got {effects:?}"
    );
    assert!(
        !m.overlays().is_empty(),
        "an unanswered key must not close the modal"
    );
}

/// The key on the modal reaches the respawn, from every wedge that paints
/// it -- and no other key does, so a restart is never something a user
/// arrives at by typing.
#[test]
fn the_restart_key_reaches_the_respawn_and_no_other_key_does() {
    for kind in [WedgeKind::ReadSide, WedgeKind::WriteSide, WedgeKind::Dead] {
        let mut m = attended_model();
        let _ = update(
            &mut m,
            Msg::EngineLiveness {
                wedge: Some(kind),
                observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
            },
        );
        assert!(!m.overlays().is_empty(), "{kind:?} opened no modal");
        for notation in ["R", "r", "x", "<CR>", SupervisionChoice::Interrupt.key()] {
            let effects = update(
                &mut m,
                Msg::Key(Key {
                    notation: notation.to_string(),
                }),
            );
            assert!(
                !effects.iter().any(|e| matches!(e, Effect::RestartEngine)),
                "{kind:?} reached a respawn through {notation:?}: {effects:?}"
            );
            assert!(
                m.engine_busy().is_some(),
                "{kind:?} lost its modal to {notation:?}"
            );
        }

        let effects = update(
            &mut m,
            Msg::Key(Key {
                notation: RESTART_NOTATION.to_string(),
            }),
        );
        assert!(
            effects.iter().any(|e| matches!(e, Effect::RestartEngine)),
            "{kind:?} does not restart on the key it paints for it: {effects:?}"
        );
        assert!(
            m.engine_busy().is_none(),
            "{kind:?} left the modal up over the restart it asked for"
        );
    }
}

/// The banner names `<F5>` from the first reading, so the key restarts
/// through the whole stretch before the modal opens, and the routed copy
/// of the key sits behind the restart, which ends the batch before it.
#[test]
fn f5_restarts_at_a_standing_wedge_with_no_modal_open() {
    for kind in [WedgeKind::ReadSide, WedgeKind::WriteSide, WedgeKind::Dead] {
        for secs in 10..=29 {
            let mut m = model();
            let _ = update(
                &mut m,
                Msg::EngineLiveness {
                    wedge: Some(kind),
                    observed_for: Duration::from_secs(secs),
                },
            );
            assert!(
                m.engine_busy().is_none(),
                "{kind:?} at {secs}s opened the modal"
            );
            let effects = update(
                &mut m,
                Msg::Key(Key {
                    notation: RESTART_NOTATION.to_string(),
                }),
            );
            let restart = effects
                .iter()
                .position(|e| matches!(e, Effect::RestartEngine));
            let routed = effects
                .iter()
                .position(|e| matches!(e, Effect::Rpc(RpcCall::Input { .. })));
            assert!(
                restart.is_some_and(|at| routed.is_none_or(|key| at < key)),
                "{kind:?} at {secs}s: {effects:?}"
            );
        }
    }
}

/// A healthy session's `<F5>` is the user's own key, mapped or not.
#[test]
fn f5_reaches_nvim_when_no_wedge_stands() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: Duration::from_secs(12),
        },
    );
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: None,
            observed_for: Duration::ZERO,
        },
    );
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: RESTART_NOTATION.to_string(),
        }),
    );
    assert!(
        matches!(&effects[..], [Effect::Rpc(RpcCall::Input { notation })] if notation == RESTART_NOTATION),
        "{effects:?}"
    );
}

/// The banner leads the column whatever stood there before it, and its
/// two lines carry the warning role.
#[test]
fn the_banner_takes_the_first_slot_in_the_warning_role() {
    use crate::native::views::StyleRole;
    let mut m = model();
    let _ = m
        .engine
        .record_native_notice("an earlier notice".to_string(), false);
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: Duration::from_secs(4),
        },
    );
    let boxes = m.engine.messages.visible_toasts_in(40, 60);
    let first: Vec<(String, StyleRole)> = boxes[0]
        .iter()
        .map(|spans| (spans[0].text.clone(), spans[0].role))
        .collect();
    assert_eq!(
        first,
        [
            (
                "nvim has not answered for 14s".to_string(),
                StyleRole::Warning
            ),
            (
                "<F5> restart   <C-c> interrupt".to_string(),
                StyleRole::Warning
            ),
        ]
    );
    assert_eq!(boxes[1][0][0].role, StyleRole::Plain);
}

#[test]
fn dismiss_closes_the_modal_keeps_the_banner_and_does_not_reopen() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: SupervisionChoice::Dismiss.key().to_string(),
        }),
    );
    // dismiss-and-forward: closing an annunciator the user never asked for
    // may not cost them the keystroke it took to close it
    assert!(
        matches!(&effects[..], [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"),
        "Dismiss must still deliver the <Esc> to the engine: {effects:?}"
    );
    assert!(m.overlays().is_empty(), "Dismiss must close the modal");
    assert_eq!(
        visible_texts(&m),
        banner(WedgeKind::ReadSide, ENGINE_BUSY_MODAL_THRESHOLD),
        "the underlying condition has not changed, so the banner stays"
    );

    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD * 2,
        },
    );
    assert!(
        m.overlays().is_empty(),
        "the dismissed modal reopened on the next observation: {:?}",
        m.overlays()
    );
}

/// A recovered engine that wedges again is a new episode, and a modal
/// dismissed during the previous one must not silence it.
#[test]
fn a_new_wedge_episode_offers_the_modal_again() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: SupervisionChoice::Dismiss.key().to_string(),
        }),
    );
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: None,
            observed_for: Duration::ZERO,
        },
    );
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    assert!(
        matches!(
            m.overlays().last().map(|o| &o.kind),
            Some(OverlayKind::EngineBusy(_))
        ),
        "a fresh wedge must be offered its own modal: {:?}",
        m.overlays()
    );
}

/// The modal answers its own choices and takes nothing else, so a session
/// that keeps typing at a slow operation still has its keystrokes applied
/// when that operation finishes.
#[test]
fn the_modal_answers_its_choices_and_passes_every_other_key_through() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    assert!(!m.overlays().is_empty(), "the modal must be open");
    assert_eq!(
        m.focus(),
        Focus::Engine,
        "the modal must not take the keyboard from the engine it is describing"
    );

    // "i" above all: it is the key a user waiting out a slow operation
    // reaches for by reflex, and the modal binding it would answer that
    // reflex by aborting the operation they were waiting for
    for notation in ["i", "a", "x", "r"] {
        let effects = update(
            &mut m,
            Msg::Key(Key {
                notation: notation.into(),
            }),
        );
        assert!(
            matches!(&effects[..], [Effect::Rpc(RpcCall::Input { notation: sent })] if sent == notation),
            "a key the modal does not answer must reach the engine: {notation:?} gave {effects:?}"
        );
        assert!(
            !m.overlays().is_empty(),
            "and {notation:?} must not close the modal on the way past"
        );
    }

    // the one key it does answer, from the same stack position
    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: SupervisionChoice::Dismiss.key().to_string(),
        }),
    );
    assert!(
        matches!(&effects[..], [Effect::Rpc(RpcCall::Input { notation })] if notation == "<Esc>"),
        "answering the modal must cost no keystroke: {effects:?}"
    );
    assert!(m.overlays().is_empty(), "Dismiss must close the modal");
}

/// The exemption to the rule the test below pins, and what makes it safe to
/// grant: a connection that is gone offers only keys nothing else answers.
///
/// A `Dead` modal stacked over a picker paints `[<F5>] Restart` and
/// `[<C-q>] Quit view`. If the focus rule silenced those the way it silences
/// `<Esc>`, the modal would be naming keys that do nothing -- and unlike
/// every other wedge, this one cannot be dismissed and the engine under it
/// cannot be reached, so the two keys it paints are the only way out of the
/// session at all.
#[test]
fn a_focused_overlays_keys_never_collide_with_a_dead_engines_choices() {
    /// Every notation an overlay holding the keyboard acts on: the generic
    /// `<Esc>` pop, the tree's own navigation and open, and the query
    /// editing a picker applies to anything printable plus `<BS>`.
    const FOCUSED_OVERLAY_KEYS: [&str; 5] = ["<Esc>", "<CR>", "<Up>", "<Down>", "<BS>"];

    for choice in WedgeKind::Dead.choices() {
        let key = choice.key();
        assert!(
            !FOCUSED_OVERLAY_KEYS.contains(&key),
            "a dead engine offers {choice:?} on {key:?}, which an overlay \
             holding the keyboard answers itself: answering it here as well \
             would act on both"
        );
        assert!(
            key.len() > 1,
            "a dead engine offers {choice:?} on the bare key {key:?}, which \
             a picker would fold into its query"
        );
    }
}

/// The exemption, driven: a tree open when the connection dies keeps its own
/// keys, and the modal above it still answers the two that are the only way
/// out.
#[test]
fn a_dead_engines_choices_are_answered_over_an_overlay_that_holds_the_keyboard() {
    let mut m = attended_model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let tree_id = match m.overlays().last() {
        Some(overlay) if matches!(overlay.kind, OverlayKind::Tree(_)) => overlay.id,
        other => unreachable!("toggle must have opened a Tree overlay: {other:?}"),
    };
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::Dead),
            observed_for: Duration::ZERO,
        },
    );
    assert_eq!(
        m.focus(),
        Focus::Native(tree_id),
        "the annunciator took focus from the overlay the user opened"
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: RESTART_NOTATION.to_string(),
        }),
    );
    assert!(
        effects.iter().any(|e| matches!(e, Effect::RestartEngine)),
        "the only way out of a dead session was painted and not answered: \
         {effects:?}"
    );
    assert_eq!(
        m.focus(),
        Focus::Native(tree_id),
        "answering the annunciator closed the overlay underneath it"
    );
}

/// The modal opening over an overlay that does hold the keyboard must not
/// take it: a picker or tree open when a wedge is noticed keeps answering
/// its own keys, exactly as it would have with no modal on screen.
#[test]
fn a_modal_over_a_focused_overlay_leaves_that_overlays_keys_alone() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    );
    let tree_id = match m.overlays().last() {
        Some(overlay) if matches!(overlay.kind, OverlayKind::Tree(_)) => overlay.id,
        other => unreachable!("toggle must have opened a Tree overlay: {other:?}"),
    };
    let _ = update(
        &mut m,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    assert_eq!(m.overlays().len(), 2, "{:?}", m.overlays());
    assert_eq!(
        m.focus(),
        Focus::Native(tree_id),
        "the annunciator took focus from the overlay the user opened"
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".into(),
        }),
    );
    // the same <Esc> does to the tree exactly what it would have done with
    // no annunciator ever raised, which is the whole invariant: the modal
    // changes what is on screen, never what a key means. And it does not
    // *also* count as an answer to the annunciator: one keypress dismissing
    // two things is one of them dismissed by accident, and this modal is
    // offered once per episode -- an accidental dismissal is the whole
    // offer, spent on something the user never chose
    assert!(
        matches!(&effects[..], [Effect::TreeClose]),
        "the tree must still answer its own key: {effects:?}"
    );
    assert!(
        m.engine_busy().is_some(),
        "the <Esc> that closed the tree also closed the annunciator over it: {:?}",
        m.overlays()
    );
    assert_eq!(m.focus(), Focus::Engine);

    // and with nothing else claiming it, the very next <Esc> answers the
    // annunciator exactly as it always did
    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "<Esc>".into(),
        }),
    );
    assert!(m.engine_busy().is_none(), "{:?}", m.overlays());
}

/// The interrupt is picked by the very key it sends, so an open modal
/// changes nothing about what reaches nvim -- only whether the episode is
/// still being announced.
#[test]
fn the_interrupt_key_puts_the_same_bytes_on_the_wire_modal_or_not() {
    let mut wedged = model();
    let _ = update(
        &mut wedged,
        Msg::EngineLiveness {
            wedge: Some(WedgeKind::ReadSide),
            observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
        },
    );
    assert!(wedged.engine_busy().is_some(), "the modal must be open");
    let with_modal = update(
        &mut wedged,
        Msg::Key(Key {
            notation: INTERRUPT_NOTATION.to_string(),
        }),
    );

    let mut healthy = model();
    let without_modal = update(
        &mut healthy,
        Msg::Key(Key {
            notation: INTERRUPT_NOTATION.to_string(),
        }),
    );

    assert!(
        matches!(&without_modal[..], [Effect::Rpc(RpcCall::Input { notation })] if notation == INTERRUPT_NOTATION),
        "the no-modal path must forward the interrupt unchanged: {without_modal:?}"
    );
    assert_eq!(
        format!("{with_modal:?}"),
        format!("{without_modal:?}"),
        "picking the choice must produce the identical wire input"
    );
    assert!(
        wedged.engine_busy().is_some(),
        "an interrupt that may not land must leave the modal up to try again"
    );
}

/// Every key runs the keypress bookkeeping the rest of `update` owes it,
/// including the keys the modal answers: an annunciator on screen may not
/// quietly change what a keypress means anywhere else in the model. The
/// startup hold is that bookkeeping -- the first key ends the window,
/// whichever key it is.
#[test]
fn a_key_the_modal_answers_still_ends_the_startup_hold() {
    for notation in [
        SupervisionChoice::Interrupt.key(),
        SupervisionChoice::Dismiss.key(),
    ] {
        let mut m = model();
        let _ = update(
            &mut m,
            Msg::EngineLiveness {
                wedge: Some(WedgeKind::ReadSide),
                observed_for: ENGINE_BUSY_MODAL_THRESHOLD,
            },
        );
        let _ = m
            .engine
            .record_message("echomsg".to_string(), vec![(0, "written".into())], false);
        assert!(
            !visible_texts(&m).iter().any(|line| line == "written"),
            "parked by the hold, not stacked: {:?}",
            visible_texts(&m)
        );

        let _ = update(
            &mut m,
            Msg::Key(Key {
                notation: notation.to_string(),
            }),
        );
        assert!(
            visible_texts(&m).iter().any(|line| line == "written"),
            "{notation:?} skipped the startup-hold release: {:?}",
            visible_texts(&m)
        );
    }
}

/// The swap-probe generation `effects` asks the engine to answer with.
fn swap_probe_generation(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Rpc(RpcCall::ProbeSwapRecovery { generation }) => Some(*generation),
            _ => None,
        })
        .unwrap_or_else(|| panic!("nothing here armed a swap probe: {effects:?}"))
}

/// Folds one `EngineAttached` -- the cutover's own first act against a fresh
/// connection -- and answers with the probe generation it armed.
fn attach_swap_probe(m: &mut Model) -> u64 {
    let effects = update(m, Msg::EngineAttached);
    swap_probe_generation(&effects)
}

/// Folds one `VimEnter` and answers with the probe generation it armed, so a
/// reading below carries the tag the model is actually waiting on.
fn arm_swap_probe(m: &mut Model) -> u64 {
    let effects = update(
        m,
        Msg::EngineRequest(EngineRequest::VimEnter {
            token: ReplyToken { msgid: 7 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        }),
    );
    swap_probe_generation(&effects)
}

/// The third resolve trigger, and the one that has to come first inside the
/// key arm: the release re-stamps what it drains, and the dismissal that
/// runs immediately after keeps only what carries the current stamp.
#[test]
fn the_first_keypress_releases_the_startup_hold_before_it_dismisses_anything() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::MsgShow {
                kind: "echomsg".into(),
                content: vec![(0, "a plugin said something".into())],
                replace_last: false,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(m.engine.messages.entries.is_empty(), "parked, not stacked");

    let _ = update(
        &mut m,
        Msg::Key(Key {
            notation: "l".into(),
        }),
    );
    assert_eq!(
        m.engine.messages.entries.len(),
        1,
        "the key that ended the window has to leave what it released on screen: {:?}",
        m.engine.messages.entries
    );
}

/// The deadline trigger, which is the only one a launch that never reaches
/// `VimEnter` gets at all.
#[test]
fn the_hold_deadline_releases_what_the_probe_never_answered_for() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "echomsg".into(),
            content: vec![(0, "a plugin said something".into())],
            replace_last: false,
        }]),
    );
    assert!(m.engine.messages.entries.is_empty());
    let expired = Msg::StartupHoldExpired {
        generation: m.surface_conflicts.engine_generation(),
    };
    let effects = update(&mut m, expired);
    assert_eq!(m.engine.messages.entries.len(), 1);
    assert_eq!(
        armed_slots(&effects),
        vec![m.engine.messages.entries[0].id()],
        "a parked message's dismissal timer starts when the release puts it \
         at the top of the stack, never while it was still parked: {effects:?}"
    );
    assert!(m.dirty, "a line arriving on screen is a repaint");
}

/// What nvim said before view had a UI is history, never a toast -- not
/// when it arrives, and not when the startup hold lets go of what it
/// parked.
///
/// The lines are already spent: under nvim's own UI they scrolled past
/// during startup, and the promise view's own notice makes about them is
/// that `<leader>fm` can still show them. Routing them through the message
/// stack would replay a whole launch onto the first settled frame.
#[test]
fn what_nvim_said_before_the_attach_reaches_the_history_and_never_the_stack() {
    let mut m = model();
    let hold = armed_hold_generation(&update(&mut m, Msg::EngineAttached));
    let _ = update(
        &mut m,
        Msg::StartupMessages {
            text: "PRE-ATTACH-MARKER\nsecond line\n\n".to_string(),
        },
    );
    assert_eq!(
        m.engine
            .toast_history
            .entries()
            .map(|e| e.lines())
            .collect::<Vec<_>>(),
        vec![vec![
            "PRE-ATTACH-MARKER".to_string(),
            "second line".to_string()
        ]],
        "one entry carries the whole launch, its lines top-down: the \
         history reads newest first, so an entry per line hands a startup \
         traceback back upside down"
    );
    assert!(
        m.engine.messages.entries.is_empty(),
        "a startup line must never take the toast slot: {:?}",
        m.engine.messages.entries
    );
    assert!(m.dirty, "the history overlay's own contents changed");

    let _ = update(&mut m, Msg::StartupHoldExpired { generation: hold });
    assert!(
        m.engine.messages.entries.is_empty(),
        "the release drains what the hold parked, and a seeded line was \
         never parked: {:?}",
        m.engine.messages.entries
    );
}

/// The generation the one hold deadline `effects` arms carries.
fn armed_hold_generation(effects: &[Effect]) -> u64 {
    let generations: Vec<u64> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ScheduleStartupHold { generation, .. } => Some(*generation),
            _ => None,
        })
        .collect();
    assert_eq!(
        generations.len(),
        1,
        "one hold deadline per attach: {effects:?}"
    );
    generations[0]
}

/// The restart the product performs: the dead engine's windowed surfaces
/// are closed, then its overlays and its conflict state are dropped
/// together, before the replacement is spawned (`restart_engine`). Answers
/// what the closes owe the executor.
fn restart(m: &mut Model) -> Vec<Effect> {
    let closed = super::forget_native_windows(m);
    m.engine.forget_overlays();
    m.forget_engine_windows();
    m.forget_engine_conflicts();
    closed
}

/// The replacement engine numbers its windows from 1000 again, so a
/// handle the dead engine's tree window held comes back as the person's
/// own split. The tree has to read closed, since the replacement has no
/// window for it, and the recycled handle has to place an ordinary pane.
#[test]
fn a_restart_closes_the_windowed_tree_and_frees_its_handle() {
    use crate::native::geometry::NativeSurface;

    let mut m = focused_windowed_tree();
    assert_eq!(m.focus(), Focus::Pane(NativeSurface::Tree));
    let closed = restart(&mut m);
    assert!(
        closed
            .iter()
            .any(|effect| matches!(effect, Effect::TreeClose)),
        "the tree's scan was left running for a closed tree: {closed:?}"
    );
    assert!(
        m.tree_mut().is_none(),
        "the tree reads open with no window in the replacement"
    );
    let _ = update(&mut m, tree_window_placed());
    assert_ne!(
        m.focus(),
        Focus::Pane(NativeSurface::Tree),
        "the replacement's window on the recycled handle was placed as the \
         dead engine's tree"
    );
    assert_eq!(
        m.engine.grids().native_surface(GridId(TREE_GRID)),
        None,
        "the replacement's window on the recycled handle paints the tree"
    );
    let focus_before = m.focus();
    let reopened = replacement_vim_enter(&mut m);
    assert_reopened(&m, &reopened, NativeSurface::Tree, focus_before);
    assert!(
        reopened
            .iter()
            .any(|effect| matches!(effect, Effect::TreeScan { .. })),
        "the reopened tree lists nothing: {reopened:?}"
    );
}

/// The replacement engine's `VimEnter`, which is where a surface the
/// restart closed opens again.
fn replacement_vim_enter(m: &mut Model) -> Vec<Effect> {
    update(
        m,
        Msg::EngineRequest(EngineRequest::VimEnter {
            token: ReplyToken { msgid: 99 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        }),
    )
}

/// `surface` open again after a restart, in a window of its own, with the
/// keyboard left where it was.
fn assert_reopened(
    m: &Model,
    effects: &[Effect],
    surface: crate::native::geometry::NativeSurface,
    focus_before: Focus,
) {
    let opens: Vec<&Effect> = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Rpc(RpcCall::OpenNativeWindow { .. })))
        .collect();
    assert!(
        matches!(
            opens[..],
            [Effect::Rpc(RpcCall::OpenNativeWindow { surface: asked, enter: false, .. })]
                if *asked == surface
        ),
        "the restart closed the windowed {surface:?} and the replacement never \
         asked for its window again: {effects:?}"
    );
    assert!(
        m.surfaces.pending_open(surface),
        "the reopen is not awaiting its reply"
    );
    assert_eq!(
        m.focus(),
        focus_before,
        "the reopen moved focus off {focus_before:?}"
    );
}

/// The windowed agent panel comes back after a restart, the way the floating
/// one stays open across it.
#[test]
fn a_restart_reopens_the_windowed_agent_panel_at_the_replacements_vim_enter() {
    use crate::native::geometry::NativeSurface;

    let mut m = focused_windowed_agent();
    let _ = restart(&mut m);
    assert!(
        !m.ai_panel_overlay_open(),
        "the agent panel reads open with no window in the replacement"
    );
    let focus_before = m.focus();
    let reopened = replacement_vim_enter(&mut m);
    assert_reopened(&m, &reopened, NativeSurface::Agent, focus_before);
    assert!(
        m.ai_panel_overlay_open(),
        "the panel's state was not seated"
    );
}

/// The windowed notification stream comes back after a restart.
#[test]
fn a_restart_reopens_the_windowed_notification_stream_at_the_replacements_vim_enter() {
    use crate::native::geometry::NativeSurface;

    let mut m = focused_windowed_notifications();
    let _ = restart(&mut m);
    let focus_before = m.focus();
    let reopened = replacement_vim_enter(&mut m);
    assert_reopened(&m, &reopened, NativeSurface::Notifications, focus_before);
}

/// A second `VimEnter` reopens nothing: the record is spent by the first.
#[test]
fn a_restarts_reopen_is_asked_for_once() {
    let mut m = focused_windowed_tree();
    let _ = restart(&mut m);
    let _ = replacement_vim_enter(&mut m);
    let again = replacement_vim_enter(&mut m);
    assert!(
        !again
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::OpenNativeWindow { .. }))),
        "a second VimEnter opened the tree again: {again:?}"
    );
}

/// An open still in flight when the engine dies is retired, so the dead
/// connection's late reply claims nothing, and the surface it was opening
/// comes back with the replacement.
#[test]
fn a_restart_retires_an_open_in_flight_and_reopens_its_surface() {
    use crate::native::geometry::NativeSurface;

    let mut m = windowed_tree_model();
    let effects = update(&mut m, tree_toggle());
    let stale = opened_generation(&effects);
    assert!(m.surfaces.pending_open(NativeSurface::Tree));
    let closed = restart(&mut m);
    assert!(
        !m.surfaces.pending_open(NativeSurface::Tree),
        "the dead engine's open was left pending"
    );
    assert!(
        closed
            .iter()
            .any(|effect| matches!(effect, Effect::TreeClose)),
        "the tree's scan was left running for a closed tree: {closed:?}"
    );
    let late = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: stale,
            surface: NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    assert_eq!(
        m.engine.grids().native_window(NativeSurface::Tree),
        None,
        "the dead engine's late reply claimed a window: {late:?}"
    );
    let focus_before = m.focus();
    let reopened = replacement_vim_enter(&mut m);
    assert_reopened(&m, &reopened, NativeSurface::Tree, focus_before);
}

/// The deadline a dead engine's attach armed is still sleeping in its
/// thread when the replacement attaches and arms its own; it wakes first.
/// Its expiry carries the generation it was armed under, and the hold the
/// replacement is still parking messages under stays until the expiry
/// carrying the replacement's own -- or the dead engine's clock releases
/// the replacement's startup messages onto the stack early.
#[test]
fn a_dead_engines_hold_expiry_does_not_release_the_replacements() {
    let mut m = model();
    let dead = armed_hold_generation(&update(&mut m, Msg::EngineAttached));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("the dead engine said this")]),
    );
    assert!(
        m.engine.messages.entries.is_empty(),
        "parked under the hold"
    );

    restart(&mut m);
    assert_eq!(
        m.engine.messages.startup_hold(),
        crate::native::toast::StartupHold::Pending,
        "a replacement is a launch, and its hold opens before it can say anything"
    );
    assert_eq!(
        m.engine.messages.entries.len(),
        1,
        "what the dead engine parked ends as its deadline would have: released"
    );
    let live = armed_hold_generation(&update(&mut m, Msg::EngineAttached));
    assert_ne!(
        dead, live,
        "two engines, one generation: nothing tells the expiries apart"
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("the replacement said this")]),
    );
    assert_eq!(
        m.engine.messages.held().len(),
        1,
        "the replacement's startup message parks like a launch's"
    );

    let _ = update(&mut m, Msg::StartupHoldExpired { generation: dead });
    assert_eq!(
        m.engine.messages.entries.len(),
        1,
        "the dead engine's deadline released the replacement's hold: {:?}",
        m.engine.messages.entries
    );
    let _ = update(&mut m, Msg::StartupHoldExpired { generation: live });
    assert_eq!(
        m.engine.messages.entries.len(),
        2,
        "the replacement's own deadline releases it"
    );
}

/// The common restart: a session long past its hold loses its engine, and
/// the replacement sources the same config, whose plugins raise the same
/// wall of setup-time complaints. Every one of them parks, the way the
/// first launch's did, rather than toasting over the notice that explains
/// them.
#[test]
fn a_replacement_engines_startup_messages_park_the_way_a_launchs_do() {
    let mut m = started_model();
    let _ = update(&mut m, Msg::Redraw(vec![echomsg("mid-session")]));
    assert_eq!(m.engine.messages.entries.len(), 1, "the hold is over");

    restart(&mut m);
    let live = armed_hold_generation(&update(&mut m, Msg::EngineAttached));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("noice.nvim: Noice needs ext_messages")]),
    );
    assert_eq!(
        m.engine.messages.entries.len(),
        1,
        "the replacement's setup-time complaint toasted: {:?}",
        m.engine.messages.entries
    );
    assert_eq!(m.engine.messages.held().len(), 1);

    let _ = update(&mut m, Msg::StartupHoldExpired { generation: live });
    assert_eq!(m.engine.messages.entries.len(), 2);
}

/// A restart whose attach fails arms no deadline for anyone: the dead
/// engine's expiry names a generation nothing answers to, and no attach
/// follows to arm a fresh one. What the dead engine parked cannot wait on
/// either -- it is released at the restart itself, ahead of the attach
/// that may fail.
#[test]
fn a_failed_attach_strands_nothing_the_dead_engine_parked() {
    let mut m = model();
    let dead = armed_hold_generation(&update(&mut m, Msg::EngineAttached));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("the dead engine said this")]),
    );
    assert_eq!(m.engine.messages.held().len(), 1, "parked under the hold");

    restart(&mut m);
    assert_eq!(
        m.engine.messages.entries.len(),
        1,
        "released at the restart, not left to a deadline nobody will arm"
    );
    assert!(m.engine.messages.held().is_empty());

    let effects = update(&mut m, Msg::StartupHoldExpired { generation: dead });
    assert_eq!(
        armed_slots(&effects),
        vec![m.engine.messages.entries[0].id()],
        "the released line's dismissal timer starts on the first fold after \
         the restart, whatever that fold carries: {effects:?}"
    );
    assert_eq!(
        m.engine.messages.entries.len(),
        1,
        "the stale expiry neither doubles the release nor ends the fresh hold"
    );
    assert_eq!(
        m.engine.messages.startup_hold(),
        crate::native::toast::StartupHold::Pending,
        "the hold waits for the attempt that succeeds"
    );
}

#[test]
fn a_connection_is_asked_what_it_recovered_the_moment_it_attaches() {
    let mut m = model();
    let effects = update(&mut m, Msg::EngineAttached);
    assert!(
        matches!(
            effects.as_slice(),
            [
                Effect::Rpc(RpcCall::ProbeSwapRecovery { .. }),
                Effect::ScheduleStartupHold { .. }
            ]
        ),
        "a connection nobody asks until VimEnter is a connection that never \
         answers when a startup error parks it first, and one whose startup \
         hold has no deadline is one a silent launch never ends: {effects:?}"
    );
}

#[test]
fn one_connection_says_its_recovery_failed_once_however_often_it_is_asked() {
    let mut m = model();
    const E305: &str = "E305: No swap file found for /home/u/notes.md";
    let attached = attach_swap_probe(&mut m);
    let first = update(
        &mut m,
        Msg::SwapRecovered {
            generation: attached,
            recovered: Vec::new(),
            reported: false,
            failure: Some(E305.to_string()),
            empty: true,
            swap_off: false,
            entered: false,
        },
    );
    assert!(!first.is_empty(), "the first reading said nothing");
    let entered = arm_swap_probe(&mut m);
    let again = update(
        &mut m,
        Msg::SwapRecovered {
            generation: entered,
            recovered: Vec::new(),
            reported: true,
            failure: Some(E305.to_string()),
            empty: true,
            swap_off: false,
            entered: true,
        },
    );
    assert!(
        again.is_empty(),
        "the same connection told the user twice about one failure: {again:?}"
    );
    let said = visible_texts(&m)
        .into_iter()
        .filter(|line| line.contains(E305))
        .count();
    assert_eq!(said, 1, "{:?}", visible_texts(&m));
}

#[test]
fn a_replacement_connection_may_report_the_same_failure_its_predecessor_did() {
    let mut m = model();
    const E305: &str = "E305: No swap file found for /home/u/notes.md";
    let first = attach_swap_probe(&mut m);
    let _ = update(
        &mut m,
        Msg::SwapRecovered {
            generation: first,
            recovered: Vec::new(),
            reported: false,
            failure: Some(E305.to_string()),
            empty: true,
            swap_off: false,
            entered: false,
        },
    );
    let second = attach_swap_probe(&mut m);
    let _ = update(
        &mut m,
        Msg::SwapRecovered {
            generation: second,
            recovered: Vec::new(),
            reported: false,
            failure: Some(E305.to_string()),
            empty: true,
            swap_off: false,
            entered: false,
        },
    );
    // read off the stack rather than off the effects: the second notice
    // lands behind the first, and a toast that arrives behind one already
    // standing arms no timer of its own (`Messages::top_slot`), so an empty
    // effect list no longer says anything about whether it was raised
    let said = visible_texts(&m)
        .into_iter()
        .filter(|line| line.contains(E305))
        .count();
    assert_eq!(
        said,
        2,
        "a fresh connection's failure went unsaid because the one it \
         replaced had already failed the same way: {:?}",
        visible_texts(&m)
    );
}

#[test]
fn vim_enter_is_answered_first_and_then_asked_what_it_recovered() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::EngineRequest(EngineRequest::VimEnter {
            token: ReplyToken { msgid: 7 },
            leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
        }),
    );
    assert!(
        matches!(
            effects.as_slice(),
            [
                Effect::Reply {
                    value: ReplyValue::Nil,
                    ..
                },
                Effect::Rpc(RpcCall::ProbeSwapRecovery { .. }),
            ]
        ),
        "a probe queued ahead of the reply waits on the engine that is \
         waiting on view: {effects:?}"
    );
}

#[test]
fn each_connection_gets_its_own_swap_probe_generation() {
    let mut m = model();
    let first = arm_swap_probe(&mut m);
    let second = arm_swap_probe(&mut m);
    assert_ne!(
        first, second,
        "two engines sharing one probe generation cannot be told apart when \
         both readings land in the sink they share"
    );
}

#[test]
fn a_session_that_recovered_nothing_neither_speaks_nor_redraws() {
    let mut m = model();
    let generation = arm_swap_probe(&mut m);
    let effects = update(
        &mut m,
        Msg::SwapRecovered {
            generation,
            recovered: Vec::new(),
            reported: false,
            failure: None,
            empty: false,
            swap_off: false,
            entered: true,
        },
    );
    assert!(effects.is_empty(), "{effects:?}");
    assert!(visible_texts(&m).is_empty(), "{:?}", visible_texts(&m));
}

#[test]
fn a_swap_recovery_announces_what_came_back_and_redraws_the_report_away() {
    let mut m = model();
    let generation = arm_swap_probe(&mut m);
    let effects = update(
        &mut m,
        Msg::SwapRecovered {
            generation,
            recovered: vec!["/home/u/notes.md".to_string()],
            reported: true,
            failure: None,
            empty: false,
            swap_off: false,
            entered: true,
        },
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Redraw))),
        "nothing takes nvim's report off the buffer: {effects:?}"
    );
    let notice =
        crate::native::supervision::swap_recovery_notice(&["notes.md".to_string()]).unwrap();
    assert!(
        visible_texts(&m).contains(&notice),
        "the recovery went unannounced: {:?}",
        visible_texts(&m)
    );
    assert!(
        m.dirty,
        "the notice was recorded without asking for a paint"
    );
}

#[test]
fn a_recovery_that_restored_nothing_still_redraws_and_stays_quiet() {
    let mut m = model();
    let generation = arm_swap_probe(&mut m);
    let effects = update(
        &mut m,
        Msg::SwapRecovered {
            generation,
            recovered: Vec::new(),
            reported: true,
            failure: None,
            empty: false,
            swap_off: false,
            entered: true,
        },
    );
    assert!(
        matches!(effects.as_slice(), [Effect::Rpc(RpcCall::Redraw)]),
        "a recovery that took nothing back owes the user no line, only the \
         report off their buffer: {effects:?}"
    );
    assert!(visible_texts(&m).is_empty(), "{:?}", visible_texts(&m));
}

#[test]
fn a_recovery_that_failed_names_the_error_and_never_redraws_it_away() {
    let mut m = model();
    let generation = arm_swap_probe(&mut m);
    const E305: &str = "E305: No swap file found for /home/u/notes.md";
    let effects = update(
        &mut m,
        Msg::SwapRecovered {
            generation,
            recovered: Vec::new(),
            reported: true,
            failure: Some(E305.to_string()),
            empty: true,
            swap_off: false,
            entered: true,
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Redraw))),
        "view redrew away an error it did not raise, leaving an empty buffer \
         with nothing on screen to explain it: {effects:?}"
    );
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains(E305)),
        "the failure reached the user without nvim's own account of it: \
         {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|line| line.contains("swap recovery failed")),
        "nothing told the user the buffer they are looking at is empty \
         because a recovery failed: {texts:?}"
    );
    assert!(m.dirty, "the failure notice was recorded without a paint");
}

#[test]
fn a_recovery_that_came_back_damaged_is_not_worded_as_one_that_failed() {
    let mut m = model();
    let generation = arm_swap_probe(&mut m);
    const E312: &str = "E312: Errors detected while recovering; look for lines starting with ???";
    let effects = update(
        &mut m,
        Msg::SwapRecovered {
            generation,
            recovered: vec!["/home/u/notes.md".to_string()],
            reported: true,
            failure: Some(E312.to_string()),
            empty: false,
            swap_off: false,
            entered: true,
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Redraw))),
        "view redrew away the marker lines' own explanation: {effects:?}"
    );
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains(E312)),
        "the damage reached the user without nvim's own account of it: {texts:?}"
    );
    assert!(
        !texts.iter().any(|line| line.contains("failed")),
        "a buffer holding recovered work was reported as a failed recovery, \
         sending the user looking for text they are looking at: {texts:?}"
    );
}

#[test]
fn a_recovery_the_engine_only_warned_about_still_says_the_work_came_back() {
    let mut m = model();
    let generation = arm_swap_probe(&mut m);
    const E308: &str = "E308: Warning: Original file may have been changed";
    let effects = update(
        &mut m,
        Msg::SwapRecovered {
            generation,
            recovered: vec!["/home/u/notes.md".to_string()],
            reported: true,
            failure: Some(E308.to_string()),
            empty: false,
            swap_off: false,
            entered: true,
        },
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::Redraw))),
        "view redrew away the engine's warning that the file underneath the \
         recovered work has changed, leaving the next write to discover it: \
         {effects:?}"
    );
    let texts = visible_texts(&m);
    assert!(
        texts
            .iter()
            .any(|line| line.contains("unsaved changes recovered") && line.contains(E308)),
        "the warning and what came back were not said together: {texts:?}"
    );
}

#[test]
fn a_failure_that_left_the_file_in_place_never_says_the_buffer_is_empty() {
    let mut m = model();
    let generation = arm_swap_probe(&mut m);
    const E309: &str = "E309: Unable to read block 1 from /home/u/.notes.md.swp";
    let _ = update(
        &mut m,
        Msg::SwapRecovered {
            generation,
            recovered: Vec::new(),
            reported: true,
            failure: Some(E309.to_string()),
            empty: false,
            swap_off: false,
            entered: true,
        },
    );
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains(E309)),
        "the failure reached the user without nvim's own account of it: \
         {texts:?}"
    );
    assert!(
        !texts.iter().any(|line| line.contains("is empty")),
        "view told the user the text it is showing them is gone: {texts:?}"
    );
}

#[test]
fn a_reading_from_an_engine_that_has_been_replaced_is_dropped() {
    let mut m = model();
    let stale = arm_swap_probe(&mut m);
    let _current = arm_swap_probe(&mut m);
    let effects = update(
        &mut m,
        Msg::SwapRecovered {
            generation: stale,
            recovered: vec![
                "/w/a.md".to_string(),
                "/w/b.md".to_string(),
                "/w/c.md".to_string(),
            ],
            reported: true,
            failure: None,
            empty: false,
            swap_off: false,
            entered: true,
        },
    );
    assert!(
        effects.is_empty(),
        "a dead engine's reading spoke for the session that replaced it: \
         {effects:?}"
    );
    assert!(visible_texts(&m).is_empty(), "{:?}", visible_texts(&m));
}

/// Folds the `VimEnter` reading of a replacement engine that recovered
/// `recovered` with the swapfile option as `swap_off` says.
fn restart_reading(m: &mut Model, recovered: &[&str], swap_off: bool) -> Vec<Effect> {
    let generation = arm_swap_probe(m);
    update(
        m,
        Msg::SwapRecovered {
            generation,
            recovered: recovered.iter().map(|path| (*path).to_string()).collect(),
            reported: !recovered.is_empty(),
            failure: None,
            empty: false,
            swap_off,
            entered: true,
        },
    )
}

#[test]
fn a_restart_names_the_buffer_it_reopened_without_its_unsaved_changes() {
    let mut m = model();
    m.supervision
        .note_restart_unsaved(vec!["/w/README.md".to_string()]);
    let _ = restart_reading(&mut m, &[], true);
    assert_eq!(
        visible_texts(&m),
        [
            "view: README.md reopened from disk; its unsaved changes had no swap \
             file (swapfile is off)",
            "swapfile on in your config keeps unsaved changes through a restart.",
        ],
    );
}

/// `'swapfile'` is buffer-local and the replacement re-sources the config
/// that turned it off, so a remedy spelled as a command recovers nothing.
#[test]
fn the_no_swap_remedy_names_the_config_and_no_command() {
    let mut m = model();
    m.supervision
        .note_restart_unsaved(vec!["/w/a.md".to_string(), "/w/b.md".to_string()]);
    let _ = restart_reading(&mut m, &[], true);
    let texts = visible_texts(&m);
    let remedy = texts.last().map(String::as_str).unwrap_or_default();
    assert!(remedy.contains("in your config"), "{texts:?}");
    for command in [":set", "set "] {
        assert!(
            !texts.iter().any(|line| line.contains(command)),
            "the remedy names `{command}`: {texts:?}"
        );
    }
}

#[test]
fn a_restart_names_every_lost_buffer_and_none_it_recovered() {
    let mut m = model();
    m.supervision.note_restart_unsaved(vec![
        "/w/a.md".to_string(),
        "/w/b.md".to_string(),
        "/w/c.md".to_string(),
    ]);
    let _ = restart_reading(&mut m, &["/w/b.md"], false);
    let texts = visible_texts(&m);
    assert!(
        texts.contains(
            &"view: a.md, c.md reopened from disk; their unsaved changes had no \
              swap files"
                .to_string()
        ),
        "{texts:?}"
    );
    assert!(
        texts.contains(&"view: unsaved changes recovered for b.md".to_string()),
        "{texts:?}"
    );
}

#[test]
fn the_reading_before_vim_enter_leaves_the_restart_unsaved_set_in_place() {
    let mut m = model();
    m.supervision
        .note_restart_unsaved(vec!["/w/README.md".to_string()]);
    let generation = attach_swap_probe(&mut m);
    let _ = update(
        &mut m,
        Msg::SwapRecovered {
            generation,
            recovered: Vec::new(),
            reported: false,
            failure: None,
            empty: false,
            swap_off: false,
            entered: false,
        },
    );
    assert!(visible_texts(&m).is_empty(), "{:?}", visible_texts(&m));
    let _ = restart_reading(&mut m, &[], false);
    assert!(
        visible_texts(&m)
            .iter()
            .any(|line| line.starts_with("view: README.md reopened from disk")),
        "the attach reading spent the set the VimEnter reading answers for: {:?}",
        visible_texts(&m)
    );
}

#[test]
fn an_engines_replace_last_cannot_overwrite_a_notice_view_raised() {
    let mut m = model();
    let _ = m
        .engine
        .record_native_notice("view said this".to_string(), false);
    m.engine.messages.push(
        "echomsg".to_string(),
        vec![(0, "nvim replaced its own line".into())],
        true,
    );

    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line == "view said this"),
        "nvim's replace overwrote a line it never wrote: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|line| line == "nvim replaced its own line"),
        "{texts:?}"
    );
}

#[test]
fn msg_clear_retracts_what_nvim_showed_and_keeps_what_view_raised() {
    let mut m = model();
    m.engine.messages.push(
        "echomsg".to_string(),
        vec![(0, "nvim said this".into())],
        false,
    );
    let _ = m
        .engine
        .record_native_notice("view said this".to_string(), false);

    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::MsgClear]));

    let texts = visible_texts(&m);
    assert!(
        !texts.iter().any(|line| line == "nvim said this"),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|line| line == "view said this"),
        "an engine redraw retracted a line it never wrote: {texts:?}"
    );
}

/// The buffer nvim resolves the proposal's path to in the review tests
/// below. Any non-zero handle would do; a fixed one keeps the
/// `Msg::BufTextChanged`/`Msg::BufDetached` guards checkable against a
/// second, wrong handle.
const REVIEW_BUF: BufferHandle = BufferHandle(7);

/// The `b:changedtick` nvim reports for `REVIEW_BUF` when it resolves.
const REVIEW_TICK: u64 = 4;

/// The reviewed file's path, in this platform's own shape: an agent read of
/// it is refused unless the path is absolute, and a POSIX-rooted literal is
/// not absolute on windows.
#[cfg(unix)]
const REVIEW_FILE: &str = "/tmp/review.rs";
#[cfg(not(unix))]
const REVIEW_FILE: &str = r"C:\tmp\review.rs";

const REVIEW_OLD: &str = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\neta\ntheta\n";
const REVIEW_NEW: &str = "alpha\nBETA\ngamma\ndelta\nepsilon\nzeta\nETA\ntheta\n";

/// Opens a two-hunk review through the same path a real proposal takes --
/// the AI event, then nvim's resolve reply -- so every assertion below
/// starts from a review that was bound, never one assembled by hand.
fn live_review_model() -> Model {
    let mut m = entered_ai_panel_model();
    open_review(&mut m);
    assert!(
        !m.ai_panel().focused,
        "the review is decided in the buffer, so the panel gives the \
         keyboard back to it"
    );
    m
}

/// Drives one proposal through to a bound, decorated review on `m`.
fn open_review(m: &mut Model) {
    let effects = update(
        m,
        Msg::Ai(crate::native::ai_event::AiEvent::DiffProposed {
            request_id: 1,
            path: std::path::PathBuf::from(REVIEW_FILE),
            old_text: Some(REVIEW_OLD.to_string()),
            new_text: REVIEW_NEW.to_string(),
        }),
    );
    let generation = match rpc_calls(&effects).as_slice() {
        [RpcCall::LoadHidden { path, generation }] => {
            assert_eq!(path, REVIEW_FILE);
            *generation
        }
        other => panic!("expected one LoadHidden, got {other:?}"),
    };
    let effects = update(
        m,
        Msg::HiddenBufferLoaded {
            generation,
            buf: Some(REVIEW_BUF),
            created: true,
            changedtick: REVIEW_TICK,
        },
    );
    assert!(
        matches!(
            rpc_calls(&effects).as_slice(),
            [
                RpcCall::BufAttach {
                    buf: REVIEW_BUF,
                    generation: g
                },
                RpcCall::ReviewShow { focus: true, .. }
            ] if *g == generation
        ),
        "a resolved path subscribes before any hunk can be trusted to \
         rebase, then the review comes to the user in the file itself: \
         {effects:?}"
    );
    assert_eq!(m.ai_panel().pending_diff.as_ref().unwrap().hunks.len(), 2);
}

/// Whether any effect here would put bytes in a buffer -- the one thing a
/// refused decision must never do.
fn wrote_anything(effects: &[Effect]) -> bool {
    rpc_calls(effects)
        .iter()
        .any(|call| matches!(call, RpcCall::BufSetText { .. }))
}

/// One of the review's verbs as it arrives: from the buffer-local
/// mapping `RpcCall::ReviewShow` installs, or from `:View review <verb>`.
/// No review vocabulary reaches `update()` as a key any more.
fn review_msg(verb: &str) -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "review".to_string(),
        verb: verb.to_string(),
    }
}

/// `Effect` carries no `PartialEq`, so assertions name the calls rather
/// than the effects that carry them.
fn rpc_calls(effects: &[Effect]) -> Vec<RpcCall> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(call) => Some(call.clone()),
            _ => None,
        })
        .collect()
}

fn review_generation(m: &Model) -> u64 {
    m.ai_panel().pending_diff.as_ref().unwrap().generation
}

/// One edit inside the first hunk's anchor, as nvim reports it: the old
/// row range is half-open and `linedata` is what now stands there.
fn buf_text_changed(m: &Model, firstline: u64, lastline: u64, linedata: &[&str]) -> Msg {
    Msg::BufTextChanged {
        buf: REVIEW_BUF,
        generation: review_generation(m),
        firstline,
        lastline,
        linedata: linedata.iter().map(|s| (*s).to_string()).collect(),
        changedtick: REVIEW_TICK + 1,
        desynced: false,
    }
}

/// The whole accept path from the key the user presses: one
/// `BufSetText` per accepted hunk, the first un-joined and the second
/// joined onto it so the pair undoes as the one review it was.
#[test]
fn accepting_through_the_key_path_writes_the_hunk_and_joins_the_next() {
    let mut m = live_review_model();

    let effects = update(&mut m, review_msg("accept"));
    match rpc_calls(&effects).as_slice() {
        [RpcCall::BufSetText {
            buf,
            edits,
            undojoin,
            expected_changedtick,
            ..
        }, RpcCall::ReviewShow { focus: false, .. }] => {
            assert_eq!(
                *expected_changedtick,
                Some(REVIEW_TICK),
                "the write names the buffer version its rows were computed \
                 against, so nvim refuses it if the buffer moved"
            );
            assert_eq!(*buf, REVIEW_BUF);
            assert!(
                !undojoin,
                "the first write of a review has nothing to join onto"
            );
            assert_eq!(edits.len(), 1);
            assert_eq!(edits[0].lines, vec!["BETA".to_string(), String::new()]);
        }
        other => {
            panic!("expected the write and the repaint that follows it, got {other:?}")
        }
    }
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().cursor,
        1,
        "the cursor follows the work onto the next undecided hunk"
    );

    let effects = update(&mut m, review_msg("accept"));
    match rpc_calls(&effects).as_slice() {
        [RpcCall::BufSetText { undojoin, .. }, RpcCall::ReviewClear { .. }, RpcCall::BufDetach { buf }, RpcCall::ReleaseHidden { path }] =>
        {
            assert!(
                undojoin,
                "the second hunk joins the first so one undo retracts the review"
            );
            assert_eq!(*buf, REVIEW_BUF);
            assert_eq!(path, REVIEW_FILE);
        }
        other => {
            panic!(
                "expected the last write, the detach, and the hidden-buffer \
                 release that end the review, got {other:?}"
            )
        }
    }
    assert!(
        m.ai_panel().pending_diff.is_none(),
        "a review with nothing left to decide ends itself rather than \
         going on being told about every keystroke in the buffer"
    );
}

/// An agent filesystem read of the very path a review already holds open
/// takes and gives back exactly one hold of its own, and leaves the review
/// untouched: same counter, different generations, so neither ever folds
/// the other's resolve. The review's own accept still works afterwards --
/// which it could not if the read's release had brought the shared buffer's
/// count to zero and deleted it.
#[test]
fn an_agent_read_of_a_reviewed_path_neither_folds_nor_ends_the_review() {
    let mut m = live_review_model();
    let review = review_generation(&m);

    let started = update(
        &mut m,
        Msg::Ai(crate::native::ai_event::AiEvent::FsReadRequested {
            request_id: 44,
            path: std::path::PathBuf::from(REVIEW_FILE),
            line: None,
            limit: None,
        }),
    );
    let calls = rpc_calls(&started);
    let [RpcCall::LoadHidden { path, generation }] = calls.as_slice() else {
        panic!("expected the read's own resolve, got {started:?}")
    };
    assert_eq!(path, REVIEW_FILE);
    assert_ne!(
        *generation, review,
        "a second holder of one path must resolve under its own tag"
    );
    let generation = *generation;

    let resolved = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation,
            buf: Some(REVIEW_BUF),
            created: false,
            changedtick: REVIEW_TICK,
        },
    );
    assert!(
        matches!(
            rpc_calls(&resolved).as_slice(),
            [RpcCall::AiFsRead { request_id: 44, .. }]
        ),
        "the read's resolve must be folded by the read, got {resolved:?}"
    );
    assert_eq!(
        review_generation(&m),
        review,
        "the review's own binding is untouched by a read passing through"
    );

    let answered = update(
        &mut m,
        Msg::AiFsReadReply {
            request_id: 44,
            result: Ok(REVIEW_OLD.to_string()),
        },
    );
    assert_eq!(
        rpc_calls(&answered),
        vec![RpcCall::ReleaseHidden {
            path: REVIEW_FILE.to_string()
        }],
        "one hold taken, one hold given back"
    );

    let accepted = update(&mut m, review_msg("accept"));
    assert!(
        matches!(
            rpc_calls(&accepted).as_slice(),
            [RpcCall::BufSetText { .. }, RpcCall::ReviewShow { .. }]
        ),
        "the review's hunks must still be resolvable, got {accepted:?}"
    );
}

/// Accept-all's one write orders its edits bottom of the buffer first.
/// Every edit was computed against the same pre-accept buffer, so a
/// top-down order would have the first shift the rows the second names.
#[test]
fn accept_all_through_the_key_path_writes_bottom_of_buffer_first() {
    let mut m = live_review_model();

    let effects = update(&mut m, review_msg("accept_all"));

    let calls = rpc_calls(&effects);
    assert_eq!(
        calls.last(),
        Some(&RpcCall::ReleaseHidden {
            path: REVIEW_FILE.to_string()
        }),
        "accepting the last hunk ends the review: {calls:?}"
    );
    let [RpcCall::BufSetText { edits, .. }, RpcCall::ReviewClear { .. }, RpcCall::BufDetach { .. }, RpcCall::ReleaseHidden { .. }] =
        calls.as_slice()
    else {
        panic!(
            "expected one batched write, the undecoration, the detach and \
             the hidden-buffer release, got {calls:?}"
        )
    };
    let rows: Vec<u32> = edits.iter().map(|edit| edit.start_row).collect();
    assert_eq!(rows.len(), 2);
    assert!(
        rows[0] > rows[1],
        "accept-all applied top-down: {rows:?} -- each write would shift the rows the next one names"
    );
}

/// Rejecting is terminal and writes nothing: the buffer never learns the
/// hunk existed.
#[test]
fn rejecting_through_the_key_path_writes_nothing_and_closes_the_review() {
    let mut m = live_review_model();

    let effects = update(&mut m, review_msg("reject"));
    assert!(
        matches!(
            rpc_calls(&effects).as_slice(),
            [RpcCall::ReviewShow { focus: false, .. }]
        ),
        "a rejection is a decision not to write -- the buffer only stops \
         offering the hunk: {effects:?}"
    );
    let effects = update(&mut m, review_msg("reject"));
    assert_eq!(
        rpc_calls(&effects),
        vec![
            RpcCall::ReviewClear { buf: REVIEW_BUF },
            RpcCall::BufDetach { buf: REVIEW_BUF },
            RpcCall::ReleaseHidden {
                path: REVIEW_FILE.to_string()
            }
        ],
        "rejecting the last hunk writes nothing and ends the review"
    );
    assert!(m.ai_panel().pending_diff.is_none());
}

/// The modal's worst habit, gone: an open review claims no key of the
/// user's. Typing goes to the buffer they are reading the diff in, exactly
/// as it does with no review open, and the Stale machinery is what
/// answers for the edit -- which is the whole reason the review's own
/// keys had to leave the single-letter space.
#[test]
fn an_open_review_claims_none_of_the_users_keys() {
    let mut m = live_review_model();

    let effects = update(&mut m, key("z"));

    assert_eq!(
        rpc_calls(&effects),
        vec![RpcCall::Input {
            notation: "z".to_string()
        }],
        "a reviewed buffer is still an ordinary editable buffer: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_diff.is_some(),
        "and typing decides nothing"
    );
}

/// The panel's own composer is reachable again while a review is open --
/// the review is in the file, not in front of the conversation -- so a
/// reader can go on talking to the agent about the diff they are looking
/// at.
#[test]
fn the_composer_takes_text_again_while_a_review_is_open() {
    let mut m = live_review_model();
    m.ai_panel_mut().focused = true;

    let effects = update(&mut m, key("z"));

    assert!(
        rpc_calls(&effects).is_empty(),
        "an entered panel still keeps its keys off the engine: {effects:?}"
    );
    assert_eq!(m.ai_panel().input(), "z");
}

/// Hunk-jump is the review's primary navigation and it skips what is
/// already decided -- there is nothing left to do on a rejected hunk.
#[test]
fn hunk_jump_keys_wrap_and_skip_decided_hunks() {
    let mut m = live_review_model();

    let _ = update(&mut m, review_msg("next"));
    assert_eq!(m.ai_panel().pending_diff.as_ref().unwrap().cursor, 1);
    let _ = update(&mut m, review_msg("next"));
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().cursor,
        0,
        "next from the last open hunk wraps"
    );
    let _ = update(&mut m, review_msg("prev"));
    assert_eq!(m.ai_panel().pending_diff.as_ref().unwrap().cursor, 1);

    let _ = update(&mut m, review_msg("reject"));
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().cursor,
        0,
        "deciding the hunk under the cursor moves off it"
    );
    let _ = update(&mut m, review_msg("next"));
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().cursor,
        0,
        "the only remaining open hunk is the one already under the cursor"
    );
}

/// The mandatory disconfirm: a hunk the user's own edit made stale cannot
/// be force-applied through the dispatch path itself. An "accept anyway"
/// affordance added later has to change `DiffReviewState::accept` and this
/// test rather than route around the refusal.
#[test]
fn accepting_a_stale_hunk_through_the_key_path_is_refused_and_says_why() {
    let mut m = live_review_model();
    let change = buf_text_changed(&m, 1, 2, &["beta typed over"]);
    let _ = update(&mut m, change);
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().hunks[0].status,
        crate::native::diff::HunkStatus::Stale
    );

    let effects = update(&mut m, review_msg("accept"));

    assert!(
        !rpc_calls(&effects)
            .iter()
            .any(|call| matches!(call, RpcCall::BufSetText { .. })),
        "a stale hunk's rows no longer name what it was computed against: {effects:?}"
    );
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().hunks[0].status,
        crate::native::diff::HunkStatus::Stale,
        "the refused accept left the hunk exactly as it was"
    );
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("Re-diff")),
        "the refusal names the way forward: {texts:?}"
    );

    let _ = update(&mut m, review_msg("rediff"));
    let effects = update(&mut m, review_msg("accept"));
    assert_eq!(
        rpc_calls(&effects)
            .iter()
            .filter(|call| matches!(call, RpcCall::BufSetText { .. }))
            .count(),
        1,
        "a re-diffed hunk accepts again: {effects:?}"
    );
}

/// Stales the review's first hunk with an edit inside its anchor, then
/// takes the anchor itself with a second edit that swallows the context row
/// above it. The state the repaint gate has to notice without a status
/// changing: `Stale` before and `Stale` after, but the re-diff the header
/// was offering is gone for good.
fn stale_then_unanchor_the_first_hunk(m: &mut Model) -> Vec<Effect> {
    let change = buf_text_changed(m, 1, 2, &["beta typed over"]);
    let _ = update(m, change);
    let review = m.ai_panel().pending_diff.as_ref().unwrap();
    assert_eq!(
        review.hunks[0].status,
        crate::native::diff::HunkStatus::Stale
    );
    assert!(
        review.hunks[0].anchor_intact,
        "the first edit leaves the hunk re-diffable, which is the whole premise"
    );
    let change = buf_text_changed(m, 0, 2, &["merged"]);
    update(m, change)
}

/// The gate must not swallow the fold that takes a stale hunk's anchor: the
/// header on screen is still offering `<leader>hR`, and `re_diff` refuses
/// that hunk from here on. A key the code offers and nothing answers is
/// worse than no key at all.
#[test]
fn a_second_edit_that_takes_a_stale_hunks_anchor_repaints_without_the_re_diff_key() {
    let mut m = live_review_model();

    let effects = stale_then_unanchor_the_first_hunk(&mut m);

    assert!(
        !m.ai_panel().pending_diff.as_ref().unwrap().hunks[0].anchor_intact,
        "the second edit took the context a re-diff would narrow against"
    );
    let header = match rpc_calls(&effects).as_slice() {
        [RpcCall::ReviewShow { marks, focus, .. }] => {
            assert!(
                !focus,
                "a fold repaints under the reader, it does not move them"
            );
            marks[0].header.join("\n")
        }
        other => panic!("the fold that unanchors a hunk must redraw it, got {other:?}"),
    };
    assert!(
        !header.contains("<leader>hR"),
        "the header cannot go on offering a re-diff the review refuses: {header}"
    );
    assert!(
        header.contains("<leader>hx reject"),
        "what is still on offer has to stay on offer: {header}"
    );
}

/// The refusal is the answer. A verb reached for through a key that was on
/// screen, answered with an identical repaint and nothing else, reads as a
/// dropped keystroke.
#[test]
fn a_re_diff_the_review_refuses_says_why_rather_than_repainting_in_silence() {
    let mut m = live_review_model();
    let _ = stale_then_unanchor_the_first_hunk(&mut m);

    let _ = update(&mut m, review_msg("rediff"));

    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("anchor")),
        "a refused re-diff names what took the hunk's anchor: {texts:?}"
    );
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().hunks[0].status,
        crate::native::diff::HunkStatus::Stale,
        "the refused re-diff left the hunk exactly as it was"
    );
}

/// An accept-all over a review with nothing fresh left writes nothing, and
/// nothing is exactly what the screen would show without a notice.
#[test]
fn an_accept_all_with_no_fresh_hunk_left_says_why_it_wrote_nothing() {
    let mut m = live_review_model();
    let change = buf_text_changed(&m, 1, 2, &["beta typed over"]);
    let _ = update(&mut m, change);
    let change = buf_text_changed(&m, 6, 7, &["eta typed over"]);
    let _ = update(&mut m, change);
    assert!(
        m.ai_panel()
            .pending_diff
            .as_ref()
            .unwrap()
            .hunks
            .iter()
            .all(|hunk| hunk.status == crate::native::diff::HunkStatus::Stale),
        "the premise: both hunks moved under the review"
    );

    let effects = update(&mut m, review_msg("accept_all"));

    assert!(!wrote_anything(&effects), "{effects:?}");
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("fresh")),
        "an accept-all that wrote nothing says why: {texts:?}"
    );
}

/// `:View review <Tab>` offers these verbs, so every one of them has to be
/// a verb the dispatch answers -- a completed word that does nothing is a
/// worse answer than no completion at all. The two lists are compared in
/// both directions: an unlisted verb is undiscoverable, a listed one that
/// nothing answers is a lie.
#[test]
fn every_review_verb_the_command_completes_is_one_the_review_answers() {
    let listed: Vec<&str> = crate::native::mappings::command_only_forms()
        .iter()
        .filter(|form| form.feature == "review")
        .map(|form| form.verb)
        .collect();
    assert_eq!(
        listed,
        super::review::VERBS.to_vec(),
        "the completion table and the dispatch name the same verbs"
    );
    for verb in listed {
        let mut m = live_review_model();
        m.dirty = false;
        let _ = update(&mut m, review_msg(verb));
        assert!(
            m.dirty,
            ":View review {verb} completes but the review does not answer it"
        );
    }
}

/// A desynced event means events were dropped before it, so no incremental
/// state survives it: every open hunk goes stale, and the review itself is
/// no longer writable -- a re-diff would narrow against a guess.
#[test]
fn a_desynced_change_retires_the_whole_review_not_just_its_hunks() {
    let mut m = live_review_model();
    let generation = review_generation(&m);

    let _ = update(
        &mut m,
        Msg::BufTextChanged {
            buf: REVIEW_BUF,
            generation,
            firstline: 0,
            lastline: 0,
            linedata: Vec::new(),
            changedtick: 9,
            desynced: true,
        },
    );

    let review = m.ai_panel().pending_diff.as_ref().unwrap();
    assert_eq!(review.sync, ReviewSync::Desynced);
    assert!(
        review
            .hunks
            .iter()
            .all(|h| h.status == crate::native::diff::HunkStatus::Stale),
        "an incrementally rebased hunk after a dropped event is a wrong hunk"
    );

    let effects = update(&mut m, review_msg("accept"));
    assert!(!wrote_anything(&effects));
    let effects = update(&mut m, review_msg("accept_all"));
    assert!(
        !wrote_anything(&effects),
        "accept-all is not a way around the desync refusal: {effects:?}"
    );
    // re-diff is refused rather than narrowing against a guess
    let _ = update(&mut m, review_msg("rediff"));
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().hunks[0].status,
        crate::native::diff::HunkStatus::Stale,
        "re-diff on a desynced review changed nothing"
    );
}

/// A detach nvim initiated ends every future rebase, so the review says so
/// visibly instead of continuing to offer accepts it can no longer honour.
#[test]
fn a_detached_subscription_stales_every_hunk_and_refuses_accepts() {
    let mut m = live_review_model();
    let generation = review_generation(&m);

    let _ = update(
        &mut m,
        Msg::BufDetached {
            buf: REVIEW_BUF,
            generation,
        },
    );

    let review = m.ai_panel().pending_diff.as_ref().unwrap();
    assert_eq!(review.sync, ReviewSync::Detached);
    assert!(review.sync.notice().is_some(), "the state is on screen");
    assert!(review
        .hunks
        .iter()
        .all(|h| h.status == crate::native::diff::HunkStatus::Stale));

    let effects = update(&mut m, review_msg("accept"));
    assert!(!wrote_anything(&effects));
}

/// A change event for another buffer, or from a superseded review, is not
/// this review's -- folding it in would rebase against edits that never
/// touched the file under review.
#[test]
fn change_events_from_another_buffer_or_generation_are_ignored() {
    let mut m = live_review_model();
    let generation = review_generation(&m);

    let _ = update(
        &mut m,
        Msg::BufTextChanged {
            buf: BufferHandle(99),
            generation,
            firstline: 1,
            lastline: 2,
            linedata: vec!["elsewhere".to_string()],
            changedtick: 3,
            desynced: false,
        },
    );
    let _ = update(
        &mut m,
        Msg::BufTextChanged {
            buf: REVIEW_BUF,
            generation: generation + 1,
            firstline: 1,
            lastline: 2,
            linedata: vec!["stale reply".to_string()],
            changedtick: 4,
            desynced: false,
        },
    );

    assert!(
        m.ai_panel()
            .pending_diff
            .as_ref()
            .unwrap()
            .hunks
            .iter()
            .all(|h| h.status == crate::native::diff::HunkStatus::Fresh),
        "a foreign event rebased hunks it has no bearing on"
    );
}

/// Closing the review ends the subscription it opened. Leaving it attached
/// would keep nvim reporting every keystroke in that buffer forever.
#[test]
fn closing_the_review_detaches_the_buffer_it_attached() {
    let mut m = live_review_model();

    let effects = update(&mut m, review_msg("leave"));

    assert_eq!(
        rpc_calls(&effects),
        vec![
            RpcCall::ReviewClear { buf: REVIEW_BUF },
            RpcCall::BufDetach { buf: REVIEW_BUF },
            RpcCall::ReleaseHidden {
                path: REVIEW_FILE.to_string(),
            },
        ]
    );
    assert!(m.ai_panel().pending_diff.is_none());
}

/// A path nvim cannot resolve leaves the review visibly unbindable rather
/// than silently offering accepts with no buffer behind them.
#[test]
fn an_unresolvable_path_leaves_the_review_unbindable() {
    let mut m = entered_ai_panel_model();
    let effects = update(
        &mut m,
        Msg::Ai(crate::native::ai_event::AiEvent::DiffProposed {
            request_id: 1,
            path: std::path::PathBuf::from("/tmp/nope.rs"),
            old_text: Some(REVIEW_OLD.to_string()),
            new_text: REVIEW_NEW.to_string(),
        }),
    );
    let generation = match rpc_calls(&effects).as_slice() {
        [RpcCall::LoadHidden { generation, .. }] => *generation,
        other => panic!("expected one LoadHidden, got {other:?}"),
    };

    let effects = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation,
            buf: None,
            created: false,
            changedtick: 0,
        },
    );

    assert_eq!(
        rpc_calls(&effects),
        vec![RpcCall::ReleaseHidden {
            path: "/tmp/nope.rs".to_string()
        }],
        "nothing to attach to and nothing to draw in -- only the hold this \
         review's own bind took is given back: {effects:?}"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Ai(AiCommand::DiscardProposal { request_id: 1 }))),
        "a proposal that could never be shown is not one the session may \
         deduplicate a later restatement against: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_diff.is_none(),
        "a review with nowhere to draw and nothing to write is not a \
         decision the user can be left holding"
    );
    let said = m
        .ai_panel()
        .transcript
        .iter()
        .any(|entry| entry.text.contains("/tmp/nope.rs"));
    assert!(said, "the one case inline review cannot serve says so");
}

/// One `AiEvent::DiffProposed`, as the driver raises it.
fn diff_proposed(request_id: u64, path: &str, old: Option<&str>, new: &str) -> Msg {
    Msg::Ai(crate::native::ai_event::AiEvent::DiffProposed {
        request_id,
        path: std::path::PathBuf::from(path),
        old_text: old.map(ToString::to_string),
        new_text: new.to_string(),
    })
}

/// A proposal whose "after" is what the file already holds opens nothing
/// and attaches nothing -- and says so, because the agent believes it
/// changed the file and a review that never appeared would otherwise look
/// like a lost proposal.
#[test]
fn a_proposal_that_changes_nothing_is_announced_and_opens_no_review() {
    let mut m = entered_ai_panel_model();

    let effects = update(
        &mut m,
        diff_proposed(1, "/tmp/same.rs", Some(REVIEW_OLD), REVIEW_OLD),
    );

    assert!(
        rpc_calls(&effects).is_empty(),
        "nothing to resolve or attach: {effects:?}"
    );
    assert!(m.ai_panel().pending_diff.is_none());
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("no change")),
        "the proposal must be announced, not dropped in silence: {texts:?}"
    );
}

/// The trailing-newline case reaches the same place: nvim's buffer has no
/// end-of-file newline in it, so there is no edit that would apply this
/// and no review to open (see `hunk::diff`'s own doc).
#[test]
fn a_trailing_newline_only_proposal_opens_no_review() {
    let mut m = entered_ai_panel_model();

    let effects = update(
        &mut m,
        diff_proposed(1, "/tmp/eol.rs", Some("a\nb\n"), "a\nb"),
    );

    assert!(rpc_calls(&effects).is_empty(), "{effects:?}");
    assert!(m.ai_panel().pending_diff.is_none());
}

/// A proposal arriving while a review is open never replaces it: it parks
/// in the queued slot, binds nothing yet, and says so. Removing that guard
/// is exactly what this fails under -- the second proposal would take over
/// the panel while the user was part way through deciding the first.
#[test]
fn a_second_proposal_queues_behind_the_open_review_instead_of_replacing_it() {
    let mut m = live_review_model();
    let first_path = m.ai_panel().pending_diff.as_ref().unwrap().path.clone();

    let effects = update(
        &mut m,
        diff_proposed(2, "/tmp/second.rs", Some("x\n"), "y\n"),
    );

    assert!(
        rpc_calls(&effects).is_empty(),
        "a queued proposal binds nothing until its turn: {effects:?}"
    );
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().path,
        first_path,
        "the open review was replaced out from under the user"
    );
    assert_eq!(
        m.ai_panel()
            .pending_diff_next
            .as_ref()
            .map(|queued| queued.path.clone()),
        Some(std::path::PathBuf::from("/tmp/second.rs"))
    );
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("queued")),
        "the user is told a proposal is waiting: {texts:?}"
    );
}

/// The queued proposal is not an announcement the user never hears of
/// again: it opens -- resolve and all -- the moment the review in front of
/// it ends.
#[test]
fn the_queued_proposal_opens_when_the_review_in_front_of_it_closes() {
    let mut m = live_review_model();
    let _ = update(
        &mut m,
        diff_proposed(2, "/tmp/second.rs", Some("x\n"), "y\n"),
    );

    let effects = update(&mut m, review_msg("leave"));

    let calls = rpc_calls(&effects);
    assert!(
        calls.contains(&RpcCall::BufDetach { buf: REVIEW_BUF }),
        "the closed review still ends its own subscription: {calls:?}"
    );
    assert!(
        calls.iter().any(|call| matches!(
            call,
            RpcCall::LoadHidden { path, .. } if path == "/tmp/second.rs"
        )),
        "the queued proposal opens on close: {calls:?}"
    );
    assert_eq!(
        m.ai_panel().pending_diff.as_ref().unwrap().path,
        std::path::PathBuf::from("/tmp/second.rs")
    );
    assert!(m.ai_panel().pending_diff_next.is_none());
}

/// The promoted proposal says so in the transcript and takes the user to
/// its own file: the review they were reading has just vanished out of the
/// buffer in front of them, and a cursor that lands in a different file
/// with nothing said reads as view having moved them for no reason.
#[test]
fn the_promoted_proposal_announces_itself_and_focuses_its_own_buffer() {
    let mut m = live_review_model();
    let _ = update(
        &mut m,
        diff_proposed(2, "/tmp/second.rs", Some("x\n"), "y\n"),
    );

    let effects = update(&mut m, review_msg("leave"));

    let rows = panel_transcript_texts(&m);
    assert!(
        rows.iter()
            .any(|line| line.contains("now reviewing") && line.contains("second.rs")),
        "the promotion is announced: {rows:?}"
    );
    let generation = match rpc_calls(&effects).into_iter().find_map(|call| match call {
        RpcCall::LoadHidden { path, generation } if path == "/tmp/second.rs" => Some(generation),
        _ => None,
    }) {
        Some(generation) => generation,
        None => panic!("the queued proposal never bound: {effects:?}"),
    };

    let effects = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation,
            buf: Some(BufferHandle(9)),
            created: true,
            changedtick: 1,
        },
    );

    assert!(
        matches!(
            rpc_calls(&effects).as_slice(),
            [
                RpcCall::BufAttach {
                    buf: BufferHandle(9),
                    ..
                },
                RpcCall::ReviewShow {
                    buf: BufferHandle(9),
                    focus: true,
                    ..
                }
            ]
        ),
        "the promoted review comes to the user in its own file: {effects:?}"
    );
}

/// A jump moves the user and nothing else: no write, no teardown, and a
/// show that carries the focus the gesture asked for.
#[test]
fn a_hunk_jump_only_redraws_the_review_with_the_cursor_on_the_next_hunk() {
    let mut m = live_review_model();

    let effects = update(&mut m, review_msg("next"));

    let calls = rpc_calls(&effects);
    let [RpcCall::ReviewShow {
        buf,
        cursor_row,
        focus,
        ..
    }] = calls.as_slice()
    else {
        panic!("a jump draws the review and does nothing else: {calls:?}")
    };
    assert_eq!(*buf, REVIEW_BUF);
    assert!(*focus, "a jump is the user asking to be taken there");
    assert_eq!(
        *cursor_row, 6,
        "the second hunk of the fixture starts on row 6"
    );
    assert_eq!(m.ai_panel().pending_diff.as_ref().unwrap().cursor, 1);
}

/// Declining the lot is one gesture, not a decision per hunk: it writes
/// nothing, ends the review, and leaves its own line behind.
#[test]
fn rejecting_them_all_writes_nothing_and_ends_the_review_in_one_verb() {
    let mut m = live_review_model();

    let effects = update(&mut m, review_msg("reject_all"));

    assert_eq!(
        rpc_calls(&effects),
        vec![
            RpcCall::ReviewClear { buf: REVIEW_BUF },
            RpcCall::BufDetach { buf: REVIEW_BUF },
            RpcCall::ReleaseHidden {
                path: REVIEW_FILE.to_string()
            }
        ],
        "every hunk declined at once still writes nothing: {effects:?}"
    );
    assert!(m.ai_panel().pending_diff.is_none());
    let rows = panel_transcript_texts(&m);
    assert!(
        rows.iter()
            .any(|line| line.contains("accepted 0 and rejected 2 hunks")),
        "the outcome is recorded in the transcript: {rows:?}"
    );
}

/// A verb the review does not know says so and changes nothing about the
/// review -- no status, no cursor, no hunk. `:View review <Tab>` offers
/// these words, so a typo in one of them is a user asking for something
/// view advertised, and silence would read as a dropped command. The notice
/// is only an answer if it reaches the screen, which is what the repaint
/// this schedules is for.
#[test]
fn a_verb_the_review_does_not_know_says_so_and_changes_nothing() {
    let mut m = live_review_model();
    m.dirty = false;
    let before = m.ai_panel().pending_diff.as_ref().unwrap().clone();

    let _ = update(&mut m, review_msg("obliterate"));

    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("no such verb")),
        "an unknown verb is answered rather than swallowed: {texts:?}"
    );
    assert!(
        m.dirty,
        "the notice is scheduled to be painted, not just filed"
    );
    let after = m.ai_panel().pending_diff.as_ref().unwrap();
    assert_eq!(after.cursor, before.cursor);
    assert_eq!(
        after
            .hunks
            .iter()
            .map(|hunk| hunk.status)
            .collect::<Vec<_>>(),
        before
            .hunks
            .iter()
            .map(|hunk| hunk.status)
            .collect::<Vec<_>>()
    );
}

/// A word no verb spells is answered whether or not anything is under
/// review: the command completes the same eight words either way, so the
/// answer to a typo cannot depend on state the user cannot see.
#[test]
fn an_unknown_verb_is_answered_even_with_nothing_under_review() {
    let mut m = entered_ai_panel_model();
    assert!(m.ai_panel().pending_diff.is_none(), "the premise");

    let _ = update(&mut m, review_msg("obliterate"));

    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("no such verb")),
        "{texts:?}"
    );
}

/// The review lives in the buffer, so closing the panel takes away the
/// summary row and nothing else: the decoration is still drawn, the keys
/// are still installed on the file, and every verb still answers.
#[test]
fn a_review_with_the_panel_closed_is_still_drawn_and_still_decided() {
    let mut m = entered_ai_panel_model();
    assert!(m.close_ai_panel(), "the premise: the panel was open");
    assert!(!m.ai_panel_overlay_open());

    open_review(&mut m);
    assert!(
        !m.ai_panel_overlay_open(),
        "a proposal decorates the file rather than raising the panel"
    );

    let effects = update(&mut m, review_msg("accept"));

    assert!(
        matches!(
            rpc_calls(&effects).as_slice(),
            [
                RpcCall::BufSetText { .. },
                RpcCall::ReviewShow { focus: false, .. }
            ]
        ),
        "a closed panel neither swallows the verb nor stops the repaint: {effects:?}"
    );
    assert!(!m.ai_panel_overlay_open(), "and it stays closed");
}

/// A review the user abandoned with decisions still owed is forgotten at
/// the session too, so the agent restating the same diff later reaches
/// them again instead of being deduplicated against a proposal they
/// dismissed.
#[test]
fn closing_a_review_with_hunks_left_discards_the_proposal_at_the_session() {
    let mut m = live_review_model();
    let request_id = m.ai_panel().pending_diff.as_ref().unwrap().request_id;

    let effects = update(&mut m, review_msg("leave"));

    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Ai(AiCommand::DiscardProposal { request_id: id }) if *id == request_id
        )),
        "expected the proposal discarded at the driver, got {effects:?}"
    );
    let rows = panel_transcript_texts_at(&m, 120);
    assert!(
        rows.iter()
            .any(|line| line.contains("discarded the proposal")
                && line.contains("2 hunks were left undecided")),
        "the abandoned review says so in the transcript rather than \
         vanishing: {rows:?}"
    );
}

/// A review whose every hunk was decided is not discarded: the user saw it
/// and answered it, so the session is right to remember it.
#[test]
fn a_fully_decided_review_is_not_discarded_at_the_session() {
    let mut m = live_review_model();
    let _ = update(&mut m, review_msg("reject"));
    let effects = update(&mut m, review_msg("reject"));

    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Ai(AiCommand::DiscardProposal { .. }))),
        "a decided review must stay deduplicated: {effects:?}"
    );
}

/// Both slots full is the one case a proposal is dropped -- and it is
/// dropped at the driver too, so a restatement can raise it again.
#[test]
fn a_third_proposal_is_announced_and_discarded_at_the_session() {
    let mut m = live_review_model();
    let _ = update(
        &mut m,
        diff_proposed(2, "/tmp/second.rs", Some("x\n"), "y\n"),
    );

    let effects = update(
        &mut m,
        diff_proposed(3, "/tmp/third.rs", Some("p\n"), "q\n"),
    );

    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Ai(AiCommand::DiscardProposal { request_id: 3 })
        )),
        "a dropped proposal must stop being deduplicated: {effects:?}"
    );
    assert_eq!(
        m.ai_panel()
            .pending_diff_next
            .as_ref()
            .map(|queued| queued.path.clone()),
        Some(std::path::PathBuf::from("/tmp/second.rs")),
        "the queued proposal is not replaced by the dropped one"
    );
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("dropped")),
        "{texts:?}"
    );
}

/// A proposal still waiting its turn when the session dies goes with the
/// session: it was never read, and opening it later would put the user in
/// front of a decision made for an agent that crashed part way through its
/// own work. It is dropped at the driver too, so a recovered session
/// restating the same diff reaches them again.
#[test]
fn a_queued_proposal_is_discarded_when_the_session_crashes() {
    let mut m = live_review_model();
    let _ = update(
        &mut m,
        diff_proposed(2, "/tmp/second.rs", Some("x\n"), "y\n"),
    );

    let effects = update(
        &mut m,
        Msg::Ai(crate::native::ai_event::AiEvent::SessionCrashed {
            message: "agent exited".to_string(),
        }),
    );

    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Ai(AiCommand::DiscardProposal { request_id: 2 })
        )),
        "the queued proposal must stop being deduplicated: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_diff_next.is_none(),
        "the queued proposal must not outlive the session that made it"
    );
    assert!(
        m.ai_panel().pending_diff.is_some(),
        "the review already on screen is the user's to finish -- every accept \
         it can honour is written to nvim, which needs no session"
    );
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("/tmp/second.rs")),
        "a dropped proposal is never dropped in silence: {texts:?}"
    );
}

/// A turn ending is not a session ending, and a queued proposal is not a
/// permission prompt: nothing on the wire is waiting to answer it, and the
/// accepts it offers are written to nvim. An agent that edits two files in
/// one turn queues its second proposal in exactly this slot, so clearing it
/// here would take the diff back before the user could look at it.
#[test]
fn a_queued_proposal_survives_the_turn_that_proposed_it_ending() {
    let mut m = live_review_model();
    let _ = update(
        &mut m,
        diff_proposed(2, "/tmp/second.rs", Some("x\n"), "y\n"),
    );

    let effects = update(
        &mut m,
        Msg::Ai(crate::native::ai_event::AiEvent::TurnEnded {
            stop_reason: crate::native::ai_event::StopReason::EndTurn,
        }),
    );

    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Ai(AiCommand::DiscardProposal { .. }))),
        "a queued proposal is still the user's to review: {effects:?}"
    );
    assert_eq!(
        m.ai_panel()
            .pending_diff_next
            .as_ref()
            .map(|queued| queued.path.clone()),
        Some(std::path::PathBuf::from("/tmp/second.rs")),
    );
}

/// A refused accept must not swallow the effects the same key produced. A
/// review with no hunk left to decide ends itself on any key, and the
/// notice for the refusal that key also produced used to replace that
/// detach outright -- leaving nvim reporting every keystroke in the buffer
/// to a review that no longer exists.
#[test]
fn a_refusal_notice_never_swallows_the_detach_the_same_key_produced() {
    let mut m = entered_ai_panel_model();
    // drawn from the one counter every holder draws from, so the review
    // below wears a tag nothing else in this model can also be wearing
    let generation = m.next_hidden_generation();
    m.ai_panel_mut().pending_diff = Some(crate::native::ai_panel::DiffReviewState::new(
        7,
        std::path::PathBuf::from("/tmp/empty.rs"),
        generation,
        Vec::new(),
    ));
    let _ = update(
        &mut m,
        Msg::HiddenBufferLoaded {
            generation,
            buf: Some(REVIEW_BUF),
            created: true,
            changedtick: REVIEW_TICK,
        },
    );

    let effects = update(&mut m, review_msg("accept"));

    assert_eq!(
        rpc_calls(&effects),
        vec![
            RpcCall::ReviewClear { buf: REVIEW_BUF },
            RpcCall::BufDetach { buf: REVIEW_BUF },
            RpcCall::ReleaseHidden {
                path: "/tmp/empty.rs".to_string(),
            },
        ],
        "the detach must survive the refusal notice: {effects:?}"
    );
    assert!(m.ai_panel().pending_diff.is_none());
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("not fresh")),
        "the refusal is still reported: {texts:?}"
    );
}

/// A terminal that interpolates: the tier gate is the only thing that
/// decides whether a dismissal is animated, so a test about the motion has
/// to say so rather than inherit `TermCaps::default`'s floor.
fn animating_model() -> Model {
    let mut m = started_model();
    m.caps.tier = crate::model::Tier::Full;
    // a grid tall enough for the whole stack: on a terminal whose row
    // budget is not showing the notice that leaves, nothing slides
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridResize {
            grid: 1,
            width: 80,
            height: 24,
        }]),
    );
    m
}

fn tick_waits(effects: &[Effect]) -> Vec<Duration> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::ScheduleAnimTick { after } => Some(*after),
            _ => None,
        })
        .collect()
}

/// The damage-driven contract, and the one property a free-running timer
/// would be indistinguishable from at every other angle: a stack that is
/// standing still asks for no wakeup, whatever else is happening to it.
#[test]
fn an_idle_stack_schedules_no_tick() {
    let mut m = animating_model();
    let effects = update(&mut m, Msg::Redraw(vec![echomsg("first")]));
    assert_eq!(
        tick_waits(&effects),
        Vec::<Duration>::new(),
        "a toast arriving is not a motion: {effects:?}"
    );
    assert_eq!(m.toast_motion, None);

    let effects = update(&mut m, Msg::Redraw(vec![echomsg("second")]));
    assert_eq!(
        tick_waits(&effects),
        Vec::<Duration>::new(),
        "a second toast behind the first moves nothing: {effects:?}"
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "j".into(),
        }),
    );
    assert_eq!(
        tick_waits(&effects),
        Vec::<Duration>::new(),
        "a keypress that dismissed nothing standing at the top schedules \
         nothing: {effects:?}"
    );
}

/// A replace is not a departure. nvim's progress convention overwrites the
/// newest entry in place, which stamps a fresh id and changes the top slot
/// whenever that entry was the only one standing -- a search count updating
/// itself would otherwise animate an exit on every keystroke.
#[test]
fn a_toast_replaced_in_place_is_not_an_exit() {
    let mut m = animating_model();
    let _ = update(&mut m, Msg::Redraw(vec![echomsg("1 of 9")]));
    let effects = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "echomsg".into(),
            content: vec![(0, "2 of 9".into())],
            replace_last: true,
        }]),
    );
    assert_eq!(
        tick_waits(&effects),
        Vec::<Duration>::new(),
        "a line replacing itself is not a dismissal: {effects:?}"
    );
    assert_eq!(m.toast_motion, None);
}

/// The expiry that promotes the next notice is exactly where the motion
/// starts, and the chain of wakeups it opens is bounded: one per frame, and
/// the tick after the last frame ends it rather than re-arming.
#[test]
fn a_tick_after_the_motion_ends_schedules_nothing() {
    let mut m = animating_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("first"), echomsg("second")]),
    );
    let first = m.engine.messages.entries[0].id();
    let effects = update(&mut m, Msg::ToastExpired { id: first });
    assert_eq!(
        tick_waits(&effects),
        vec![crate::native::toast::MOTION_STEP],
        "the expiry that vacates the top slot starts the motion: {effects:?}"
    );

    let mut frames = 1;
    let mut painted = 1;
    loop {
        m.dirty = false;
        let effects = update(&mut m, Msg::AnimTick);
        if tick_waits(&effects).is_empty() {
            break;
        }
        painted += usize::from(m.dirty);
        frames += 1;
        assert!(frames <= 64, "the motion never ended");
    }
    assert!(
        !m.dirty,
        "the wakeup that retires a finished motion asks for no frame: the \
         stack it would repaint is the one already on screen"
    );
    assert_eq!(
        painted,
        usize::from(crate::native::toast::MOTION_STEPS),
        "a dismissal costs the frames it is quantized into and no more"
    );
    assert_eq!(
        frames,
        usize::from(crate::native::toast::MOTION_STEPS),
        "a dismissal costs exactly the frames the motion is quantized into"
    );
    assert_eq!(m.toast_motion, None, "the motion is dropped, not parked");

    m.dirty = false;
    let effects = update(&mut m, Msg::AnimTick);
    assert_eq!(
        tick_waits(&effects),
        Vec::<Duration>::new(),
        "a tick that outlived its motion ends the chain: {effects:?}"
    );
    assert!(!m.dirty, "a stray tick paints nothing new");
}

/// Two dismissals inside one motion window are one motion and one wakeup
/// chain. Two chains ticking the single clock would advance it twice per
/// interval, so the stack would arrive in half the time the spec gives it.
#[test]
fn a_second_dismissal_mid_motion_does_not_open_a_second_chain() {
    let mut m = animating_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("first"), echomsg("second"), echomsg("third")]),
    );
    let first = m.engine.messages.entries[0].id();
    let second = m.engine.messages.entries[1].id();
    let _ = update(&mut m, Msg::ToastExpired { id: first });
    let effects = update(&mut m, Msg::ToastExpired { id: second });
    assert_eq!(
        tick_waits(&effects),
        Vec::<Duration>::new(),
        "the chain already running drives the new motion: {effects:?}"
    );

    let mut frames = 0;
    loop {
        let effects = update(&mut m, Msg::AnimTick);
        frames += 1;
        if tick_waits(&effects).is_empty() {
            break;
        }
        assert!(frames <= 64, "the motion never ended");
    }
    assert_eq!(
        frames,
        usize::from(crate::native::toast::MOTION_STEPS),
        "the restarted motion still gets its whole interval"
    );
}

/// The degrade the executor folds back when a motion's next wakeup could
/// not be armed at all: the stack settles on the state it is already in --
/// which is what a terminal below the full tier paints -- instead of
/// standing at whatever frame it had reached, with `toast_motion` left
/// `Some` and every later dismissal riding a chain that will never tick.
#[test]
fn a_wakeup_that_was_never_armed_settles_the_stack() {
    let mut m = animating_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("first"), echomsg("second")]),
    );
    let first = m.engine.messages.entries[0].id();
    let _ = update(&mut m, Msg::ToastExpired { id: first });
    m.dirty = false;

    let effects = update(&mut m, Msg::AnimDropped);
    assert_eq!(m.toast_motion, None, "the motion is retired, not parked");
    assert!(m.dirty, "settling on the final state is a frame");
    assert_eq!(
        tick_waits(&effects),
        Vec::<Duration>::new(),
        "and nothing is asked for again: {effects:?}"
    );

    let second = m.engine.messages.entries[0].id();
    let effects = update(&mut m, Msg::ToastExpired { id: second });
    assert_eq!(
        tick_waits(&effects),
        vec![crate::native::toast::MOTION_STEP],
        "a later dismissal still opens its own chain: {effects:?}"
    );
}

/// Two halves of the same moment, both at the full tier, because the tier
/// gate is the one place presentation could reach into timing: the notice
/// promoted into the vacated slot starts its own full dismissal timer while
/// the stack is still mid-slide, and what slides is the notice that just
/// left rather than the one that was leaving when the second landed.
#[test]
fn pausing_leaves_a_live_exit_motion_to_finish() {
    // motion is presentation, timing is behavior (spec 7.1, motion rule 5):
    // the pause key governs when the next notice retires, and freezing a
    // half-played slide would leave a box parked mid-flight instead
    let mut m = animating_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("first"), echomsg("second")]),
    );
    let first = m.engine.messages.entries[0].id();
    let _ = update(&mut m, Msg::ToastExpired { id: first });
    assert!(
        m.toast_motion.is_some(),
        "the dismissal must have started an exit motion to pause during"
    );

    let effects = update(&mut m, invoke_pause());
    assert!(
        m.toast_motion.is_some(),
        "pause must not cancel a motion already in flight"
    );
    assert!(
        armed_slots(&effects).is_empty(),
        "and it still arms nothing: {effects:?}"
    );

    let mut ticks = 0;
    while m.toast_motion.is_some() {
        let _ = update(&mut m, Msg::AnimTick);
        ticks += 1;
        assert!(ticks <= crate::native::toast::MOTION_STEPS + 1, "{ticks}");
    }
}

#[test]
fn a_dismissal_mid_motion_arms_the_promoted_slot_and_carries_the_newer_notice() {
    let mut m = animating_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![echomsg("first"), echomsg("second"), echomsg("third")]),
    );
    let first = m.engine.messages.entries[0].id();
    let second = m.engine.messages.entries[1].id();
    let _ = update(&mut m, Msg::ToastExpired { id: first });
    let _ = update(&mut m, Msg::AnimTick);
    let effects = update(&mut m, Msg::ToastExpired { id: second });

    assert_eq!(
        armed_slots(&effects),
        vec![m.engine.messages.entries[0].id()],
        "the promoted notice gets a whole timeout of its own, mid-motion \
         or not: motion is presentation, timing is behavior"
    );
    let motion = m.toast_motion.as_ref().expect("a motion");
    assert_eq!(
        motion
            .exiting()
            .0
            .iter()
            .map(|line| line.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect::<Vec<_>>(),
        vec!["second".to_string()],
        "the newer dismissal takes the motion over -- the box that was \
         half-way out ends where it is, and the stack under it re-seats \
         against the notice leaving now"
    );
    assert_eq!(
        motion.elapsed_steps, 0,
        "and it is given the whole interval from the start"
    );
}

/// Every route that can change `Messages::entries`, walked against the one
/// question the motion asks: did a notice the stack was actually showing
/// leave it? The routes disagree about far more than that -- one entry or
/// the whole log, a fresh id in place of an old one, entries arriving
/// rather than leaving -- and each of them reaches the motion through a
/// different arm.
///
/// The cost this pins alongside it: a route that takes several notices at
/// once animates the one that held the slot and takes the rest without a
/// frame. One stack, one motion, one clock is what the exit was specified
/// as, so a burst is one box leaving and the rest ending.
#[test]
fn only_a_notice_the_stack_was_showing_leaves_with_a_motion() {
    fn stacked() -> Model {
        let mut m = animating_model();
        let _ = update(
            &mut m,
            Msg::Redraw(vec![echomsg("first"), echomsg("second"), echomsg("third")]),
        );
        m
    }
    fn held() -> Model {
        let mut m = Model::new();
        m.caps.tier = crate::model::Tier::Full;
        let _ = update(
            &mut m,
            Msg::Redraw(vec![
                UiEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                },
                echomsg("first"),
                echomsg("second"),
            ]),
        );
        m
    }
    type Route = (
        &'static str,
        fn() -> Model,
        Box<dyn Fn(&mut Model)>,
        Option<&'static str>,
        Vec<&'static str>,
    );
    let routes: Vec<Route> = vec![
        (
            "the top slot's own expiry",
            stacked,
            Box::new(|m: &mut Model| {
                let first = m.engine.messages.entries[0].id();
                let _ = update(m, Msg::ToastExpired { id: first });
            }),
            Some("first"),
            vec!["second", "third"],
        ),
        (
            "a keypress, which takes nothing off the stack",
            stacked,
            Box::new(|m: &mut Model| {
                let _ = update(
                    m,
                    Msg::Key(Key {
                        notation: "j".into(),
                    }),
                );
            }),
            None,
            vec!["first", "second", "third"],
        ),
        (
            "nvim clearing the whole log",
            stacked,
            Box::new(|m: &mut Model| {
                let _ = update(m, Msg::Redraw(vec![UiEvent::MsgClear]));
            }),
            Some("first"),
            vec![],
        ),
        (
            "a progress line overwriting itself",
            stacked,
            Box::new(|m: &mut Model| {
                let _ = update(
                    m,
                    Msg::Redraw(vec![UiEvent::MsgShow {
                        kind: "echomsg".into(),
                        content: vec![(0, "fourth".into())],
                        replace_last: true,
                    }]),
                );
            }),
            None,
            vec!["first", "second", "fourth"],
        ),
        (
            "nvim's clear-then-show flush",
            stacked,
            Box::new(|m: &mut Model| {
                let _ = update(m, Msg::Redraw(vec![UiEvent::MsgClear, echomsg("fourth")]));
            }),
            None,
            vec!["fourth"],
        ),
        (
            "another notice arriving on a live stack",
            stacked,
            Box::new(|m: &mut Model| {
                let _ = update(m, Msg::Redraw(vec![echomsg("fourth")]));
            }),
            None,
            vec!["first", "second", "third", "fourth"],
        ),
        (
            "the startup hold letting go of what it parked",
            held,
            Box::new(|m: &mut Model| {
                let _ = m
                    .engine
                    .messages
                    .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
            }),
            None,
            vec!["first", "second"],
        ),
    ];

    for (route, base, act, animates, left_standing) in routes {
        let mut m = base();
        act(&mut m);
        let leaving: Option<Vec<String>> = m.toast_motion.as_ref().map(|motion| {
            motion
                .exiting()
                .0
                .iter()
                .map(|line| line.iter().map(|s| s.text.as_str()).collect())
                .collect()
        });
        assert_eq!(
            leaving,
            animates.map(|text| vec![text.to_string()]),
            "{route}"
        );
        assert_eq!(visible_texts(&m), left_standing, "{route}");
    }
}

/// The spec's interruptible rule: input during an animation completes it on
/// that frame. The state it was interpolating toward is already the model's,
/// so the motion jumps to its last frame; the tick already in flight retires
/// it, and nothing re-arms the chain.
#[test]
fn input_during_a_motion_completes_it_on_that_frame() {
    let mut m = animating_model();
    let _ = update(&mut m, Msg::Redraw(vec![echomsg("only")]));
    let only = m.engine.messages.entries[0].id();
    let _ = update(&mut m, Msg::ToastExpired { id: only });
    let _ = update(&mut m, Msg::AnimTick);
    assert!(
        m.toast_motion.is_some(),
        "a motion must be live to interrupt"
    );

    let effects = update(
        &mut m,
        Msg::Key(Key {
            notation: "j".into(),
        }),
    );
    let settled = m.toast_motion.clone().map(|mut done| {
        let _ = done.complete();
        done
    });
    assert_eq!(m.toast_motion, settled, "the key jumped to the last frame");
    assert!(m.dirty, "completing it on this frame means painting it");

    let effects_after = update(&mut m, Msg::AnimTick);
    assert_eq!(
        m.toast_motion, None,
        "the tick in flight retires the motion"
    );
    assert_eq!(
        (tick_waits(&effects), tick_waits(&effects_after)),
        (Vec::new(), Vec::new()),
        "neither the interrupting key nor the tick still in flight re-arms \
         the chain"
    );
}

/// Motion is presentation, timing is behavior: the tier gate stops the
/// interpolation and touches neither the slot timer nor which notice the
/// stack is showing.
#[test]
fn below_full_tier_a_dismissal_still_arms_the_next_slot() {
    for tier in [crate::model::Tier::Standard, crate::model::Tier::Basic] {
        let mut m = started_model();
        m.caps.tier = tier;
        let _ = update(
            &mut m,
            Msg::Redraw(vec![echomsg("first"), echomsg("second")]),
        );
        let first = m.engine.messages.entries[0].id();
        let second = m.engine.messages.entries[1].id();
        let effects = update(&mut m, Msg::ToastExpired { id: first });
        assert_eq!(
            tick_waits(&effects),
            Vec::<Duration>::new(),
            "{tier:?} interpolates nothing: {effects:?}"
        );
        assert_eq!(m.toast_motion, None, "{tier:?}");
        assert_eq!(
            armed_slots(&effects),
            vec![second],
            "{tier:?} still arms the promoted slot: {effects:?}"
        );
        assert_eq!(visible_texts(&m), vec!["second".to_string()], "{tier:?}");
    }
}

/// `<Esc>` is the way out of nvim's own sticky errors at once, and of the
/// notices view raises beside them only once they have stood the window a
/// transient toast gets.
///
/// Two populations, one keystroke, and the difference is who raised the
/// line. nvim's error is a record of something that already happened and
/// the user pressing `<Esc>` is acknowledging it; view's notice is raised
/// at a launch the user is still living through, so the same `<Esc>` --
/// the one that leaves insert mode a moment after startup -- would spend a
/// remedy line nothing re-raises. The reading window is the whole of that
/// difference: after it, this key takes the notice like any other input
/// (`Messages::dismiss_read_sticky`).
#[test]
fn an_escape_takes_the_conflict_notice_only_once_it_has_stood_its_window() {
    let family = "view: noice.nvim is using ";
    let mut m = started_model();
    let armed = m
        .engine
        .record_native_notice_sticky_once(family, format!("{family}the cmdline, which view owns."));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "emsg".into(),
            content: vec![(0, "E492: Not an editor command".into())],
            replace_last: false,
        }]),
    );
    assert!(m.engine.has_native_notice(family));

    let _ = press(&mut m, "<Esc>");

    assert!(
        m.engine.has_native_notice(family),
        "an <Esc> inside the reading window must leave the notice up"
    );
    assert!(
        !m.engine
            .messages
            .entries
            .iter()
            .any(|entry| entry.kind == "emsg"),
        "<Esc> must still be the way out of nvim's own sticky errors"
    );

    let expiry = armed
        .iter()
        .find_map(|effect| match effect {
            Effect::ScheduleToastExpiry { id, .. } => Some(*id),
            _ => None,
        })
        .expect("a sticky notice is armed with its own reading window");
    let _ = update(&mut m, Msg::ToastExpired { id: expiry });
    let _ = press(&mut m, "<Esc>");

    assert!(
        !m.engine.has_native_notice(family),
        "past the window, <Esc> takes it like any other input"
    );
    assert!(
        m.engine
            .toast_history
            .entries()
            .flat_map(|entry| entry.lines())
            .any(|line| line.starts_with(family)),
        "nothing is discarded: the remedy is still in the history"
    );
}

/// The reconcile side of the palette's speculation: the `cmdline_show` view
/// was waiting for installs the real command line and clears the guess, so
/// exactly one of the two is ever set.
#[test]
fn a_cmdline_show_replaces_the_speculated_palette_with_the_line_it_guessed_at() {
    let mut m = model();
    m.engine.cmdline_speculated = Some(CmdlineSpeculation {
        since: SpecStamp::new(Duration::ZERO),
        grid: crate::grid::registry::GLOBAL_GRID,
    });

    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::CmdlineShow {
            content: vec![(0, String::new())],
            pos: 0,
            firstc: ":".to_string(),
            prompt: String::new(),
            indent: 0,
            level: 1,
        }]),
    );

    assert!(m.engine.cmdline_speculated.is_none());
    assert_eq!(m.engine.cmdline, Some(CmdlineState::bare_colon()));
}

/// The withdrawals a redraw carries. A mode that is neither a command-line
/// mode nor one the gate opens from says the `:` went somewhere else; a mode
/// nvim merely re-announces does not.
#[test]
fn a_redraw_withdraws_the_speculated_palette_only_where_the_colon_went_elsewhere() {
    for (mode, withdrawn) in [
        ("insert", true),
        ("operator", true),
        ("terminal", true),
        ("cmdline_normal", false),
        ("normal", false),
        ("visual", false),
    ] {
        let mut m = model();
        m.engine.cmdline_speculated = Some(CmdlineSpeculation {
            since: SpecStamp::new(Duration::ZERO),
            grid: crate::grid::registry::GLOBAL_GRID,
        });
        m.dirty = false;

        let _ = update(
            &mut m,
            Msg::Redraw(vec![UiEvent::ModeChange {
                mode: mode.to_string(),
                mode_idx: 0,
            }]),
        );

        assert_eq!(
            m.engine.cmdline_speculated.is_none(),
            withdrawn,
            "mode_change to {mode} disagreed with the withdraw rule"
        );
        assert_eq!(m.dirty, withdrawn, "a withdrawal has to be painted");
    }
}

/// A command line that closes without ever having been shown takes the
/// speculated palette with it rather than leaving it for the age bound.
///
/// A real nvim batch, not a defensive one: `<silent>` suppresses
/// `cmdline_show` and not `cmdline_hide`, so every `<silent>` normal-mode
/// mapping that runs an Ex command sends a lone hide, and a `:` a plugin's
/// own `getchar()` swallows arrives in that same silence. What the
/// withdrawal owes the engine is the other half
/// (`surface_conflict`'s `a_hide_with_no_show_behind_it_returns_the_un_hides_the_guess_owes`).
#[test]
fn a_cmdline_hide_while_speculating_withdraws_the_palette() {
    let mut m = model();
    m.engine.cmdline_speculated = Some(CmdlineSpeculation {
        since: SpecStamp::new(Duration::ZERO),
        grid: crate::grid::registry::GLOBAL_GRID,
    });
    m.dirty = false;

    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }]));

    assert!(m.engine.cmdline_speculated.is_none());
    assert!(m.dirty);
}

/// The reading the gate is closed by, and the late re-read that closes it
/// for a plugin loaded after the registration answered.
#[test]
fn the_colon_mapping_reading_is_recorded_and_replaced_by_the_late_re_read() {
    let mut m = model();
    assert!(!m.colon_mapped(), "nothing has been read yet");

    let _ = update(
        &mut m,
        Msg::MappingsClaimed {
            claimed: Vec::new(),
            colon_mapped: true,
            generation: 0,
        },
    );
    assert!(m.colon_mapped());

    let _ = update(&mut m, Msg::ColonMappingRead { mapped: false });
    assert!(
        !m.colon_mapped(),
        "the later reading is the true one -- a plugin that mapped `:` can be unloaded again"
    );
}

/// The look is a session-wide setting with no key of its own, so the
/// command line is the whole of its reach: the completion has to offer the
/// form and the dispatch has to answer it.
#[test]
fn the_ui_panes_form_completes_and_dispatches() {
    assert!(
        crate::native::mappings::command_only_forms()
            .iter()
            .any(|form| form.feature == "ui" && form.verb == "panes"),
        "the completion offers no ui panes form"
    );
    let mut m = model();
    m.detected_look = crate::model::Detected {
        panes: Some(crate::model::Panes::Tiles),
        marker: None,
    };
    for (word, expected) in [
        ("tiles", crate::model::Panes::Tiles),
        ("nvim", crate::model::Panes::Nvim),
        ("auto", crate::model::Panes::Tiles),
    ] {
        let _ = update(
            &mut m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "ui".to_string(),
                verb: format!("panes {word}"),
            },
        );
        assert_eq!(m.look.panes, expected, "`:View ui panes {word}`");
    }
}

/// A flip re-issues the holds whose value the look decides.
///
/// `laststatus` is 0 under `"nvim"` and 2 under tiles, and the takeover set
/// it once for the mode the session started in. Nothing else moves it, so a
/// flip that did not re-issue it leaves nvim drawing a status row no frame
/// paints over, or dropping the one a frame needs.
///
/// With `[native] statusline = false` tiles still holds 2, since the outer
/// grid counts on a status row under the bottom tiles, and the flip back to
/// `"nvim"` releases it so the user's own value is in force again.
#[test]
fn a_panes_flip_reissues_the_hold_the_look_decides() {
    use crate::msg::OptionValue;
    let cases = [
        (
            true,
            [
                ("tiles", Some(OptionValue::Int(2)), false),
                ("nvim", Some(OptionValue::Int(0)), false),
            ],
        ),
        (
            false,
            [
                ("tiles", Some(OptionValue::Int(2)), false),
                ("nvim", None, true),
            ],
        ),
    ];
    for (statusline, flips) in cases {
        let mut m = model();
        m.statusline_enabled = statusline;
        m.look = crate::model::Look::new(crate::model::Panes::Nvim, true);
        for (word, expected, released) in flips {
            let effects = update(
                &mut m,
                Msg::FeatureInvoke {
                    generation: None,
                    feature: "ui".to_string(),
                    verb: format!("panes {word}"),
                },
            );
            let held = effects.iter().find_map(|effect| match effect {
                Effect::Rpc(RpcCall::HoldOption { name, value }) if name == "laststatus" => {
                    Some(value.clone())
                }
                _ => None,
            });
            assert_eq!(
                held, expected,
                "statusline = {statusline}: `:View ui panes {word}` re-issued {held:?}"
            );
            let release = effects.iter().any(|effect| {
                matches!(
                    effect,
                    Effect::Rpc(RpcCall::ReleaseOption { name }) if name == "laststatus"
                )
            });
            assert_eq!(
                release, released,
                "statusline = {statusline}: `:View ui panes {word}` released {release}"
            );
        }
    }
}

/// `[native] tabline` has no fixed default: tiles draws the pill, nvim mode
/// leaves row 0 to the user's own config. A flip takes the surface or hands
/// it back on the running UI, the outer grid re-sizes once for the row, and
/// the notice says where the row went.
#[test]
fn a_panes_flip_brings_the_pill_or_hands_the_row_back() {
    let mut m = pill_model(crate::native::pill::TablineShows::Tabs);
    assert!(m.chrome_rows() == 1 && m.tabline_follows_look);
    for (word, on, rows) in [("nvim", false, 0), ("tiles", true, 1)] {
        let effects = update(
            &mut m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "ui".to_string(),
                verb: format!("panes {word}"),
            },
        );
        let toggles: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Rpc(RpcCall::SetUiExt { surface, on }) => Some((*surface, *on)),
                _ => None,
            })
            .collect();
        assert_eq!(
            toggles,
            vec![(crate::native::ext::Ext::Tabline, on)],
            "`:View ui panes {word}` toggled {toggles:?}"
        );
        assert_eq!(
            m.owns(crate::native::ext::Ext::Tabline),
            on,
            "`:View ui panes {word}` left the surface where it was"
        );
        assert_eq!(m.chrome_rows(), rows, "`:View ui panes {word}`");
        let resizes = effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Rpc(RpcCall::TryResize { .. })))
            .count();
        assert_eq!(resizes, 1, "`:View ui panes {word}` asked for {resizes}");
        let notice: String = m
            .engine
            .messages
            .entries
            .last()
            .map(|entry| {
                entry
                    .content()
                    .iter()
                    .map(|(_, text)| text.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let row = if on { "view's" } else { "nvim's" };
        assert!(
            notice.contains(row),
            "the notice does not say whose the row is now: {notice:?}"
        );
    }
}

/// A user who spelled `[native] tabline` keeps their value under both
/// looks: re-deriving it would throw it away at the first flip.
#[test]
fn a_panes_flip_leaves_a_spelled_tabline_where_the_user_put_it() {
    let mut m = pill_model(crate::native::pill::TablineShows::Tabs);
    m.tabline_follows_look = false;
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ui".to_string(),
            verb: "panes nvim".to_string(),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::SetUiExt { .. }))),
        "the flip moved a surface the user spelled"
    );
    assert!(m.owns(crate::native::ext::Ext::Tabline));
}

/// A window nvim closed keeps no status record. Handles are never reused,
/// so an entry left behind is one nothing reads again, and a session that
/// opens and closes splits all day would grow the map for as long as it
/// runs.
///
/// Disconfirm: dropping the `forget_window_status` call from either arm
/// leaves 1003's record in the map, and emptying the whole map takes
/// 1002's with it.
#[test]
fn a_closed_windows_status_is_dropped() {
    for ev in [
        UiEvent::WinClose { grid: 6 },
        UiEvent::GridDestroy { grid: 6 },
    ] {
        let mut m = vsplit_model();
        let (closing, staying) = (
            crate::events::WinHandle(1003),
            crate::events::WinHandle(1002),
        );
        for win in [closing, staying] {
            let _ = update(
                &mut m,
                Msg::WindowStatus {
                    win,
                    status: crate::model::WindowStatus {
                        name: "left.rs".to_string(),
                        ..crate::model::WindowStatus::default()
                    },
                },
            );
            assert!(
                m.window_status.contains_key(&win),
                "the trigger's report never reached the model"
            );
        }
        let _ = update(&mut m, Msg::Redraw(vec![ev.clone()]));
        assert!(
            !m.window_status.contains_key(&closing),
            "{ev:?} left the closed window's status behind"
        );
        assert!(
            m.window_status.contains_key(&staying),
            "{ev:?} took the other window's status with it"
        );
    }
}

fn viewport(curline: u64, curcol: u64, line_count: Option<u64>) -> Msg {
    Msg::Redraw(vec![UiEvent::WinViewport {
        grid: 6,
        win: crate::events::WinHandle(1003),
        topline: 0,
        botline: 24,
        curline,
        curcol,
        line_count,
    }])
}

/// A window's status follows the cursor through `win_viewport`, and only a
/// tile's frame reads it, so under `panes = "nvim"` a motion or a report
/// is stored and paints nothing. A repaint there is one per keystroke that
/// changes no cell.
///
/// Disconfirm: setting `dirty` outside the `Tiles` check reddens the first
/// half; dropping the viewport arm leaves the position at 1:1.
#[test]
fn a_window_status_change_paints_only_under_tiles() {
    for (panes, paints) in [
        (crate::model::Panes::Nvim, false),
        (crate::model::Panes::Tiles, true),
    ] {
        let mut m = vsplit_model();
        m.look = crate::model::Look::new(panes, true);
        let win = crate::events::WinHandle(1003);
        m.dirty = false;
        let _ = update(
            &mut m,
            Msg::WindowStatus {
                win,
                status: crate::model::WindowStatus {
                    name: "left.rs".to_string(),
                    row: 1,
                    col: 1,
                    ..crate::model::WindowStatus::default()
                },
            },
        );
        assert_eq!(m.dirty, paints, "{panes:?}: a new report");
        m.dirty = false;
        let _ = update(&mut m, viewport(4, 7, Some(40)));
        assert_eq!(
            (m.window_status[&win].row, m.window_status[&win].col),
            (5, 8),
            "{panes:?}: the viewport's cursor never reached the status"
        );
        assert_eq!(m.dirty, paints, "{panes:?}: a cursor motion");
        m.dirty = false;
        let _ = update(&mut m, viewport(4, 7, Some(40)));
        assert!(!m.dirty, "{panes:?}: an unmoved cursor asked for a frame");
        let _ = update(&mut m, viewport(4, 7, None));
        assert_eq!(m.window_status[&win].lines, 40, "{panes:?}: no count sent");
        assert!(
            !m.dirty,
            "{panes:?}: a viewport with no count asked for a frame"
        );
    }
}

/// A window's first report reads the cursor when its scheduled callback
/// runs, which can be before keys already queued move it, and the
/// `win_viewport` nvim sends for the move can arrive first. The ruler
/// keeps the viewport's reading, and the window's cursor goes with its
/// grid.
///
/// Disconfirm: keeping the report's own cursor leaves the ruler at 1:1.
#[test]
fn a_viewport_ahead_of_a_windows_first_report_keeps_the_ruler_on_the_cursor() {
    let mut m = vsplit_model();
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
    let win = crate::events::WinHandle(1003);
    let _ = update(&mut m, viewport(0, 1, Some(80)));
    let _ = update(
        &mut m,
        Msg::WindowStatus {
            win,
            status: crate::model::WindowStatus {
                name: "left.rs".to_string(),
                row: 1,
                col: 1,
                lines: 80,
                ..crate::model::WindowStatus::default()
            },
        },
    );
    assert_eq!(
        (m.window_status[&win].row, m.window_status[&win].col),
        (1, 2),
        "the report's older cursor replaced the viewport's"
    );
    let _ = update(&mut m, Msg::Redraw(vec![UiEvent::WinClose { grid: 6 }]));
    assert!(
        !m.window_cursor.contains_key(&win),
        "a closed window's cursor stayed behind"
    );
}

/// Entries appended from another window under an open quickfix window
/// fire no autocmd, so the count `win_viewport` resends is the only way
/// the tile's line count follows them.
///
/// Disconfirm: dropping the `lines` fold in `on_window_cursor` leaves the
/// count at 3.
#[test]
fn a_viewport_with_a_new_line_count_updates_the_tile_and_asks_for_a_frame() {
    let mut m = vsplit_model();
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
    let win = crate::events::WinHandle(1003);
    let _ = update(
        &mut m,
        Msg::WindowStatus {
            win,
            status: crate::model::WindowStatus {
                row: 1,
                col: 1,
                lines: 3,
                kind: crate::model::TileKind::Quickfix,
                ..crate::model::WindowStatus::default()
            },
        },
    );
    m.dirty = false;
    let _ = update(&mut m, viewport(0, 0, Some(3)));
    assert!(!m.dirty, "an unchanged count asked for a frame");
    let _ = update(&mut m, viewport(0, 0, Some(5)));
    assert_eq!(m.window_status[&win].lines, 5);
    assert!(m.dirty, "a new count painted nothing");
}

/// A cursor motion repaints the one edge row whose segments read it, and
/// only when a segment the tile shows moved: a gapped tile's title row
/// reads no position, and a quickfix tile's `row/lines` count reads no
/// column. Each key otherwise composites and diffs full-width rows that
/// change no cell.
///
/// Disconfirm: damaging both edge rows reddens the first half; damaging on
/// any moved field reddens the second.
#[test]
fn a_cursor_motion_repaints_only_the_edge_row_whose_segments_it_moved() {
    let mut m = vsplit_model();
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
    let win = crate::events::WinHandle(1003);
    let report = |kind| Msg::WindowStatus {
        win,
        status: crate::model::WindowStatus {
            row: 1,
            col: 1,
            lines: 40,
            kind,
            ..crate::model::WindowStatus::default()
        },
    };
    let _ = update(&mut m, report(crate::model::TileKind::File));
    let slot = m.engine.grids().window_filled(win).expect("placed window");
    let [top, bottom] = m.look.edge_rows(slot);
    assert_ne!(top, bottom, "a gapped tile has two edge rows");
    let _ = m.take_paint_damage();
    m.dirty = false;
    let _ = update(&mut m, viewport(0, 5, None));
    assert!(m.dirty, "a moved column under a file tile painted nothing");
    let rows = m.take_paint_damage().rows;
    assert!(rows.contains(&bottom), "the ruler row was not repainted");
    assert!(
        !rows.contains(&top),
        "the title row was repainted: {rows:?}"
    );

    let _ = update(&mut m, report(crate::model::TileKind::Quickfix));
    let _ = m.take_paint_damage();
    m.dirty = false;
    let _ = update(&mut m, viewport(0, 9, None));
    assert!(
        !m.dirty,
        "a column the quickfix count never shows asked for a frame"
    );
    assert!(m.take_paint_damage().rows.is_empty());
}

/// The report is the only way a user finds out why a session came up in a
/// mode they did not ask for, so it names the marker that decided it.
#[test]
fn view_panes_with_no_argument_reports_the_mode_and_its_marker() {
    let mut m = model();
    m.look = crate::model::Look::new(crate::model::Panes::Nvim, true);
    m.detected_look = crate::model::Detected {
        panes: Some(crate::model::Panes::Nvim),
        marker: Some("HYPRLAND_INSTANCE_SIGNATURE"),
    };
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ui".to_string(),
            verb: "panes".to_string(),
        },
    );
    let reported: String = m
        .engine
        .messages
        .entries
        .last()
        .map(|entry| {
            entry
                .content()
                .iter()
                .map(|(_, text)| text.as_str())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        reported.contains("ui.panes = nvim") && reported.contains("HYPRLAND_INSTANCE_SIGNATURE"),
        "the report names neither the mode nor the marker: {reported:?}"
    );
}

/// `:View ui panes` says who draws the top row, and says so while view
/// holds it with nothing to name: under tiles a row the frames already
/// cover is not drawn, and a report calling it view's would name a row
/// the person cannot find.
#[test]
fn view_panes_reports_the_row_drawn_hidden_or_left_to_nvim() {
    let report = |m: &mut Model| -> String {
        let _ = update(
            m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "ui".to_string(),
                verb: "panes".to_string(),
            },
        );
        m.engine
            .messages
            .entries
            .last()
            .map(|entry| {
                entry
                    .content()
                    .iter()
                    .map(|(_, text)| text.as_str())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut m = pill_model(crate::native::pill::TablineShows::Tabs);
    assert!(
        report(&mut m).ends_with("the top row is view's"),
        "two tabpages under tiles"
    );
    m.engine
        .tabline
        .as_mut()
        .expect("the fixture attaches a tabline")
        .tabs
        .truncate(1);
    assert!(
        report(&mut m).ends_with("the top row is view's, hidden until it has something to name"),
        "one tabpage under tiles"
    );
    m.attach_surfaces(crate::native::ext::shipped_multigrid());
    assert!(
        report(&mut m).ends_with("the top row is nvim's"),
        "the tabline left with nvim"
    );
}

/// A pill model: the tabline surface attached, the tiled look, and three
/// tabpages named across the row.
fn pill_model(shows: crate::native::pill::TablineShows) -> Model {
    let mut m = Model::with_term_size(80, 24);
    m.attach_surfaces(crate::native::ext::ALL_MULTIGRID.to_vec());
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
    m.tabline_shows = shows;
    m.engine.tabline = Some(crate::model::TablineState {
        current: crate::events::TabHandle(1),
        tabs: vec![
            crate::events::TabEntry {
                tab: crate::events::TabHandle(1),
                name: "work".into(),
            },
            crate::events::TabEntry {
                tab: crate::events::TabHandle(2),
                name: "docs".into(),
            },
        ],
    });
    m
}

/// The set nvim sends replaces the set view held whole: a buffer wiped
/// between two reports is gone from the list and must be gone from the row.
#[test]
fn a_buffer_trigger_replaces_the_listed_buffer_set() {
    let mut m = model();
    let listed =
        |buf: u64, name: &str| crate::model::BufferEntry::new(buf, name.to_string(), false, false);
    let _ = update(
        &mut m,
        Msg::BufferList {
            buffers: vec![listed(3, "a.rs"), listed(4, "b.rs")],
        },
    );
    assert_eq!(
        m.buffers.iter().map(|b| b.buf).collect::<Vec<_>>(),
        vec![3, 4],
        "the trigger's report never reached the model"
    );
    m.dirty = false;
    let _ = update(
        &mut m,
        Msg::BufferList {
            buffers: vec![listed(4, "b.rs")],
        },
    );
    assert_eq!(
        m.buffers.iter().map(|b| b.buf).collect::<Vec<_>>(),
        vec![4],
        "a wiped buffer stayed on the list"
    );
    assert!(m.dirty, "the row changed and nothing asked for a repaint");

    m.dirty = false;
    let _ = update(
        &mut m,
        Msg::BufferList {
            buffers: vec![listed(4, "b.rs")],
        },
    );
    assert!(
        !m.dirty,
        "a report saying what the model already held asked for a repaint"
    );
}

#[test]
fn a_click_on_a_pill_tab_selects_that_tabpage() {
    let mut m = pill_model(crate::native::pill::TablineShows::Tabs);
    let slots = crate::native::pill::PillView::from_model(&m).row_slots();
    let effects = update(&mut m, click(0, slots[1].col));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::SelectTab { tab: 2 })]
        ),
        "a press on the second name sent {effects:?}"
    );
    // the row is the pill's, so nothing of the press reaches the engine
    assert!(
        update(&mut m, click(0, 0)).is_empty(),
        "a press on a blank column of the row reached the grid"
    );
}

/// Row 0 is the pill under `panes = "nvim"` too, once more than one
/// tabpage reserves it: one painter, so one layout for the press to land
/// in, and a column carrying no name reaches nothing.
#[test]
fn a_press_on_the_nvim_look_row_selects_the_tab_under_it() {
    let mut m = pill_model(crate::native::pill::TablineShows::Tabs);
    m.look = crate::model::Look::new(crate::model::Panes::Nvim, true);
    assert_eq!(
        m.chrome_rows(),
        1,
        "two tabpages under nvim mode left the row unreserved"
    );
    let slots = crate::native::pill::PillView::from_model(&m).row_slots();
    for slot in &slots {
        let effects = update(&mut m, click(0, slot.col));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Rpc(RpcCall::SelectTab { tab })] if *tab == slot.id
            ),
            "a press on the name at column {} sent {effects:?}",
            slot.col
        );
    }
    assert!(
        update(&mut m, click(0, 0)).is_empty(),
        "a press on a blank column of the row reached the grid"
    );
}

/// A `showtabline` that moves the row across nvim's own threshold moves
/// the grid the engine lays its windows out against, the same way a
/// second tabpage opening does. A reading that only repainted would leave
/// the engine a row too tall, painting its last line under the bar.
#[test]
fn a_showtabline_reading_that_moves_the_row_resizes_the_engine() {
    let mut m = pill_model(crate::native::pill::TablineShows::Tabs);
    m.look = crate::model::Look::new(crate::model::Panes::Nvim, true);
    m.engine
        .tabline
        .as_mut()
        .expect("the fixture attaches a tabline")
        .tabs
        .truncate(1);
    assert_eq!(
        m.chrome_rows(),
        0,
        "one tabpage at showtabline=1 drew a row"
    );

    let (_, tall) = m.grid_target();
    let effects = update(&mut m, Msg::ShowTablineChanged { value: 2 });
    assert_eq!(m.chrome_rows(), 1, "showtabline=2 left the row unreserved");
    let (width, height) = m.grid_target();
    assert_eq!(height, tall - 1, "the row was reserved out of nothing");
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::TryResize { width: w, height: h })]
                if *w == width && *h == height
        ),
        "the reading sent {effects:?}"
    );
    assert!(m.dirty, "the row appeared and nothing asked for a repaint");

    m.dirty = false;
    assert!(
        update(&mut m, Msg::ShowTablineChanged { value: 2 }).is_empty(),
        "a reading saying what the model already held resized the engine"
    );
    assert!(!m.dirty, "an unchanged reading asked for a repaint");

    // a second tabpage draws the row at 1 and at 2 alike, so the reading
    // that crosses between them paints the same picture
    m.engine
        .tabline
        .as_mut()
        .expect("the fixture attaches a tabline")
        .tabs
        .push(crate::events::TabEntry {
            tab: crate::events::TabHandle(2),
            name: "docs".into(),
        });
    for (from, to) in [(2_u8, 1_u8), (1, 2)] {
        m.showtabline = from;
        m.dirty = false;
        assert!(
            update(&mut m, Msg::ShowTablineChanged { value: to }).is_empty(),
            "{from} -> {to} with two tabpages open resized the engine"
        );
        assert!(!m.dirty, "{from} -> {to} with two tabpages open repainted");
    }

    // under tiles the row carries the host and the agent word whatever
    // nvim would have drawn, so no reading of the option moves anything
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
    for (from, to) in [(1_u8, 0_u8), (0, 2), (2, 1)] {
        m.showtabline = from;
        m.dirty = false;
        assert_eq!(m.chrome_rows(), 1, "the tiles row went away at {from}");
        assert!(
            update(&mut m, Msg::ShowTablineChanged { value: to }).is_empty(),
            "{from} -> {to} under tiles resized the engine"
        );
        assert!(!m.dirty, "{from} -> {to} under tiles repainted");
    }
}

/// Every message class that moves one of the row's unique facts, folded
/// in turn: each fold that brings the row or takes it away asks for
/// exactly one `TryResize`, at the grid the new row count leaves, and each
/// fold that leaves it where it stands asks for none. The agent's state,
/// the buffer list and the remote host move the row from arms that never
/// compared it, which is why the comparison is `update()`'s own.
#[test]
fn a_row_that_appears_or_leaves_resizes_the_grid_once() {
    use crate::native::ai_event::AiEvent;
    let tabs = |names: &[&str]| {
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: crate::events::TabHandle(1),
            tabs: names
                .iter()
                .enumerate()
                .map(|(at, name)| crate::events::TabEntry {
                    tab: crate::events::TabHandle(at as u64 + 1),
                    name: (*name).to_string(),
                })
                .collect(),
        }])
    };
    let buffers = |names: &[&str]| Msg::BufferList {
        buffers: names
            .iter()
            .enumerate()
            .map(|(at, name)| {
                crate::model::BufferEntry::new(at as u64 + 1, (*name).to_string(), false, at == 0)
            })
            .collect(),
    };
    let key = |notation: &str| {
        Msg::Key(Key {
            notation: notation.to_string(),
        })
    };
    let mut m = pill_model(crate::native::pill::TablineShows::Tabs);
    m.engine
        .tabline
        .as_mut()
        .expect("the fixture attaches a tabline")
        .tabs
        .truncate(1);
    m.ai_trusted = true;
    assert_eq!(m.chrome_rows(), 0, "one workspace under tiles drew a row");
    let ai = |verb: &str| Msg::FeatureInvoke {
        generation: None,
        feature: "ai".to_string(),
        verb: verb.to_string(),
    };

    type Setup = Box<dyn Fn(&mut Model)>;
    let steps: Vec<(&str, Setup, Msg, u16)> = vec![
        ("the agent panel opened", Box::new(|_| {}), ai("open"), 1),
        (
            "the panel closed before any session",
            Box::new(|_| {}),
            ai("close"),
            0,
        ),
        (
            "a second tabpage",
            Box::new(|_| {}),
            tabs(&["work", "docs"]),
            1,
        ),
        (
            "a tabpage renamed",
            Box::new(|_| {}),
            tabs(&["work", "notes"]),
            1,
        ),
        (
            "the second tabpage closed",
            Box::new(|_| {}),
            tabs(&["work"]),
            0,
        ),
        (
            "a second listed buffer",
            Box::new(|m| m.tabline_shows = crate::native::pill::TablineShows::Buffers),
            buffers(&["a.rs", "b.rs"]),
            1,
        ),
        (
            "a buffer renamed",
            Box::new(|_| {}),
            buffers(&["a.rs", "c.rs"]),
            1,
        ),
        ("a buffer wiped", Box::new(|_| {}), buffers(&["a.rs"]), 0),
        (
            "the agent panel reopened",
            Box::new(|m| m.tabline_shows = crate::native::pill::TablineShows::Tabs),
            ai("open"),
            1,
        ),
        (
            "a permission asked of an idle agent",
            Box::new(|_| {}),
            permission_requested_msg(7, everyday_options()),
            1,
        ),
        (
            "the permission answered",
            Box::new(|m| m.note_frame_painted()),
            key("1"),
            1,
        ),
        (
            "the session ready, with no turn yet",
            Box::new(|_| {}),
            Msg::Ai(AiEvent::SessionReady {
                session_id: "s-1".to_string(),
                agent: None,
            }),
            1,
        ),
        ("a prompt typed", Box::new(|_| {}), key("h"), 1),
        ("the prompt submitted", Box::new(|_| {}), key("<CR>"), 1),
        (
            "a permission asked mid-turn",
            Box::new(|_| {}),
            permission_requested_msg(8, everyday_options()),
            1,
        ),
        (
            "the turn ended",
            Box::new(|_| {}),
            Msg::Ai(AiEvent::TurnEnded {
                stop_reason: crate::native::ai_event::StopReason::EndTurn,
            }),
            1,
        ),
        (
            "the panel closed with the session still up",
            Box::new(|_| {}),
            ai("close"),
            1,
        ),
        (
            "the panel reopened with the session up",
            Box::new(|_| {}),
            ai("open"),
            1,
        ),
        (
            "the session crashed",
            Box::new(|_| {}),
            Msg::Ai(AiEvent::SessionCrashed {
                message: "gone".to_string(),
            }),
            1,
        ),
        (
            "the panel closed over the crash",
            Box::new(|_| {}),
            ai("close"),
            1,
        ),
        (
            "the crash dismissed with the panel closed",
            Box::new(|_| {}),
            ai("dismiss"),
            0,
        ),
        (
            "the session recovered",
            Box::new(|_| {}),
            Msg::Ai(AiEvent::SessionReady {
                session_id: "s-2".to_string(),
                agent: None,
            }),
            1,
        ),
        (
            "showtabline=2 under the nvim look",
            Box::new(|m| m.look = crate::model::Look::new(crate::model::Panes::Nvim, true)),
            Msg::ShowTablineChanged { value: 2 },
            1,
        ),
        (
            "showtabline=2 again",
            Box::new(|_| {}),
            Msg::ShowTablineChanged { value: 2 },
            1,
        ),
        (
            "showtabline=0",
            Box::new(|_| {}),
            Msg::ShowTablineChanged { value: 0 },
            0,
        ),
    ];
    for (what, set, msg, rows) in steps {
        set(&mut m);
        let before = m.chrome_rows();
        m.dirty = false;
        let effects = update(&mut m, msg);
        assert_eq!(m.chrome_rows(), rows, "{what}: the row count");
        let resizes: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Rpc(RpcCall::TryResize { width, height }) => Some((*width, *height)),
                _ => None,
            })
            .collect();
        if before == rows {
            assert!(
                resizes.is_empty(),
                "{what} left the row and sent {resizes:?}"
            );
        } else {
            assert_eq!(resizes, vec![m.grid_target()], "{what} moved the row");
            assert!(
                m.dirty,
                "{what} moved the row and nothing asked for a repaint"
            );
        }
    }
}

#[test]
fn a_click_on_a_pill_buffer_selects_that_buffer() {
    let mut m = pill_model(crate::native::pill::TablineShows::Buffers);
    m.engine
        .tabline
        .as_mut()
        .expect("the fixture attaches a tabline")
        .tabs
        .truncate(1);
    // two listed buffers, since one alone is what the frame already names
    // and draws no row under tiles
    m.buffers = vec![
        crate::model::BufferEntry::new(7, "a.rs".into(), false, false),
        crate::model::BufferEntry::new(8, "b.rs".into(), false, true),
    ];
    let slots = crate::native::pill::PillView::from_model(&m).row_slots();
    let effects = update(&mut m, click(0, slots[0].col));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::SelectBuffer { buf: 7 })]
        ),
        "a press on the buffer's name sent {effects:?}"
    );
}

// --- the windowed tree sidebar ---------------------------------------

/// The handle nvim answers a windowed surface's open with, in these tests.
const TREE_WIN: crate::events::WinHandle = crate::events::WinHandle(4242);

/// The grid nvim draws the tree's scratch buffer into.
const TREE_GRID: u64 = 7;

/// A model whose tree opens as a window of its own.
fn windowed_tree_model() -> Model {
    let mut m = model();
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Tree,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            crate::native::geometry::Anchor::Left,
            30,
        ),
    );
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            },
            UiEvent::GridResize {
                grid: 2,
                width: 56,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 24,
                width: 56,
                height: 24,
            },
        ]),
    );
    m
}

/// The `<leader>e` verb, as the mapping sends it.
fn tree_toggle() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "tree".to_string(),
        verb: "toggle".to_string(),
    }
}

/// `:View tree focus`, as the command line sends it.
fn tree_focus() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "tree".to_string(),
        verb: "focus".to_string(),
    }
}

/// The generation the last open carried, out of the effects it produced.
fn opened_generation(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Rpc(RpcCall::OpenNativeWindow { generation, .. }) => Some(*generation),
            _ => None,
        })
        .expect("the toggle must have asked for a window")
}

/// nvim placing the tree's window and putting the cursor in it, which is
/// the whole of what makes a windowed surface focused.
fn tree_window_placed() -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: TREE_GRID,
            width: 24,
            height: 24,
        },
        UiEvent::WinPos {
            grid: TREE_GRID,
            win: TREE_WIN,
            startrow: 0,
            startcol: 0,
            width: 24,
            height: 24,
        },
        UiEvent::GridCursorGoto {
            grid: TREE_GRID,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ])
}

/// A model with the tree open in its own window and the cursor inside it,
/// its scan already answered so the rows a key moves through exist.
fn focused_windowed_tree() -> Model {
    let mut m = windowed_tree_model();
    let effects = update(&mut m, tree_toggle());
    let scan = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::TreeScan { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("opening the tree must issue its scan");
    let _ = update(
        &mut m,
        Msg::TreeScanResult {
            generation: scan,
            entries: vec![
                crate::native::tree::TreeEntry::new("a.rs".into(), false, 0),
                crate::native::tree::TreeEntry::new("b.rs".into(), false, 0),
            ],
        },
    );
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    let _ = update(&mut m, tree_window_placed());
    m
}

/// The open `<CR>` sends from the tree, and the generation its answer
/// carries.
fn tree_open(effects: &[Effect]) -> (String, Vec<crate::events::WinHandle>, u64) {
    match effects {
        [Effect::ScheduleSubmitHold {
            generation: held, ..
        }, Effect::Rpc(RpcCall::OpenPicked {
            target: crate::native::picker::Picked::File { path, line: None },
            how: crate::msg::OpenIn::Current,
            claimed,
            generation,
        })] if held == generation => (path.clone(), claimed.clone(), *generation),
        other => panic!("expected the tree's open, got {other:?}"),
    }
}

/// The keys `effects` sends nvim, in order.
fn sent_inputs(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.clone()),
            _ => None,
        })
        .collect()
}

/// `<CR>` on a file in the windowed tree opens it outside the tree's
/// window, and a key typed behind it waits for nvim's answer.
#[test]
fn a_file_opened_from_the_windowed_tree_holds_the_keys_behind_it() {
    let mut m = focused_windowed_tree();
    let (path, claimed, generation) = tree_open(&update(&mut m, key("<CR>")));
    assert!(path.ends_with("a.rs"), "{path}");
    assert_eq!(claimed, [TREE_WIN]);
    assert!(sent_inputs(&update(&mut m, key("x"))).is_empty());
    // nvim draws the screen the open left before it answers
    let _ = update(&mut m, cursor_to(2));
    let released = update(&mut m, opened_in(generation, EDITOR_WIN));
    assert_eq!(sent_inputs(&released), ["x"], "{released:?}");
}

/// `<CR>` on a tree file sorts it the way every other open does: text
/// still reaches nvim, and a picture with pictures on never does.
#[test]
fn tree_enter_on_a_file_still_opens_it_through_the_dispatch() {
    let mut m = focused_windowed_tree();
    m.open.image = true;
    let (path, ..) = tree_open(&update(&mut m, key("<CR>")));
    assert!(path.ends_with("a.rs"), "{path}");

    let mut m = focused_windowed_tree();
    m.open.image = true;
    let tree = m.tree_mut().expect("the tree is open");
    let generation = tree.generation();
    tree.apply_scan(
        generation,
        vec![crate::native::tree::TreeEntry::new(
            "a.png".into(),
            false,
            0,
        )],
    );
    let effects = update(&mut m, key("<CR>"));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::OpenPicked { .. }))),
        "a picture went to nvim: {effects:?}"
    );
}

/// The handle of the ordinary window a test's open lands in: no surface
/// claims it.
const EDITOR_WIN: crate::events::WinHandle = crate::events::WinHandle(1000);

/// nvim's answer to the open carrying `generation`, the cursor left in
/// `window`.
fn opened_in(generation: u64, window: crate::events::WinHandle) -> Msg {
    Msg::PickedOpened {
        generation,
        window: Some(window),
    }
}

/// An open that leaves the cursor in the docked sidebar it was asked from
/// releases the keys behind it on nvim's answer: a float tree over a
/// focused docked sidebar, and a docked tree whose window the cursor is
/// back in, whatever returned it there.
#[test]
fn keys_behind_an_open_that_leaves_the_cursor_in_its_sidebar_go_on_the_answer() {
    let float_tree_over = |start: fn() -> Model| {
        let mut m = start();
        let _ = update(&mut m, tree_toggle());
        let scan = m.tree_mut().expect("the tree").generation();
        let _ = update(
            &mut m,
            Msg::TreeScanResult {
                generation: scan,
                entries: vec![crate::native::tree::TreeEntry::new("a.rs".into(), false, 0)],
            },
        );
        m
    };
    let cases: [(&str, Model, crate::events::WinHandle); 3] = [
        (
            "float tree over the stream",
            float_tree_over(focused_windowed_notifications),
            NOTIFICATIONS_WIN,
        ),
        (
            "float tree over the agent",
            float_tree_over(focused_windowed_agent),
            AGENT_WIN,
        ),
        (
            "docked tree, cursor back in it",
            focused_windowed_tree(),
            TREE_WIN,
        ),
    ];
    for (name, mut m, window) in cases {
        let (_, claimed, generation) = tree_open(&update(&mut m, key("<CR>")));
        assert_eq!(
            claimed,
            [window],
            "{name}: the file opens inside the sidebar"
        );
        let _ = update(&mut m, key("x"));
        assert!(m.submit_hold.is_holding(), "{name}");
        let _ = update(&mut m, opened_in(generation, window));
        assert!(!m.submit_hold.is_holding(), "{name}: held to the bound");
    }
}

/// An open answered from a sidebar's window while nvim holds the cursor in
/// its own message area, a hit-enter prompt with `ext_messages` off,
/// releases the keys behind it there: nvim reads the next key as the
/// prompt's answer whichever window the open left.
#[test]
fn keys_behind_an_open_go_while_the_cursor_is_in_the_message_area() {
    const MESSAGE_GRID: u64 = 3;
    let mut m = focused_windowed_tree();
    let (_, _, generation) = tree_open(&update(&mut m, key("<CR>")));
    let _ = update(&mut m, key("x"));
    let prompt = Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: MESSAGE_GRID,
            width: 80,
            height: 2,
        },
        UiEvent::MsgSetPos {
            grid: MESSAGE_GRID,
            row: 22,
            scrolled: false,
            sep_char: String::new(),
            zindex: 200,
            compindex: 1,
        },
        UiEvent::GridCursorGoto {
            grid: MESSAGE_GRID,
            row: 1,
            col: 0,
        },
        UiEvent::Flush,
    ]);
    assert!(sent_inputs(&update(&mut m, prompt)).is_empty());
    assert!(matches!(m.focus(), Focus::Engine), "{:?}", m.focus());
    let released = update(&mut m, opened_in(generation, TREE_WIN));
    assert_eq!(sent_inputs(&released), ["x"], "held to the bound");
}

/// nvim's answer to an open from a windowed sidebar can arrive ahead of the
/// redraw that moves the cursor out of the sidebar, and the keys behind
/// the open wait for that redraw, for each sidebar kind and each way the
/// open is asked for: the tree's own `<CR>` and a picker over the sidebar.
#[test]
fn keys_behind_an_open_from_a_windowed_sidebar_wait_for_the_cursor_to_leave_it() {
    let picker_over = |m: &mut Model| {
        let _ = update(
            m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "picker".to_string(),
                verb: "files".to_string(),
            },
        );
        let generation = m.picker_mut().expect("the picker opens").generation();
        let _ = update(
            m,
            Msg::PickerResults {
                generation,
                items: vec![crate::native::picker::PickerItem::new("a.rs")],
            },
        );
    };
    let cases = [
        ("tree", focused_windowed_tree as fn() -> Model, false),
        ("tree, picker", focused_windowed_tree, true),
        (
            "notifications, picker",
            focused_windowed_notifications,
            true,
        ),
        ("agent, picker", focused_windowed_agent, true),
    ];
    for (name, start, picker) in cases {
        let mut m = start();
        if picker {
            picker_over(&mut m);
        }
        let generation = update(&mut m, key("<CR>"))
            .iter()
            .find_map(|effect| match effect {
                Effect::Rpc(RpcCall::OpenPicked { generation, .. }) => Some(*generation),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{name}: no open"));
        assert!(sent_inputs(&update(&mut m, key("x"))).is_empty(), "{name}");
        let answered = update(&mut m, opened_in(generation, EDITOR_WIN));
        assert!(sent_inputs(&answered).is_empty(), "{name}: {answered:?}");
        let released = update(&mut m, cursor_to(2));
        assert_eq!(sent_inputs(&released), ["x"], "{name}: {released:?}");
    }
}

/// The tree drawn over the editor closes on `<CR>` and opens the file in
/// the window beneath it, with the same hold.
#[test]
fn a_file_opened_from_the_tree_overlay_closes_it_and_holds_the_keys_behind_it() {
    let (mut m, _) = model_with_open_tree();
    let scan = m.tree_mut().expect("the tree").generation();
    let _ = update(
        &mut m,
        Msg::TreeScanResult {
            generation: scan,
            entries: vec![crate::native::tree::TreeEntry::new("a.rs".into(), false, 0)],
        },
    );
    let (path, claimed, generation) = tree_open(&update(&mut m, key("<CR>")));
    assert!(path.ends_with("a.rs"), "{path}");
    assert!(claimed.is_empty(), "{claimed:?}");
    assert!(m.tree_mut().is_none(), "the tree overlay stayed open");
    assert!(sent_inputs(&update(&mut m, key("x"))).is_empty());
    let released = update(&mut m, Msg::SubmitHoldExpired { generation });
    assert_eq!(sent_inputs(&released), ["x"], "{released:?}");
}

/// A picker's open names every window view claims, so nvim opens the file
/// outside each sidebar, for each sidebar kind, and names none over an
/// ordinary window.
#[test]
fn a_file_chosen_over_a_windowed_sidebar_names_the_windows_view_claims() {
    let cases = [
        (
            "tree",
            focused_windowed_tree as fn() -> Model,
            vec![TREE_WIN],
        ),
        (
            "notifications",
            focused_windowed_notifications,
            vec![NOTIFICATIONS_WIN],
        ),
        ("agent", focused_windowed_agent, vec![AGENT_WIN]),
        ("no sidebar", model, Vec::new()),
    ];
    for (name, start, claims) in cases {
        let mut m = start();
        let _ = update(
            &mut m,
            Msg::FeatureInvoke {
                generation: None,
                feature: "picker".to_string(),
                verb: "files".to_string(),
            },
        );
        let generation = m.picker_mut().expect("the picker opens").generation();
        let _ = update(
            &mut m,
            Msg::PickerResults {
                generation,
                items: vec![crate::native::picker::PickerItem::new("a.rs")],
            },
        );
        let effects = update(&mut m, key("<CR>"));
        let sent = effects.iter().find_map(|effect| match effect {
            Effect::Rpc(RpcCall::OpenPicked { claimed, .. }) => Some(claimed.clone()),
            _ => None,
        });
        assert_eq!(sent, Some(claims), "{name}: {effects:?}");
    }
}

#[test]
fn a_windowed_tree_edge_drag_moves_its_share_and_its_window() {
    let mut m = focused_windowed_tree();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 2,
                width: 55,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 25,
                width: 55,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    assert!(update(&mut m, click(3, 24)).is_empty());
    let effects = update(&mut m, mouse("drag", 3, 32));
    assert_eq!(m.tree_width_pct, 40, "8 of 80 columns are 10 percent");
    let cells = crate::native::geometry::share(80, 40);
    assert_eq!(window_widths(&effects), [(TREE_WIN.0, Some(cells), None)]);
}

/// A re-enter of an already-open windowed tree -- the open chunk's
/// `is_ours(live)` branch, which hands back the same window -- never gets
/// a fresh `win_pos` from nvim, since the window's position has not moved.
/// `native_window_opened` has to notice that and clear `pending_open`
/// itself, or the flag sticks set for the rest of the session with nothing
/// left to clear it.
#[test]
fn a_reenter_of_an_already_placed_tree_window_clears_pending_with_no_new_win_pos() {
    use crate::native::geometry::NativeSurface;

    let mut m = focused_windowed_tree();
    assert!(
        !m.surfaces.pending_open(NativeSurface::Tree),
        "the fixture's own open must already be settled before the re-enter"
    );

    // the same call `open_native_window` issues on a second toggle: a
    // fresh generation, and `pending` set exactly as a genuine new open
    // sets it
    let generation = m.surfaces.next_generation(NativeSurface::Tree);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Tree,
            win: TREE_WIN,
        },
    );

    assert!(
        !m.surfaces.pending_open(NativeSurface::Tree),
        "a re-enter that names the window already placed for this surface \
         must clear pending_open itself, since no win_pos is coming to do it"
    );
}

/// A ring step away and back opens the surface twice before either reply
/// lands: the first call's own reply arrives after a second one is already
/// in flight for the same window. `native_window_opened` must never close
/// a window a still-pending open may hand back.
#[test]
fn a_stale_reply_during_a_pending_reopen_closes_nothing() {
    use crate::native::geometry::NativeSurface;

    let mut m = focused_windowed_tree();
    let stale = m.surfaces.generation(NativeSurface::Tree);
    m.surfaces.cancel_pending_open(NativeSurface::Tree);
    let _ = m.surfaces.next_generation(NativeSurface::Tree);

    let effects = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: stale,
            surface: NativeSurface::Tree,
            win: TREE_WIN,
        },
    );

    assert!(
        effects.is_empty(),
        "a stale reply landing while its surface's reopen is still in \
         flight must close nothing the reopen may still want: {effects:?}"
    );
}

/// `tree focus` re-enters the tree's window (a fresh open call, answered
/// with the same handle) and a toggle closes it again before that reply
/// lands. The close has to retire the in-flight open as well, or the
/// late reply reads as current and reclaims the handle the close just gave
/// up.
#[test]
fn closing_a_windowed_tree_with_a_reopen_in_flight_retires_that_reopen_too() {
    use crate::native::geometry::NativeSurface;

    let mut m = focused_windowed_tree();
    let in_flight = opened_generation(&update(&mut m, tree_focus()));

    let _ = update(&mut m, tree_toggle());
    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "the close must release the claim it just sent CloseNativeWindow for"
    );

    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: in_flight,
            surface: NativeSurface::Tree,
            win: TREE_WIN,
        },
    );

    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "the reopen's reply landing after its own close must not reclaim \
         the handle the close already released"
    );
}

#[test]
fn a_flush_whose_cursor_grid_is_the_tree_pane_focuses_the_tree() {
    let m = focused_windowed_tree();
    assert_eq!(
        m.focus(),
        Focus::Pane(crate::native::geometry::NativeSurface::Tree),
        "the cursor sitting in the tree's own pane did not name the tree"
    );
}

/// A key typed while the tree's window is being opened waits for nvim to
/// place it, and the tree answers it then. nvim would read it in the
/// window's scratch buffer, which takes no text.
#[test]
fn a_key_typed_before_the_tree_window_is_placed_waits_for_it() {
    let mut m = windowed_tree_model();
    let effects = update(&mut m, tree_toggle());
    let scan = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::TreeScan { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("opening the tree must issue its scan");
    let _ = update(
        &mut m,
        Msg::TreeScanResult {
            generation: scan,
            entries: vec![
                crate::native::tree::TreeEntry::new("a.rs".into(), false, 0),
                crate::native::tree::TreeEntry::new("b.rs".into(), false, 0),
            ],
        },
    );
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    assert_eq!(m.focus(), Focus::Engine, "focus moved before nvim said so");
    let effects = update(&mut m, key("<Down>"));
    assert!(
        meta_inputs(&effects).is_empty(),
        "a key pressed before the window was placed reached nvim: {effects:?}"
    );
    assert!(m.submit_hold.is_holding(), "the key was not held");
    let before = m
        .tree_mut()
        .and_then(|tree| tree.view().selected)
        .unwrap_or(0);
    let effects = update(&mut m, tree_window_placed());
    assert!(
        meta_inputs(&effects).is_empty(),
        "the held key reached nvim once the tree was placed: {effects:?}"
    );
    let after = m
        .tree_mut()
        .and_then(|tree| tree.view().selected)
        .unwrap_or(before);
    assert_ne!(after, before, "the held key never reached the tree");
}

#[test]
fn a_key_folded_after_it_reaches_the_tree() {
    let mut m = focused_windowed_tree();
    let before = m
        .tree_mut()
        .and_then(|tree| tree.view().selected)
        .unwrap_or(0);
    let effects = update(&mut m, key("<Down>"));
    assert!(
        effects.is_empty(),
        "a key the tree answers still reached the engine: {effects:?}"
    );
    let after = m
        .tree_mut()
        .and_then(|tree| tree.view().selected)
        .unwrap_or(before);
    assert_ne!(after, before, "the tree did not move its selection");
}

#[test]
fn a_flush_leaves_an_open_overlays_focus_alone() {
    let mut m = focused_windowed_tree();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    drop(effects);
    let picker = match m.focus() {
        Focus::Native(id) => id,
        other => panic!("the picker did not take focus: {other:?}"),
    };
    let _ = update(&mut m, tree_window_placed());
    assert_eq!(
        m.focus(),
        Focus::Native(picker),
        "a flush took focus away from an open overlay"
    );
    // and with the cursor left in an ordinary window, the overlay still
    // owns the keyboard
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(m.focus(), Focus::Native(picker));
}

#[test]
fn esc_in_the_windowed_tree_focuses_the_previous_window() {
    let mut m = focused_windowed_tree();
    let effects = update(&mut m, key("<Esc>"));
    assert!(
        matches!(
            &effects[..],
            [
                Effect::Rpc(RpcCall::FocusPreviousWindow),
                Effect::Rpc(RpcCall::ConfirmWindowLeave)
            ]
        ),
        "<Esc> in a windowed tree did something other than leave its window: {effects:?}"
    );
    assert!(
        m.tree_mut().is_some(),
        "<Esc> took the tile down with the focus"
    );
}

#[test]
fn leader_e_from_inside_the_windowed_tree_closes_it() {
    let mut m = focused_windowed_tree();
    let effects = update(&mut m, tree_toggle());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == TREE_WIN.0
        )),
        "the toggle did not close the window it was pressed in: {effects:?}"
    );
    assert!(
        m.tree_mut().is_none(),
        "the tree's state outlived its window"
    );
}

/// nvim can refuse the close: `:only` from inside the tree leaves its
/// window the last one and `nvim_win_close` answers E444, so no `win_close`
/// follows. The keypress still has to leave the model consistent, because
/// nothing else is coming.
#[test]
fn a_failed_window_close_still_releases_the_claim() {
    let mut m = focused_windowed_tree();
    let effects = update(&mut m, tree_toggle());

    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "the handle stayed claimed for the rest of the session"
    );
    assert!(
        m.tree_mut().is_none(),
        "the tree's state outlived the close"
    );
    assert_eq!(
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::TreeClose))
            .count(),
        1,
        "the scan worker was not told exactly once: {effects:?}"
    );
}

/// nvim answers `CloseNativeWindow` with a `win_close` of its own, which
/// arrives after view has already taken the tree down. The second pass has
/// to be a no-op: a second `TreeClose` would cancel the scan of whatever
/// tree the next `<leader>e` has opened by then.
#[test]
fn the_win_close_after_a_user_close_releases_nothing_twice() {
    let mut m = focused_windowed_tree();
    let closing = update(&mut m, tree_toggle());
    assert_eq!(
        closing
            .iter()
            .filter(|effect| matches!(effect, Effect::TreeClose))
            .count(),
        1,
        "the keypress itself told the scan worker once: {closing:?}"
    );

    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: TREE_GRID },
            UiEvent::GridDestroy { grid: TREE_GRID },
            UiEvent::Flush,
        ]),
    );

    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::TreeClose)),
        "nvim's own close of the window told the scan worker a second \
         time: {effects:?}"
    );
    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "the claim survived the close view asked for"
    );
}

/// `<leader>e` pressed outside a tree standing in its own window closes
/// it, as it does inside it.
#[test]
fn leader_e_from_elsewhere_opens_or_closes_it() {
    let mut m = windowed_tree_model();
    let effects = update(&mut m, tree_toggle());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::OpenNativeWindow {
                surface: crate::native::geometry::NativeSurface::Tree,
                split: crate::msg::WinSplit::Left,
                size: 30,
                ..
            })
        )),
        "the first press did not ask for a window: {effects:?}"
    );
    assert!(m.tree_mut().is_some(), "the first press opened no tree");
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    let _ = update(&mut m, tree_window_placed());
    // the cursor moves back to the buffer, and the key is pressed there
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let effects = update(&mut m, tree_toggle());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == TREE_WIN.0
        )),
        "a press from outside a standing tree did not close it: {effects:?}"
    );
    assert!(m.tree_mut().is_none(), "the tree outlived the press");
}

/// `:View tree focus` puts the keys in a tree standing in its own window
/// without scanning it again, and opens a closed one.
#[test]
fn tree_focus_enters_a_standing_tree_and_opens_a_closed_one() {
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, key("<Esc>"));
    let effects = update(&mut m, tree_focus());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::OpenNativeWindow { enter: true, .. })
        )),
        "focus did not enter the standing tree: {effects:?}"
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::TreeScan { .. })),
        "the standing tree was re-scanned as though it had just opened: {effects:?}"
    );

    let mut m = windowed_tree_model();
    let effects = update(&mut m, tree_focus());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::OpenNativeWindow { enter: true, .. })
        )),
        "focus did not open a closed tree: {effects:?}"
    );
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::TreeScan { .. })),
        "the tree focus opened was never scanned: {effects:?}"
    );
}

/// `:View tree focus` under the floating tree raises a standing one and
/// opens a closed one, and the toggle closes it from anywhere.
#[test]
fn tree_focus_raises_a_floating_tree() {
    let mut m = model();
    let _ = update(&mut m, tree_focus());
    assert!(m.tree_mut().is_some(), "focus opened no floating tree");
    let effects = update(&mut m, tree_focus());
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::TreeScan { .. })),
        "focus on a standing tree scanned it again: {effects:?}"
    );
    assert!(m.tree_mut().is_some(), "focus closed the standing tree");
    let _ = update(&mut m, tree_toggle());
    assert!(m.tree_mut().is_none(), "the toggle left the tree open");
}

/// `[ui.surfaces.tree] anchor` is read under the default placement too:
/// the table promises an edge, and the float opened at the left whatever
/// the file said.
#[test]
fn the_overlay_tree_sits_at_its_configured_anchor() {
    let mut m = model();
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Tree,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Overlay,
            crate::native::geometry::Anchor::Right,
            30,
        ),
    );
    let _ = update(&mut m, tree_toggle());
    let tree = m
        .overlays()
        .iter()
        .find(|overlay| matches!(overlay.kind, OverlayKind::Tree(_)))
        .expect("the toggle opens a tree");
    assert_eq!(
        tree.geometry.anchor,
        crate::native::geometry::Anchor::Right,
        "the float opened at the left with the table naming the right"
    );
}

/// The same under a blocking prompt, which takes the other branch of the
/// open and carried its own hard-coded anchor.
#[test]
fn the_overlay_tree_under_a_prompt_sits_at_its_configured_anchor() {
    let mut m = model();
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Tree,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Overlay,
            crate::native::geometry::Anchor::Right,
            30,
        ),
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::MsgShow {
            kind: "confirm".into(),
            content: vec![(0, "Save changes?".into())],
            replace_last: false,
        }]),
    );
    let _ = update(&mut m, tree_toggle());
    let tree = m
        .overlays()
        .iter()
        .find(|overlay| matches!(overlay.kind, OverlayKind::Tree(_)))
        .expect("the toggle opens a tree under the prompt");
    assert_eq!(
        tree.geometry.anchor,
        crate::native::geometry::Anchor::Right,
        "the float opened beneath the prompt at the left"
    );
}

/// A resize key in the tree's own window reaches nvim: the float re-widths
/// its own box, but a window's geometry is nvim's, so the stepped share
/// has to be carried there as cells.
#[test]
fn a_resize_key_in_the_windowed_tree_resizes_its_window() {
    let mut m = focused_windowed_tree();
    let before = m.tree_width_pct;
    let effects = update(&mut m, key("<S-Right>"));
    assert_ne!(m.tree_width_pct, before, "the key stepped no share at all");
    let cells =
        crate::native::geometry::share(m.engine.grids().global().size().0, m.tree_width_pct).max(1);
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::SetWindowSize {
                win,
                width: Some(width),
                height: None,
                ..
            })] if *win == TREE_WIN.0 && *width == cells
        ),
        "the resize reached no window: {effects:?}"
    );
    assert_eq!(
        m.surfaces
            .layout(crate::native::geometry::NativeSurface::Tree)
            .size,
        m.tree_width_pct,
        "a reopen would come back at the width the user left behind"
    );
}

/// nvim closing the tree's window from its own side (`:q` in it, `<C-w>c`,
/// `:only` from elsewhere) reaches view as `win_close` and `grid_destroy`
/// and nothing else. Unhandled, the tree's state stayed on the stack
/// invisible and its scan worker kept walking.
#[test]
fn an_nvim_side_close_of_the_tree_window_releases_it() {
    let mut m = focused_windowed_tree();
    assert!(m.tree_mut().is_some(), "the fixture opens a tree");
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: TREE_GRID },
            UiEvent::GridDestroy { grid: TREE_GRID },
            UiEvent::Flush,
        ]),
    );
    assert!(
        m.tree_mut().is_none(),
        "the tree's state outlived its window"
    );
    assert_eq!(
        m.focus(),
        Focus::Engine,
        "the keyboard stayed in a window nvim closed"
    );
    let closes = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::TreeClose))
        .count();
    assert_eq!(
        closes, 1,
        "the scan worker was told {closes} times, not once: {effects:?}"
    );
}

/// The next `<leader>e` after such a close opens a fresh tree, with the
/// scan its first frame needs, and claims exactly one window.
#[test]
fn reopening_after_an_nvim_close_rescans_and_claims_once() {
    let mut m = focused_windowed_tree();
    assert_eq!(
        m.engine.grids().native_claims(),
        1,
        "the fixture opens one window for the tree"
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: TREE_GRID },
            UiEvent::GridDestroy { grid: TREE_GRID },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "the handle nvim closed is still claimed, so the next window nvim \
         gives that number reads as view's own surface"
    );
    let effects = update(&mut m, tree_toggle());
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::TreeScan { .. })),
        "the reopened tree showed a listing as old as the first open: {effects:?}"
    );
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: crate::events::WinHandle(TREE_WIN.0 + 1),
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: TREE_GRID,
                width: 24,
                height: 24,
            },
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: crate::events::WinHandle(TREE_WIN.0 + 1),
                startrow: 0,
                startcol: 0,
                width: 24,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(
        m.engine
            .grids()
            .native_window(crate::native::geometry::NativeSurface::Tree),
        Some(crate::events::WinHandle(TREE_WIN.0 + 1)),
        "the reopened window is not the one the tree is drawn into"
    );
    assert_eq!(
        m.engine.grids().native_claims(),
        1,
        "the reopen left view holding two claims for one sidebar"
    );
}

/// A buffer nvim put in the window the tree was drawn into takes the
/// window with it. The pane goes back to an ordinary window, the claim
/// goes, and the tree's state goes, so the person sees the file they
/// opened.
#[test]
fn a_foreign_buffer_in_the_trees_window_releases_the_pane() {
    let mut m = focused_windowed_tree();
    assert_eq!(
        m.engine.grids().native_claims(),
        1,
        "the fixture opens one window for the tree"
    );

    let effects = update(
        &mut m,
        Msg::NativeWindowTaken {
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );

    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "view still holds the window nvim gave to a file"
    );
    assert_eq!(
        m.engine.grids().native_surface(GridId(TREE_GRID)),
        None,
        "the pane still paints the tree over the person's own buffer"
    );
    assert_eq!(
        m.focus(),
        Focus::Engine,
        "keys still reach the tree while the cursor sits in a file"
    );
    assert_eq!(
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::TreeClose))
            .count(),
        1,
        "the tree's own state outlived its window: {effects:?}"
    );
    assert!(m.tree_mut().is_none(), "the tree is still open");

    let after = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: TREE_GRID },
            UiEvent::GridDestroy { grid: TREE_GRID },
            UiEvent::Flush,
        ]),
    );
    assert!(
        !after
            .iter()
            .any(|effect| matches!(effect, Effect::TreeClose)),
        "the window's own close closed the tree a second time: {after:?}"
    );
}

/// The cursor a windowed surface leaves in nvim sits in the scratch buffer
/// that window shows, which is `modifiable = false`, so the paste that
/// reached the engine landed in no buffer at all. The surface answers it
/// the way it does when it floats.
#[test]
fn a_paste_into_the_windowed_tree_reaches_no_buffer() {
    let mut m = focused_windowed_tree();
    m.dirty = false;

    let effects = update(&mut m, Msg::Paste("pasted text".into()));

    assert!(
        rpc_calls(&effects).is_empty(),
        "the paste went to the engine, which has the tree's own scratch \
         buffer under the cursor: {effects:?}"
    );
    assert!(
        visible_texts(&m)
            .iter()
            .any(|line| line == NO_TEXT_INPUT_NOTICE),
        "the windowed tree answered a paste differently from the floating \
         one: {:?}",
        visible_texts(&m)
    );
}

// --- the windowed agent panel -----------------------------------------

/// The handle nvim answers the agent panel's open with, in these tests.
const AGENT_WIN: crate::events::WinHandle = crate::events::WinHandle(5353);

/// The grid nvim draws the agent panel's scratch buffer into.
const AGENT_GRID: u64 = 8;

/// A trusted model whose agent panel opens as a window of its own.
fn windowed_agent_model() -> Model {
    let mut m = model();
    m.ai_trusted = true;
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            crate::native::geometry::Anchor::Right,
            30,
        ),
    );
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    m
}

/// The `<leader>ai` verb, as the mapping sends it.
fn agent_toggle() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "ai".to_string(),
        verb: "toggle".to_string(),
    }
}

/// nvim placing the agent panel's window and putting the cursor in it,
/// which is the whole of what makes a windowed surface focused.
fn agent_window_placed() -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: AGENT_GRID,
            width: 24,
            height: 24,
        },
        UiEvent::WinPos {
            grid: AGENT_GRID,
            win: AGENT_WIN,
            startrow: 0,
            startcol: 56,
            width: 24,
            height: 24,
        },
        UiEvent::GridCursorGoto {
            grid: AGENT_GRID,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ])
}

/// A model with the agent panel open in its own window and the cursor
/// inside it.
fn focused_windowed_agent() -> Model {
    let mut m = windowed_agent_model();
    let effects = update(&mut m, agent_toggle());
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );
    let _ = update(&mut m, agent_window_placed());
    m
}

#[test]
fn a_flush_whose_cursor_grid_is_the_agent_pane_focuses_the_agent() {
    let m = focused_windowed_agent();
    assert_eq!(
        m.focus(),
        Focus::Pane(crate::native::geometry::NativeSurface::Agent),
        "the cursor sitting in the agent panel's own pane did not name it"
    );
}

/// The agent naming itself retitles a windowed panel's tile, so the frame
/// that follows repaints both of its edge rows. nvim sends nothing for an
/// edge row, and a frame clipped to the rows nvim did send leaves the
/// configured name standing in the title.
#[test]
fn the_agent_naming_itself_repaints_the_windowed_panel_title_row() {
    let mut m = focused_windowed_agent();
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    let slot = m
        .engine
        .grids()
        .window_filled(AGENT_WIN)
        .expect("placed agent window");
    let [top, bottom] = m.look.edge_rows(slot);
    let ready = |name: &str| {
        Msg::Ai(crate::native::ai_event::AiEvent::SessionReady {
            session_id: "s-1".to_string(),
            agent: Some(name.to_string()),
        })
    };
    let _ = m.take_paint_damage();
    let _ = update(&mut m, ready("Stub"));
    let rows = m.take_paint_damage().rows;
    for (edge, row) in [("title", top), ("bottom", bottom)] {
        assert!(
            rows.contains(&row),
            "the panel's {edge} row {row} was left undamaged: {rows:?}"
        );
    }
    let _ = update(&mut m, ready("Stub"));
    assert!(
        m.take_paint_damage().rows.is_empty(),
        "the same name repainted the frame edges"
    );
}

#[test]
fn esc_in_the_windowed_agent_panel_focuses_the_previous_window() {
    let mut m = focused_windowed_agent();
    let effects = update(&mut m, key("<Esc>"));
    assert!(
        matches!(
            &effects[..],
            [
                Effect::Rpc(RpcCall::FocusPreviousWindow),
                Effect::Rpc(RpcCall::ConfirmWindowLeave)
            ]
        ),
        "<Esc> in a windowed agent panel did something other than leave its \
         window: {effects:?}"
    );
    assert!(
        m.ai_panel_overlay_open(),
        "<Esc> took the tile down with the focus"
    );
}

/// `<leader>ai` pressed outside an agent panel standing in its own window
/// closes it, the way it does inside it. `ai focus` is the verb that
/// enters it.
#[test]
fn leader_ai_from_outside_the_windowed_agent_panel_closes_it() {
    let mut m = focused_windowed_agent();
    let _ = update(&mut m, key("<Esc>"));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(m.focus(), Focus::Engine);
    let effects = update(&mut m, agent_toggle());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == AGENT_WIN.0
        )),
        "a press from outside the panel did not close it: {effects:?}"
    );
    assert!(!m.ai_panel_overlay_open(), "the panel outlived the press");
}

#[test]
fn leader_ai_from_inside_the_windowed_agent_panel_closes_it() {
    let mut m = focused_windowed_agent();
    let effects = update(&mut m, agent_toggle());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == AGENT_WIN.0
        )),
        "the toggle did not close the window it was pressed in: {effects:?}"
    );
    assert!(
        !m.ai_panel_overlay_open(),
        "the panel's tile outlived its window"
    );
    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "the handle stayed claimed for the rest of the session"
    );
}

/// A paste that lands with the cursor in the agent panel's own window
/// reaches its composer, the same as a paste into the floating, entered
/// panel does -- the overlay never claims focus while windowed (see
/// `Model::draws_as_overlay`'s doc), so this only holds if `Msg::Paste`
/// routes a windowed pane's text delivery independently of
/// `focused_overlay_mut`.
#[test]
fn a_paste_into_the_windowed_agent_panel_reaches_its_composer() {
    let mut m = focused_windowed_agent();
    m.dirty = false;

    let effects = update(&mut m, Msg::Paste("hello agent".into()));

    assert!(
        rpc_calls(&effects).is_empty(),
        "the paste reached the engine instead of the composer: {effects:?}"
    );
    assert_eq!(
        m.ai_panel().input(),
        "hello agent",
        "the windowed panel's composer did not receive the pasted text"
    );
}

/// The pending-permission `<Esc>` (cancel the request) still answers first,
/// ahead of the windowed pane's own "leave the window" reinterpretation --
/// the two keys mean different things and only one of them is a window
/// command.
#[test]
fn esc_with_a_pending_permission_still_cancels_it_when_windowed() {
    let mut m = focused_windowed_agent();
    m.ai_panel_mut().pending_permission = Some(crate::native::ai_panel::PermissionPrompt::new(
        1,
        "call_1",
        Some("run a command".to_string()),
        None,
        vec![],
    ));
    m.note_frame_painted();

    let effects = update(&mut m, key("<Esc>"));

    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::FocusPreviousWindow))),
        "a pending permission's <Esc> left the window instead of \
         cancelling the request: {effects:?}"
    );
    assert!(
        m.ai_panel().pending_permission.is_none(),
        "the request was not cancelled"
    );
}

/// A taken report parked behind a full channel can reach the model after
/// the tree was closed and opened again. It names the window the tree no
/// longer holds, so the reopened tree keeps its window.
#[test]
fn a_taken_report_for_a_window_the_tree_no_longer_holds_releases_nothing() {
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, tree_toggle());
    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "the toggle closed the tree"
    );
    let effects = update(&mut m, tree_toggle());
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: crate::events::WinHandle(TREE_WIN.0 + 1),
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: TREE_GRID,
                width: 24,
                height: 24,
            },
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: crate::events::WinHandle(TREE_WIN.0 + 1),
                startrow: 0,
                startcol: 0,
                width: 24,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(
        m.engine
            .grids()
            .native_window(crate::native::geometry::NativeSurface::Tree),
        Some(crate::events::WinHandle(TREE_WIN.0 + 1)),
        "the reopened tree claims its window"
    );
    let _ = update(
        &mut m,
        Msg::NativeWindowTaken {
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    assert_eq!(
        m.engine
            .grids()
            .native_window(crate::native::geometry::NativeSurface::Tree),
        Some(crate::events::WinHandle(TREE_WIN.0 + 1)),
        "a report for the closed window released the reopened one"
    );
}

/// nvim gives the agent panel's window to something else -- a `:edit`, a
/// quickfix jump -- and view hears only that the window is no longer the
/// panel's. The session in `Model::ai_panel` survives, matching
/// `native_window_closed`'s doc for every surface but the tree.
#[test]
fn native_window_taken_from_the_agent_panel_leaves_its_session_untouched() {
    let mut m = focused_windowed_agent();
    let transcript_len_before = m.ai_panel().transcript.len();

    let effects = update(
        &mut m,
        Msg::NativeWindowTaken {
            surface: crate::native::geometry::NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );

    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "view still holds the window nvim gave to something else"
    );
    assert!(
        !m.ai_panel_overlay_open(),
        "the panel's tile outlived its window"
    );
    assert_eq!(
        m.ai_panel().transcript.len(),
        transcript_len_before,
        "the agent session was torn down by a window it merely lost"
    );
    assert!(
        effects.is_empty(),
        "the agent panel issues no TreeClose-shaped effect of its own: \
         {effects:?}"
    );
}

/// Two surfaces windowed on the same anchor must not fight over the
/// registry's one claim slot: opening the second must leave the first's
/// claim and window handle standing, which is the whole of what view owes
/// the Lua stacking already generic across every surface and split axis
/// (`crates/view-engine/src/nvim_api/native_window.rs`'s `is_ours`/close
/// arms) -- the actual left-to-right order on screen is nvim's `:split`
/// decision, outside what this crate computes.
#[test]
fn two_sidebars_on_one_edge_stack_vertically_when_windowed() {
    let mut m = windowed_tree_model();
    m.ai_trusted = true;
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            crate::native::geometry::Anchor::Left,
            30,
        ),
    );

    let tree_effects = update(&mut m, tree_toggle());
    let tree_generation = opened_generation(&tree_effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: tree_generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    let _ = update(&mut m, tree_window_placed());

    let agent_effects = update(&mut m, agent_toggle());
    let agent_generation = opened_generation(&agent_effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: agent_generation,
            surface: crate::native::geometry::NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );
    let _ = update(&mut m, agent_window_placed());

    assert_eq!(
        m.engine.grids().native_claims(),
        2,
        "opening the second same-edge surface must not release the first's claim"
    );
    assert_eq!(
        m.engine
            .grids()
            .native_window(crate::native::geometry::NativeSurface::Tree),
        Some(TREE_WIN),
        "the tree's window handle was lost when the agent panel opened beside it"
    );
    assert_eq!(
        m.engine
            .grids()
            .native_window(crate::native::geometry::NativeSurface::Agent),
        Some(AGENT_WIN)
    );
    for effects in [&tree_effects, &agent_effects] {
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Rpc(RpcCall::OpenNativeWindow {
                    split: crate::msg::WinSplit::Left,
                    ..
                })
            )),
            "a surface anchored left must ask nvim to split toward that edge: {effects:?}"
        );
    }
}

const NOTIFICATIONS_WIN: crate::events::WinHandle = crate::events::WinHandle(6464);

/// nvim's own grid id for the notification stream's pane in the fixtures
/// below.
const NOTIFICATIONS_GRID: u64 = 9;

/// A model with the notification stream configured windowed, sized and
/// resized once so a window can actually be requested.
fn windowed_notifications_model() -> Model {
    let mut m = model();
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Notifications,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            crate::native::geometry::Anchor::Left,
            30,
        ),
    );
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    m
}

/// The `<leader>fm`/`:View notifications history` verb, as the mapping
/// sends it.
fn notifications_toggle() -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "notifications".to_string(),
        verb: "history".to_string(),
    }
}

/// nvim placing the notification stream's window and putting the cursor in
/// it, which is the whole of what makes a windowed surface focused.
fn notifications_window_placed() -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: NOTIFICATIONS_GRID,
            width: 24,
            height: 24,
        },
        UiEvent::WinPos {
            grid: NOTIFICATIONS_GRID,
            win: NOTIFICATIONS_WIN,
            startrow: 0,
            startcol: 0,
            width: 24,
            height: 24,
        },
        UiEvent::GridCursorGoto {
            grid: NOTIFICATIONS_GRID,
            row: 0,
            col: 0,
        },
        UiEvent::Flush,
    ])
}

/// A model with the notification stream open in its own window and the
/// cursor inside it.
fn focused_windowed_notifications() -> Model {
    let mut m = windowed_notifications_model();
    let effects = update(&mut m, notifications_toggle());
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Notifications,
            win: NOTIFICATIONS_WIN,
        },
    );
    let _ = update(&mut m, notifications_window_placed());
    m
}

#[test]
fn a_flush_whose_cursor_grid_is_the_notifications_pane_focuses_the_stream() {
    let m = focused_windowed_notifications();
    assert_eq!(
        m.focus(),
        Focus::Pane(crate::native::geometry::NativeSurface::Notifications),
        "the cursor sitting in the stream's own pane did not name it"
    );
}

#[test]
fn leader_fm_from_inside_the_windowed_stream_closes_it() {
    let mut m = focused_windowed_notifications();
    let effects = update(&mut m, notifications_toggle());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::CloseNativeWindow { win }) if *win == NOTIFICATIONS_WIN.0
        )),
        "the toggle did not close the window it was pressed in: {effects:?}"
    );
    assert!(
        m.overlays()
            .iter()
            .all(|overlay| !matches!(overlay.kind, OverlayKind::MessageHistory(_))),
        "the stream's state outlived its window"
    );
    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "the handle stayed claimed for the rest of the session"
    );
}

/// The stream reuses `MessageHistoryState`, the same state a floating
/// `<leader>fm` opens, so `HISTORY_KEYS`' own dispatch answers every one of
/// them inside the windowed pane -- proving the routing
/// (`Focus::Pane(Notifications)` -> `notifications_pane_key` ->
/// `message_history_key`). The dispatch table itself is
/// `every_documented_history_key_answers_a_real_keystroke`'s, for the
/// floating placement.
#[test]
fn every_history_key_works_inside_the_windowed_stream() {
    for (key, what) in crate::update::surfaces::HISTORY_KEYS {
        let mut m = windowed_notifications_model();
        let _ = m
            .engine
            .messages
            .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
        for i in 0..40 {
            let family = format!("view: line {i} ");
            let _ = m
                .engine
                .record_native_notice_once(&family, format!("{family}is standing."));
        }
        let effects = update(&mut m, notifications_toggle());
        let generation = opened_generation(&effects);
        let _ = update(
            &mut m,
            Msg::NativeWindowOpened {
                generation,
                surface: crate::native::geometry::NativeSurface::Notifications,
                win: NOTIFICATIONS_WIN,
            },
        );
        let _ = update(&mut m, notifications_window_placed());
        assert_eq!(
            m.focus(),
            Focus::Pane(crate::native::geometry::NativeSurface::Notifications),
            "the fixture must land in the stream's own pane for this to prove \
             the windowed routing"
        );

        let _ = press(&mut m, "<C-d>");
        let before = history_view(&m).selected;
        m.dirty = false;

        let mut effects = Vec::new();
        for notation in real_key_events(key) {
            effects = press(&mut m, notation);
        }

        let after = history_selected(&m);
        assert!(
            before != after || !effects.is_empty() || m.dirty,
            "`{key}` ({what}) is documented but does nothing when pressed \
             inside the windowed stream"
        );
    }
}

/// The transient toast timer, which is what an unread notice's own
/// dismissal clock is, freezes the instant the reader's cursor lands in the
/// stream -- the same effect the manual pause key has, driven by focus.
#[test]
fn focus_in_the_stream_pauses_the_transient_timer() {
    let mut m = windowed_notifications_model();
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    let effects = update(&mut m, notifications_toggle());
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Notifications,
            win: NOTIFICATIONS_WIN,
        },
    );
    let _ = update(&mut m, notifications_window_placed());
    assert_eq!(
        m.focus(),
        Focus::Pane(crate::native::geometry::NativeSurface::Notifications)
    );
    assert!(
        m.engine.messages.paused(),
        "entering the stream's pane must hold the toast stack open"
    );

    let effects = update(
        &mut m,
        Msg::ColorSchemeMissing {
            name: "nonesuch".to_string(),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ScheduleToastExpiry { .. })),
        "a notice raised while the stream holds focus must not get a dismissal \
         timer: {effects:?}"
    );
}

/// The other half of the pause: leaving the stream's pane re-arms the timer,
/// the same as an explicit unpause would, so a notice does not sit frozen
/// forever because a reader once looked at it.
#[test]
fn leaving_the_stream_rearms_it() {
    let mut m = focused_windowed_notifications();
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    assert!(m.engine.messages.paused());

    // the cursor leaves the stream's pane for the engine's own grid
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: GLOBAL_GRID.0,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    drop(effects);
    assert_eq!(m.focus(), Focus::Engine);
    assert!(
        !m.engine.messages.paused(),
        "leaving the stream must drop the hold it put on the stack"
    );

    let effects = update(
        &mut m,
        Msg::ColorSchemeMissing {
            name: "nonesuch".to_string(),
        },
    );
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::ScheduleToastExpiry { .. })),
        "a notice raised after leaving the stream must get a real dismissal \
         timer: {effects:?}"
    );
}

/// The picker paints over the toast stack, so a notice raised while it is
/// open gets no dismissal timer, and closing the picker gives it a whole
/// one.
#[test]
fn a_notice_raised_under_the_picker_waits_for_it_to_close() {
    let mut m = model();
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: "files".to_string(),
        },
    );
    assert!(
        m.engine.messages.paused(),
        "the open picker holds the stack"
    );

    let effects = update(
        &mut m,
        Msg::ColorSchemeMissing {
            name: "nonesuch".to_string(),
        },
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ScheduleToastExpiry { .. })),
        "a notice raised under the picker got a dismissal timer: {effects:?}"
    );
    let notice = m.engine.messages.top_slot();
    assert!(notice.is_some(), "the notice waits in the stack");

    let effects = update(&mut m, key("<Esc>"));
    assert!(m.overlays().is_empty(), "Esc closes the picker");
    assert!(
        !m.engine.messages.paused(),
        "the closed picker holds nothing"
    );
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::ScheduleToastExpiry { id, .. } if Some(*id) == notice
        )),
        "the waiting notice gets its timer once the picker closes: {effects:?}"
    );
}

/// The focus-driven hold must never stomp a manual pause the user set for a
/// reason that has nothing to do with where the cursor sits -- the fold
/// that recomputes the hold runs on every message, including the one right
/// after the pause key itself, and an unconditional assignment in place of
/// the OR the two reasons are kept under would silently undo the key on
/// the very next unrelated keystroke.
#[test]
fn a_manual_pause_survives_an_unrelated_fold_outside_the_stream() {
    let mut m = model();
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    m.engine.messages.toggle_pause();
    assert!(m.engine.messages.paused());

    let effects = update(
        &mut m,
        Msg::ColorSchemeMissing {
            name: "nonesuch".to_string(),
        },
    );

    assert!(
        m.engine.messages.paused(),
        "an unrelated fold with the stream unfocused cleared a manual pause"
    );
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ScheduleToastExpiry { .. })),
        "the manual pause stopped holding the stack open: {effects:?}"
    );
}

/// A model with the command palette configured windowed, sized and resized
/// once so a window can actually be requested.
fn windowed_palette_model() -> Model {
    let mut m = model();
    // `[native] palette = false` (the default) leaves `palette_windowed_active`
    // false even with the layout below set to windowed: this fixture is
    // about the *enabled* windowed palette, so it says so explicitly: a
    // default that changed would silently stop opening a window.
    m.palette_enabled = true;
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Palette,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            crate::native::geometry::Anchor::Bottom,
            30,
        ),
    );
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    m
}

/// The windowed band insets one ring for gapped tiles alone. The `"nvim"`
/// look draws no ring and no frame whatever its `gaps` setting, so a band
/// inset there would leave a column of buffer text at each side of it.
#[test]
fn a_windowed_palette_band_insets_one_ring_for_gapped_tiles_alone() {
    use crate::model::{Look, Panes};
    for (look, col, width) in [
        (Look::new(Panes::Nvim, true), 0, 80),
        (Look::new(Panes::Nvim, false), 0, 80),
        (Look::new(Panes::Tiles, false), 0, 80),
        (Look::new(Panes::Tiles, true), 1, 78),
    ] {
        let mut m = windowed_palette_model();
        m.look = look;
        let rect = m.palette_rect();
        assert_eq!((rect.col, rect.width), (col, width), "{look:?}: {rect:?}");
    }
}

/// nvim opening its command line, the whole of what a windowed palette
/// watches to know when to claim its tile.
fn cmdline_show() -> Msg {
    Msg::Redraw(vec![UiEvent::CmdlineShow {
        content: vec![(0, String::new())],
        pos: 0,
        firstc: ":".to_string(),
        prompt: String::new(),
        indent: 0,
        level: 1,
    }])
}

/// A press inside the windowed palette's own band never reaches the engine
/// grid it paints over: the band carries no `OverlayId` (it paints straight
/// off `engine.cmdline`, never through the overlay stack), so its mouse
/// ownership is a direct rect test in `update::mouse::position_owner`.
#[test]
fn a_press_inside_the_windowed_palette_band_reaches_no_engine_grid() {
    let mut m = windowed_palette_model();
    let _ = update(&mut m, cmdline_show());
    let rect = m.palette_rect();

    let effects = update(
        &mut m,
        Msg::Mouse(MouseInput {
            button: "left".into(),
            action: "press".into(),
            modifier: String::new(),
            row: rect.row,
            col: rect.col,
        }),
    );

    assert!(
        effects.is_empty(),
        "a press on the palette band's own top-left cell must not become \
         an InputMouse effect: {effects:?}"
    );
}

/// The same band, with a tabline row reserved above it (`chrome_rows() > 0`):
/// `Model::palette_rect` used to answer in the shrunk space it resolves the
/// band's layout against, and only `view_surface::palette_rect` added the
/// chrome rows back on for painting, so a click and the painted band
/// disagreed by exactly that many rows whenever one was reserved. The
/// band's true terminal-absolute position is computed straight off
/// `crate::native::geometry::palette_rect` (the same layout primitive
/// `Model::palette_rect` calls) plus `chrome_rows()` added by hand here --
/// the painted truth neither `Model::palette_rect`'s buggy nor fixed answer
/// changes -- so this pin cannot pass by the fix and the assertion sharing
/// one buggy source the way a pin reading `Model::palette_rect()` on both
/// sides would. A press on the band's own bottom row must still land on
/// it, and a press on the buffer row just above the band -- what used to
/// read as inside the band under the old offset -- must reach the engine
/// instead.
#[test]
fn a_press_inside_the_windowed_palette_band_reaches_it_under_a_reserved_tabline_row() {
    use crate::events::{TabEntry, TabHandle};
    let mut m = windowed_palette_model();
    m.attach_surfaces(crate::native::ext::ALL_MULTIGRID.to_vec());
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::TablineUpdate {
            current: TabHandle(1),
            tabs: vec![
                TabEntry {
                    tab: TabHandle(1),
                    name: "a".into(),
                },
                TabEntry {
                    tab: TabHandle(2),
                    name: "b".into(),
                },
            ],
        }]),
    );
    assert_eq!(m.chrome_rows(), 1, "fixture: the tabline must be reserved");
    let _ = update(&mut m, cmdline_show());

    let layout = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Palette);
    let bounds_h = m.term_height.saturating_sub(m.chrome_rows());
    let raw = crate::native::geometry::palette_rect(
        layout,
        m.palette_windowed_active(),
        m.look.inset() != (0, 0),
        m.term_width,
        bounds_h,
    );
    let top = raw.row.saturating_add(m.chrome_rows());
    let bottom = top.saturating_add(raw.height).saturating_sub(1);

    let on_band = update(&mut m, mouse("press", bottom, raw.col));
    assert!(
        on_band.is_empty(),
        "a press on the band's own bottom row must not become an \
         InputMouse effect: {on_band:?}"
    );

    m.release_mouse();
    let above_band = update(&mut m, mouse("press", top.saturating_sub(1), raw.col));
    assert!(
        matches!(
            above_band.as_slice(),
            [Effect::Rpc(RpcCall::InputMouse { .. })]
        ),
        "a press on the buffer row just above the band must reach the \
         engine, not be swallowed as inside the palette: {above_band:?}"
    );
}

/// The windowed palette costs no `OpenNativeWindow`/`CloseNativeWindow`
/// round trip at all -- nvim's own cmdline arriving and leaving is
/// still the whole open/close signal (`CmdlineShow`/`CmdlineHide`'s doc in
/// `update::ui_event`), but it is answered by nothing but a repaint, since
/// `view_surface::render` reads `model.engine.cmdline` and
/// `palette_windowed_active()` straight off the model it already has. A
/// second `CmdlineShow` in the same batch (an unmatched key's re-arm) and a
/// `CmdlineHide` both carry the same guarantee: no RPC, no claim, no
/// generation touched.
#[test]
fn the_windowed_palette_opens_and_closes_with_no_rpc() {
    let mut m = windowed_palette_model();
    let before = m
        .surfaces
        .generation(crate::native::geometry::NativeSurface::Palette);

    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::CmdlineShow {
                content: vec![(0, String::new())],
                pos: 0,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
            UiEvent::CmdlineShow {
                content: vec![(0, String::new())],
                pos: 0,
                firstc: ":".to_string(),
                prompt: String::new(),
                indent: 0,
                level: 1,
            },
        ]),
    );
    assert!(
        !effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::OpenNativeWindow { .. } | RpcCall::TryResize { .. })
        )),
        "a windowed palette must open no window and resize nothing: {effects:?}"
    );
    assert_eq!(
        m.engine
            .grids()
            .native_window(crate::native::geometry::NativeSurface::Palette),
        None,
        "the palette must claim no window handle"
    );
    assert!(
        !m.surfaces
            .pending_open(crate::native::geometry::NativeSurface::Palette),
        "no open was ever issued for `pending` to track"
    );
    assert_eq!(
        m.surfaces
            .generation(crate::native::geometry::NativeSurface::Palette),
        before,
        "no open was ever issued for a generation to advance"
    );

    let effects = update(&mut m, Msg::Redraw(vec![UiEvent::CmdlineHide { level: 1 }]));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::CloseNativeWindow { .. }))),
        "hiding the cmdline must close no window that was never opened: {effects:?}"
    );
    assert_eq!(
        m.engine.grids().native_claims(),
        0,
        "no handle was ever claimed for the close to release"
    );
    assert!(
        m.engine.cmdline.is_none(),
        "the cmdline state must clear the same as it does under the floating placement"
    );
}

/// `[native] palette = false` with the placement still `windowed` must open
/// no window: a guard checking only the placement (`palette_is_windowed`)
/// would let a plugin that owns the command line and turns the palette off
/// entirely still get a window and a pane on every `:`.
#[test]
fn a_disabled_palette_opens_no_window_even_when_windowed() {
    let mut m = windowed_palette_model();
    m.palette_enabled = false;

    let effects = update(&mut m, cmdline_show());

    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::OpenNativeWindow { .. }))),
        "a disabled palette must never ask for a window: {effects:?}"
    );
    assert_eq!(
        m.engine
            .grids()
            .native_window(crate::native::geometry::NativeSurface::Palette),
        None
    );
}

/// A windowed palette carries no pane of its own for nvim's cursor to enter,
/// so `model.focus()` never names it and typing into the command
/// line stays nvim's own ordinary input, whichever placement is showing it.
#[test]
fn a_key_in_the_windowed_palette_reaches_the_engine() {
    let mut m = windowed_palette_model();
    let _ = update(&mut m, cmdline_show());
    assert_eq!(
        m.focus(),
        Focus::Engine,
        "a windowed palette carries no pane for nvim's cursor to sit in"
    );

    let effects = update(&mut m, key("x"));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "x"
        ),
        "a key typed into the windowed palette was eaten instead of reaching \
         nvim's own cmdline: {effects:?}"
    );
}

/// The resize keys step a windowed sidebar's own share and carry it to the
/// window nvim actually sized, mirroring
/// `a_resize_key_in_the_windowed_tree_resizes_its_window` for the surface
/// that had no windowed resize path: `RpcCall::SetWindowSize` was the
/// tree's own resize keys alone, and the agent panel's `<S-Right>`/`<S-Left>`
/// only ever re-widthed its floating box.
#[test]
fn resizing_a_windowed_sidebar_sets_the_nvim_window_width() {
    let mut m = focused_windowed_agent();
    let before = m.ai_panel_width_pct;

    let effects = update(&mut m, key("<S-Right>"));

    assert_ne!(
        m.ai_panel_width_pct, before,
        "the key stepped no share at all"
    );
    let cells =
        crate::native::geometry::share(m.engine.grids().global().size().0, m.ai_panel_width_pct)
            .max(1);
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::SetWindowSize {
                win,
                width: Some(width),
                height: None,
                ..
            })] if *win == AGENT_WIN.0 && *width == cells
        ),
        "the resize reached no window: {effects:?}"
    );
}

/// A terminal resize sizes each windowed sidebar again from its own share
/// once nvim has taken the new size. nvim keeps a sidebar's width in cells
/// across a resize, so one sized at launch kept those cells on a narrower
/// screen and squeezed the tiles beside it.
#[test]
fn a_terminal_resize_sizes_each_windowed_sidebar_from_its_share() {
    use crate::native::geometry::NativeSurface;
    for (mut m, surface, win) in [
        (focused_windowed_agent(), NativeSurface::Agent, AGENT_WIN),
        (focused_windowed_tree(), NativeSurface::Tree, TREE_WIN),
        (
            focused_windowed_notifications(),
            NativeSurface::Notifications,
            NOTIFICATIONS_WIN,
        ),
    ] {
        let launch = m.surfaces.layout(surface).size;
        let _ = update(&mut m, key("<S-Right>"));
        assert_ne!(
            m.surfaces.layout(surface).size,
            launch,
            "{surface:?}: the resize key stepped no share"
        );
        let resized = update(
            &mut m,
            Msg::Resized {
                width: 50,
                height: 20,
            },
        );
        assert_eq!(
            window_widths(&resized),
            [],
            "{surface:?}: sized before nvim took the new size"
        );
        let taken = update(
            &mut m,
            Msg::Redraw(vec![
                UiEvent::GridResize {
                    grid: 1,
                    width: 50,
                    height: 20,
                },
                UiEvent::Flush,
            ]),
        );
        let pct = m.surfaces.layout(surface).size;
        let cells = crate::native::geometry::share(50, pct).max(1);
        assert_eq!(
            window_widths(&taken),
            [(win.0, Some(cells), None)],
            "{surface:?}: the new size reached no sidebar window"
        );
        let taller = update(
            &mut m,
            Msg::Redraw(vec![
                UiEvent::GridResize {
                    grid: 1,
                    width: 50,
                    height: 22,
                },
                UiEvent::Flush,
            ]),
        );
        assert_eq!(
            window_widths(&taller),
            [],
            "{surface:?}: a height change resized a side sidebar's width"
        );
    }
}

/// A model on an 80x24 grid with each of `sidebars` windowed at its anchor
/// and share, opened in the order given, each window placed at the cells
/// its open asked for once that open is answered.
fn sidebars_open(
    sidebars: &[(
        crate::native::geometry::NativeSurface,
        crate::native::geometry::Anchor,
        u16,
    )],
) -> Model {
    use crate::native::geometry::{share, NativeSurface, SurfaceLayout, SurfacePlacement};
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    let mut placed = Vec::new();
    for &(surface, anchor, size) in sidebars {
        m.surfaces.set_layout(
            surface,
            SurfaceLayout::new(SurfacePlacement::Windowed, anchor, size),
        );
        let (toggle, win, grid) = match surface {
            NativeSurface::Tree => {
                m.tree_width_pct = size;
                (tree_toggle(), TREE_WIN, TREE_GRID)
            }
            NativeSurface::Agent => {
                m.ai_panel_width_pct = size;
                (agent_toggle(), AGENT_WIN, AGENT_GRID)
            }
            _ => (
                notifications_toggle(),
                NOTIFICATIONS_WIN,
                NOTIFICATIONS_GRID,
            ),
        };
        let effects = update(&mut m, toggle);
        let generation = opened_generation(&effects);
        let _ = update(
            &mut m,
            Msg::NativeWindowOpened {
                generation,
                surface,
                win,
            },
        );
        placed.push((surface, anchor, grid, win));
        // nvim lays out every window again, each sidebar at its share
        let mut events = Vec::new();
        for &(standing, anchor, grid, win) in &placed {
            let pct = m.surfaces.layout(standing).size;
            let (width, height) = if crate::msg::WinSplit::for_anchor(anchor).is_vertical() {
                (u64::from(share(80, pct)), 24)
            } else {
                (80, u64::from(share(24, pct)))
            };
            events.push(UiEvent::GridResize {
                grid,
                width,
                height,
            });
            events.push(UiEvent::WinPos {
                grid,
                win,
                startrow: 0,
                startcol: 0,
                width,
                height,
            });
        }
        events.push(UiEvent::GridCursorGoto {
            grid,
            row: 0,
            col: 0,
        });
        events.push(UiEvent::Flush);
        let _ = update(&mut m, Msg::Redraw(events));
    }
    m
}

/// nvim's grid taking a new size, as a terminal resize ends.
fn grid_resized(width: u64, height: u64) -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: 1,
            width,
            height,
        },
        UiEvent::Flush,
    ])
}

/// Two sidebars stacked in one column are sized by one request.
#[test]
fn two_sidebars_on_one_edge_are_sized_by_one_request() {
    use crate::native::geometry::{Anchor, NativeSurface};
    let mut m = sidebars_open(&[
        (NativeSurface::Tree, Anchor::Right, 20),
        (NativeSurface::Agent, Anchor::Right, 35),
    ]);
    let taken = update(&mut m, grid_resized(50, 20));
    assert_eq!(
        window_widths(&taken),
        [(
            TREE_WIN.0,
            Some(crate::native::geometry::share(50, 35)),
            None
        )],
        "one request sizes the edge's column, at the share it stands at"
    );
}

/// Two sidebars a launch opens on one edge at two shares, both opens sent
/// before either is answered: the second open sizes the column, so both
/// take its share. Each answer copied its own share to the other, which
/// left both at the first one's share while the column stood at the
/// second's, and the next terminal resize moved the column.
#[test]
fn a_second_sidebar_opened_on_an_edge_gives_the_first_its_share() {
    use crate::native::geometry::{share, Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
    let mut m = model();
    m.ai_trusted = true;
    let _ = update(&mut m, grid_resized(80, 24));
    for (surface, size) in [(NativeSurface::Tree, 20), (NativeSurface::Agent, 35)] {
        m.surfaces.set_layout(
            surface,
            SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, size),
        );
    }
    m.tree_width_pct = 20;
    m.ai_panel_width_pct = 35;
    let tree = opened_generation(&update(&mut m, tree_toggle()));
    let agent = opened_generation(&update(&mut m, agent_toggle()));
    for (generation, surface, win) in [
        (tree, NativeSurface::Tree, TREE_WIN),
        (agent, NativeSurface::Agent, AGENT_WIN),
    ] {
        let _ = update(
            &mut m,
            Msg::NativeWindowOpened {
                generation,
                surface,
                win,
            },
        );
    }
    assert_eq!(m.surfaces.layout(NativeSurface::Tree).size, 35);
    assert_eq!(m.surfaces.layout(NativeSurface::Agent).size, 35);
    assert_eq!(m.tree_width_pct, 35);
    let column = u64::from(share(80, 35));
    let mut placed = Vec::new();
    for (grid, win) in [(TREE_GRID, TREE_WIN), (AGENT_GRID, AGENT_WIN)] {
        placed.push(UiEvent::GridResize {
            grid,
            width: column,
            height: 12,
        });
        placed.push(UiEvent::WinPos {
            grid,
            win,
            startrow: 0,
            startcol: 80 - column,
            width: column,
            height: 12,
        });
    }
    placed.push(UiEvent::Flush);
    let _ = update(&mut m, Msg::Redraw(placed));
    let taken = update(&mut m, grid_resized(50, 20));
    assert_eq!(
        window_widths(&taken),
        [(TREE_WIN.0, Some(share(50, 35)), None)]
    );
}

/// One request per edge whose axis changed: two sidebars on two edges are
/// two requests, and a bottom stream is sized in rows on a change of
/// height and left alone on a change of width.
#[test]
fn a_terminal_resize_sizes_one_window_per_edge_along_its_axis() {
    use crate::native::geometry::{share, Anchor, NativeSurface};
    let mut m = sidebars_open(&[
        (NativeSurface::Tree, Anchor::Left, 20),
        (NativeSurface::Agent, Anchor::Right, 35),
    ]);
    let taken = update(&mut m, grid_resized(50, 24));
    assert_eq!(
        window_widths(&taken),
        [
            (TREE_WIN.0, Some(share(50, 20)), None),
            (AGENT_WIN.0, Some(share(50, 35)), None),
        ]
    );

    let mut m = sidebars_open(&[(NativeSurface::Notifications, Anchor::Bottom, 30)]);
    let wider = update(&mut m, grid_resized(100, 24));
    assert_eq!(window_widths(&wider), [], "a width change sized a band");
    let shorter = update(&mut m, grid_resized(100, 20));
    assert_eq!(
        window_widths(&shorter),
        [(NOTIFICATIONS_WIN.0, None, Some(share(20, 30)))]
    );
}

/// A width set on nvim's side (`:vertical resize`, `<C-w>|`, a plugin) is
/// the share a terminal resize keeps. Read from view's share alone, the
/// next resize put the sidebar back at the width view had last set.
#[test]
fn a_width_set_in_nvim_is_the_share_a_terminal_resize_keeps() {
    let mut m = sidebars_open(&[(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::Anchor::Right,
        30,
    )]);
    let _ = sidebar_resized_in_nvim(
        &mut m,
        AGENT_WIN.0,
        crate::native::geometry::share(80, 30),
        40,
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: AGENT_GRID,
                win: AGENT_WIN,
                startrow: 0,
                startcol: 40,
                width: 40,
                height: 24,
            },
            UiEvent::Flush,
        ]),
    );
    let taken = update(&mut m, grid_resized(100, 24));
    assert_eq!(window_widths(&taken), [(AGENT_WIN.0, Some(50), None)]);
    assert_eq!(m.ai_panel_width_pct, 50);
}

/// A size view asked for and nvim has not reported yet is no width the
/// user set: a terminal resize landing between the request and its answer
/// sizes from the share view asked for.
#[test]
fn a_size_still_on_its_way_to_nvim_is_no_width_set_in_nvim() {
    let mut m = sidebars_open(&[(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::Anchor::Right,
        30,
    )]);
    let _ = update(&mut m, key("<S-Right>"));
    let stepped = m.ai_panel_width_pct;
    assert_ne!(stepped, 30, "the resize key stepped no share");
    let taken = update(&mut m, grid_resized(100, 24));
    assert_eq!(
        window_widths(&taken),
        [(
            AGENT_WIN.0,
            Some(crate::native::geometry::share(100, stepped)),
            None
        )]
    );
}

/// nvim placing `win`'s window, on grid `grid`, at `width` columns of the
/// 80x24 grid against its right edge.
fn right_sidebar_placed(grid: u64, win: crate::events::WinHandle, width: u64) -> Msg {
    Msg::Redraw(vec![
        UiEvent::WinPos {
            grid,
            win,
            startrow: 0,
            startcol: 80 - width,
            width,
            height: 24,
        },
        UiEvent::Flush,
    ])
}

/// nvim's reports around a resize of the sidebar window `win` on the right
/// edge of the 80x24 grid from `was` to `now` columns, the buffer window
/// beside it giving or taking the difference: the layout before, then the
/// layout after. Answers the effects of both.
fn sidebar_resized_in_nvim(m: &mut Model, win: u64, was: u16, now: u16) -> Vec<Effect> {
    let layout = |width: u16| crate::native::placement::LayoutReport {
        tab: 1,
        generation: m.surfaces.layout_generation(),
        zoom: 0,
        current: 1000,
        focus: (20, 1),
        windows: [(1000, 79 - width, 0), (win, width, 80 - width)]
            .into_iter()
            .map(|(win, width, col)| crate::native::placement::WindowReport {
                win,
                width,
                height: 24,
                row: 0,
                col,
                narrowest: false,
                shortest: false,
                frame: None,
            })
            .collect(),
    };
    let (before, after) = (layout(was), layout(now));
    let mut effects = update(m, Msg::LayoutReported(before));
    effects.extend(update(m, Msg::LayoutReported(after)));
    effects
}

/// nvim's report of the layout `m` shows, then [`reported`]'s report of the
/// layout `redraw` lays out and `redraw` itself: a resize nvim made, read
/// against the layout before it.
fn resized_in_nvim(m: &mut Model, redraw: Msg) -> Vec<Effect> {
    let before = layout_report(m, &Msg::Redraw(Vec::new()), 0, None);
    let mut effects = update(m, Msg::LayoutReported(before));
    effects.extend(reported(m, redraw, 0, None));
    effects
}

/// A width set in nvim is the share the resize keys step from. Kept only
/// at a terminal resize, `<S-Right>` stepped the share view had last set
/// and put the panel back below the width nvim gave it.
#[test]
fn a_width_set_in_nvim_is_the_share_the_resize_keys_step_from() {
    use crate::native::geometry::{share, Anchor, NativeSurface, PANEL_WIDTH_STEP_PCT};
    let mut m = sidebars_open(&[(NativeSurface::Agent, Anchor::Right, 30)]);
    let _ = sidebar_resized_in_nvim(&mut m, AGENT_WIN.0, share(80, 30), 40);
    let _ = update(&mut m, right_sidebar_placed(AGENT_GRID, AGENT_WIN, 40));
    assert_eq!(m.ai_panel_width_pct, 50);
    let stepped = 50 + PANEL_WIDTH_STEP_PCT;
    let taken = update(&mut m, key("<S-Right>"));
    assert_eq!(
        window_widths(&taken),
        [(AGENT_WIN.0, Some(share(80, stepped)), None)]
    );
}

/// A width set in nvim is the share the sidebar reopens at.
#[test]
fn a_width_set_in_nvim_is_the_share_a_reopen_takes() {
    use crate::native::geometry::{share, Anchor, NativeSurface};
    let mut m = sidebars_open(&[(NativeSurface::Agent, Anchor::Right, 30)]);
    let _ = sidebar_resized_in_nvim(&mut m, AGENT_WIN.0, share(80, 30), 40);
    let _ = update(&mut m, right_sidebar_placed(AGENT_GRID, AGENT_WIN, 40));
    let _ = update(&mut m, agent_toggle());
    let reopened = update(&mut m, agent_toggle());
    let size = reopened.iter().find_map(|effect| match effect {
        Effect::Rpc(RpcCall::OpenNativeWindow { size, .. }) => Some(*size),
        _ => None,
    });
    assert_eq!(size, Some(50), "{reopened:?}");
}

/// A terminal resize sizes a column two sidebars share by one request, and
/// the placements nvim reports before answering it carry the cells the
/// column stood at: neither sidebar takes those as a width set in nvim.
#[test]
fn a_stacked_sidebars_placement_during_a_terminal_resize_writes_no_share() {
    use crate::native::geometry::{share, Anchor, NativeSurface};
    let mut m = sidebars_open(&[
        (NativeSurface::Tree, Anchor::Right, 20),
        (NativeSurface::Agent, Anchor::Right, 35),
    ]);
    let column = u64::from(share(80, 35));
    let mut events = vec![UiEvent::GridResize {
        grid: 1,
        width: 50,
        height: 24,
    }];
    for (grid, win) in [(TREE_GRID, TREE_WIN), (AGENT_GRID, AGENT_WIN)] {
        events.push(UiEvent::WinPos {
            grid,
            win,
            startrow: 0,
            startcol: 50 - column,
            width: column,
            height: 12,
        });
    }
    events.push(UiEvent::Flush);
    let taken = update(&mut m, Msg::Redraw(events));
    assert_eq!(
        window_widths(&taken),
        [(TREE_WIN.0, Some(share(50, 35)), None)]
    );
    assert_eq!(m.surfaces.layout(NativeSurface::Tree).size, 35);
    assert_eq!(m.surfaces.layout(NativeSurface::Agent).size, 35);
    assert_eq!(m.ai_panel_width_pct, 35);
}

/// The cells a terminal resize's spread comes to in a row too narrow for
/// the share are the room the row had, and the next resize sizes from the
/// share again. Taken as a width set in nvim, a pass through a narrow
/// terminal left the sidebar narrower at every size after it.
#[test]
fn a_share_a_cramped_row_cut_is_the_share_the_next_resize_takes() {
    use crate::native::geometry::{share, Anchor, NativeSurface};
    let mut m = sidebars_open(&[(NativeSurface::Agent, Anchor::Right, 30)]);
    let _ = update(&mut m, grid_resized(100, 24));
    assert!(m.surfaces.awaits_size(NativeSurface::Agent));
    let _ = sidebar_resized_in_nvim(&mut m, AGENT_WIN.0, share(80, 30), 20);
    let _ = update(&mut m, right_sidebar_placed(AGENT_GRID, AGENT_WIN, 20));
    assert!(!m.surfaces.awaits_size(NativeSurface::Agent));
    assert_eq!(m.ai_panel_width_pct, 30);
    let taken = update(&mut m, grid_resized(120, 24));
    assert_eq!(
        window_widths(&taken),
        [(AGENT_WIN.0, Some(share(120, 30)), None)]
    );
}

/// A size nvim clamps is answered by the width it settled on, and a width
/// set in nvim after that is still kept. Waiting for the exact cells asked
/// for left the sidebar deaf to every later width set in nvim.
#[test]
fn a_clamped_size_leaves_the_sidebar_listening_for_widths_set_in_nvim() {
    use crate::native::geometry::{share, Anchor, NativeSurface};
    let mut m = sidebars_open(&[(NativeSurface::Agent, Anchor::Right, 30)]);
    let _ = update(&mut m, key("<S-Right>"));
    assert!(m.surfaces.awaits_size(NativeSurface::Agent));
    let _ = sidebar_resized_in_nvim(&mut m, AGENT_WIN.0, share(80, 30), 26);
    let _ = update(&mut m, right_sidebar_placed(AGENT_GRID, AGENT_WIN, 26));
    assert!(!m.surfaces.awaits_size(NativeSurface::Agent));
    assert_eq!(m.ai_panel_width_pct, 33);
    let _ = sidebar_resized_in_nvim(&mut m, AGENT_WIN.0, 26, 40);
    let _ = update(&mut m, right_sidebar_placed(AGENT_GRID, AGENT_WIN, 40));
    assert_eq!(m.ai_panel_width_pct, 50);
}

/// A sidebar on another tabpage when the grid changes size is left alone
/// while it is away, since nvim lays a tabpage out at the new size only
/// when it is entered, and is spread to its share at the first report of
/// its tabpage that finds it off it. A report that finds it at its share,
/// as after a resize and back while it was away, sizes nothing.
#[test]
fn a_sidebar_on_another_tabpage_is_sized_when_its_tabpage_returns() {
    use crate::native::geometry::share;
    let mut m = sidebars_open(&[(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::Anchor::Right,
        30,
    )]);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::WinHide { grid: AGENT_GRID }, UiEvent::Flush]),
    );
    let away = update(&mut m, grid_resized(50, 20));
    assert_eq!(window_widths(&away), [], "sized while its tabpage was away");
    let entered = |width: u16| {
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: AGENT_GRID,
                win: AGENT_WIN,
                startrow: 0,
                startcol: 50 - u64::from(width),
                width: u64::from(width),
                height: 20,
            },
            UiEvent::Flush,
        ])
    };
    let _ = update(&mut m, grid_resized(80, 24));
    let returned = reported(&mut m, entered(share(80, 30)), 0, Some(&[]));
    assert_eq!(
        window_widths(&returned),
        [],
        "sized at its share after a resize and back"
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::WinHide { grid: AGENT_GRID }, UiEvent::Flush]),
    );
    let _ = update(&mut m, grid_resized(50, 20));
    let back = reported(&mut m, entered(share(80, 30)), 0, Some(&[]));
    assert_eq!(
        window_widths(&back),
        [(AGENT_WIN.0, Some(share(50, 30)), None)]
    );
    assert!(
        back.iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::SpreadWindowSize { .. }))),
        "the windows beside it did not share the cells: {back:?}"
    );
    let again = reported(&mut m, entered(share(50, 30)), 0, Some(&[]));
    assert_eq!(window_widths(&again), [], "sized again at its share");
}

/// The report of the tabpage on its return, which finds the sidebar at its
/// share after a resize and back while it was away, leaves nothing owed, so
/// the person's next hand move of it is left as nvim made it.
#[test]
fn a_hand_move_after_a_resize_and_back_while_away_is_left_alone() {
    use crate::native::geometry::share;
    let mut m = sidebars_open(&[(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::Anchor::Right,
        30,
    )]);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::WinHide { grid: AGENT_GRID }, UiEvent::Flush]),
    );
    let _ = update(&mut m, grid_resized(50, 20));
    let _ = update(&mut m, grid_resized(80, 24));
    let entered = |width: u16| {
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: AGENT_GRID,
                win: AGENT_WIN,
                startrow: 0,
                startcol: 80 - u64::from(width),
                width: u64::from(width),
                height: 24,
            },
            UiEvent::Flush,
        ])
    };
    let returned = reported(&mut m, entered(share(80, 30)), 0, Some(&[]));
    assert_eq!(window_widths(&returned), [], "sized at its share on return");
    let moved = reported(&mut m, entered(1), 0, Some(&[]));
    assert!(
        !moved
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::SpreadWindowSize { .. }))),
        "the hand move was undone by a spread owed before the return: {moved:?}"
    );
}

/// The percent `[ui.surfaces.agent]` would read back after a restart moves
/// with the resize key, so a panel closed and reopened -- or a session
/// restarted -- comes back at the width the user actually left it.
#[test]
fn resizing_a_windowed_sidebar_moves_the_surfaces_size_percent() {
    let mut m = focused_windowed_agent();

    let _ = update(&mut m, key("<S-Right>"));

    assert_eq!(
        m.surfaces
            .layout(crate::native::geometry::NativeSurface::Agent)
            .size,
        m.ai_panel_width_pct,
        "a reopen would come back at the width the user left behind"
    );
}

/// The floating placement never owned an `nvim_win_set_width` in the first
/// place -- `resize_ai_panel`/`resize_tree` already re-width their own
/// drawn box -- so the windowed sidebars' new `RpcCall::SetWindowSize` path
/// must stay behind `agent_is_windowed`/`tree_is_windowed`'s own gate and
/// never fire for a float. Named for the tree since its resize path is
/// the older of the two;
/// `the_resize_keys_step_the_agent_panels_share_and_repaint_it` pins the
/// identical no-effect contract for the floating agent panel.
#[test]
fn resizing_an_overlay_sidebar_still_steps_tree_width_pct() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let before = m.tree_width_pct;
    let _ = update(&mut m, tree_toggle());

    let effects = update(&mut m, key("<S-Right>"));

    assert_ne!(m.tree_width_pct, before, "the key stepped no share at all");
    assert!(
        effects.is_empty(),
        "a floating sidebar's resize must issue no RPC: {effects:?}"
    );
}

/// The gaps toggle answers wherever the keyboard is aimed -- a plain engine
/// focus, a focused windowed tree, a focused windowed agent panel -- because
/// its `("ui", "gaps")` invoke is dispatched ahead of every sidebar's own
/// key table. A key that reached the engine as ordinary text would leave
/// `m.look.gaps` exactly where it started.
#[test]
fn the_two_new_key_actions_resolve_through_the_same_chain() {
    for mut m in [model(), focused_windowed_tree(), focused_windowed_agent()] {
        let before = m.look.gaps;
        let effects = update(&mut m, gaps_invoke());
        assert_ne!(
            before, m.look.gaps,
            "the invoke did not toggle gaps: {effects:?}"
        );
    }
}

/// The two function keys the gaps toggle and the placement cycle used to
/// answer on are ordinary keys again: nothing in `KeyBindings` or the
/// claimed-mapping path claims them once both actions move to leader
/// chords with no two-key ceiling.
#[test]
fn the_old_function_keys_are_no_longer_claimed_by_any_key_table() {
    let mut m = model();
    for notation in ["<F9>", "<F10>"] {
        let effects = update(&mut m, key(notation));
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Rpc(RpcCall::Input { notation: sent }) if sent == notation
            )),
            "{notation} must reach the engine as ordinary input: {effects:?}"
        );
    }
}

/// `<leader><leader>` (`("palette", "open")`) opens the command line exactly
/// as a typed `:` would -- the same `RpcCall::Input(":")` a hand-typed colon
/// sends, so the palette's own `CmdlineShow` handling is what actually opens
/// it, on either path.
#[test]
fn leader_leader_invoke_opens_the_command_line() {
    let mut m = model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "palette".to_string(),
            verb: "open".to_string(),
        },
    );
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::Input { notation })] if notation == ":"
        ),
        "the invoke must open the command line the same way a typed : does: {effects:?}"
    );
}

/// Every row [`crate::native::mappings::default_maps`],
/// [`crate::native::mappings::command_only_forms`] and
/// [`crate::native::mappings::review_keys`] name is a `(feature, verb)`
/// pair a key or a `:View` form can actually send as a
/// [`Msg::FeatureInvoke`]; a row with no arm in this file's own dispatch
/// falls through to [`feature_invoke_notice`]'s "no handler" text and does
/// nothing else, which is the same as a key nobody ever finishes wiring
/// up. Walked so a row added to any of the three tables without a
/// matching arm here fails this test by the row's own name.
#[test]
fn every_registered_feature_invoke_has_a_dispatch_handler() {
    use crate::native::mappings::{command_only_forms, default_maps, review_keys};
    use std::collections::BTreeSet;

    let rows: BTreeSet<(&str, &str)> = default_maps()
        .iter()
        .map(|spec| (spec.feature, spec.verb))
        .chain(
            command_only_forms()
                .iter()
                .map(|form| (form.feature, form.verb)),
        )
        .chain(review_keys().iter().map(|key| ("review", key.verb)))
        .collect();

    for (feature, verb) in rows {
        let mut m = model();
        let _ = update(
            &mut m,
            Msg::FeatureInvoke {
                generation: None,
                feature: feature.to_string(),
                verb: verb.to_string(),
            },
        );
        let fallback = feature_invoke_notice(feature, verb, true);
        assert!(
            !visible_texts(&m)
                .iter()
                .any(|line| line.contains(&fallback)),
            "({feature}, {verb}) has no dispatch handler: it fell through to the \
             no-handler notice"
        );
    }
}

/// The quoted words that follow each `after` in `text`.
fn quoted_after(text: &str, after: &str) -> Vec<String> {
    text.match_indices(after)
        .filter_map(|(at, _)| text[at + after.len()..].split('"').next())
        .map(str::to_owned)
        .collect()
}

/// The text of `source` from `from` to the first `to` after it.
fn source_between<'a>(source: &'a str, from: &str, to: &str) -> &'a str {
    let start = source.find(from).expect("the walk's start marker");
    let rest = &source[start..];
    &rest[..rest.find(to).expect("the walk's end marker")]
}

/// The words a `match` arm's string patterns name: `"w" =>`, `"w" if` and
/// `Some("w")`.
fn arm_words(body: &str) -> Vec<String> {
    let mut words = quoted_after(body, "Some(\"");
    for line in body.lines().map(str::trim_start) {
        if let Some(rest) = line.strip_prefix('"') {
            let word = rest.split('"').next().unwrap_or_default();
            let tail = rest[word.len()..].trim_start_matches('"').trim_start();
            if tail.starts_with("=>") || tail.starts_with("if ") {
                words.push(word.to_owned());
            }
        }
    }
    words
}

/// Every form the `:View` dispatch answers, read off the dispatch's own
/// source, is one the command completes and its usage line names. The
/// completion and the usage are both built from the mappings tables, so a
/// verb with an arm here and no row there is a form only a reader of this
/// crate could type. A form is `feature verb`, or `feature verb word` for
/// the third word a verb's own dispatch matches on.
///
/// Read: the `feature == ".." && verb == ".."` conditions and the window
/// verbs in `update/invoke.rs`, `keys_invoke`'s two levels, `look::invoke`,
/// `dvr::invoke`, the review's `VERBS` and the picker's sources in
/// `picker_source_for_verb`. The `to_tabpage_` verbs are
/// parsed off a prefix, so no literal names them.
#[test]
fn every_form_the_view_dispatch_answers_is_completed_and_in_the_usage() {
    use crate::native::mappings::{command_only_forms, default_maps, form_arguments};
    use std::collections::BTreeSet;

    let dispatch = include_str!("invoke.rs");
    let mut forms: BTreeSet<(String, String, Option<String>)> = BTreeSet::new();
    let mut add = |feature: &str, verb: &str, word: Option<String>| {
        forms.insert((feature.to_owned(), verb.to_owned(), word));
    };
    let invoke = source_between(dispatch, "pub(super) fn feature_invoke(", "\n}\n");
    for line in invoke.lines() {
        for feature in quoted_after(line, "feature == \"") {
            for verb in quoted_after(line, "verb == \"") {
                add(&feature, &verb, None);
            }
        }
    }
    let window = source_between(invoke, "if feature == \"window\"", "\n    }\n");
    for verb in arm_words(window) {
        add("window", &verb, None);
    }
    let keys = source_between(dispatch, "fn keys_invoke", "\n}\n");
    let (verbs, profiles) = keys.split_once("let profile").expect("the profile half");
    for verb in arm_words(verbs) {
        add("keys", &verb, None);
    }
    for word in arm_words(profiles) {
        add("keys", "profile", Some(word));
    }
    let look = source_between(include_str!("look.rs"), "pub(crate) fn invoke", "\n}\n");
    add("ui", "panes", None);
    assert!(
        look.contains("Some(\"panes\")"),
        "look::invoke's verb moved"
    );
    for word in arm_words(look).into_iter().filter(|w| w != "panes") {
        add("ui", "panes", Some(word));
    }
    let dvr = source_between(include_str!("dvr.rs"), "pub(super) fn invoke", "\n}\n");
    for verb in arm_words(dvr) {
        add("dvr", &verb, None);
    }
    for verb in super::review::VERBS {
        add("review", verb, None);
    }
    let picker = source_between(
        include_str!("surfaces.rs"),
        "fn picker_source_for_verb",
        "\n}\n",
    );
    let sources = arm_words(picker);
    assert!(
        sources.len() >= 3,
        "the picker's sources moved: {sources:?}"
    );
    for verb in sources {
        add("picker", &verb, None);
    }
    assert!(forms.len() > 20, "the walk read almost nothing: {forms:?}");

    let tabled: BTreeSet<(&str, &str)> = default_maps()
        .iter()
        .map(|spec| (spec.feature, spec.verb))
        .chain(
            command_only_forms()
                .iter()
                .map(|form| (form.feature, form.verb)),
        )
        .collect();
    let usage = crate::native::mappings::render_usage();
    for (feature, verb, word) in &forms {
        assert!(
            tabled.contains(&(feature.as_str(), verb.as_str())),
            "`:View {feature} {verb}` is answered and never completed"
        );
        match word {
            None => assert!(
                usage.contains(&format!("{feature} {verb}")),
                "`:View {feature} {verb}` is missing from the usage: {usage}"
            ),
            Some(word) => {
                assert!(
                    form_arguments(feature, verb).contains(&word.as_str()),
                    "`:View {feature} {verb} {word}` is answered and never completed"
                );
                assert!(
                    usage.contains(&format!("{feature} {verb} [")) && usage.contains(word.as_str()),
                    "`:View {feature} {verb} {word}` is missing from the usage: {usage}"
                );
            }
        }
    }
}

/// A cycle step never closes and reopens what is already open -- it only
/// moves where a surface draws -- so the tree's own cursor row, which lives
/// in its `TreeState` and nowhere the placement flag touches, survives
/// every step of the ring untouched.
#[test]
fn an_open_tree_keeps_its_cursor_row_across_a_cycle() {
    use crate::native::geometry::{NativeSurface, SurfacePlacement};

    let mut m = focused_windowed_tree();
    let _ = update(&mut m, key("<Down>"));
    let selected = m.tree_mut().and_then(|tree| tree.view().selected);
    assert!(selected.is_some(), "the cursor never moved onto a row");

    // the fixture starts the tree windowed with nothing configured, so the
    // ring's three stops actually move it (windowed -> overlay -> overlay,
    // the unconfigured floor) -- named here so a ring stuck on one
    // placement fails this test.
    let expected_placement = [
        SurfacePlacement::Windowed,
        SurfacePlacement::Overlay,
        SurfacePlacement::Overlay,
    ];
    for expected in expected_placement {
        let _ = update(&mut m, cycle_surfaces_invoke());
        assert_eq!(
            m.surfaces.layout(NativeSurface::Tree).placement,
            expected,
            "the ring did not move the tree to its own next stop"
        );
        assert_eq!(
            m.tree_mut().and_then(|tree| tree.view().selected),
            selected,
            "a placement cycle step moved a cursor row a placement change never owns"
        );
        assert!(
            m.tree_mut().is_some(),
            "a cycle step closed the tree rather than moving where it draws"
        );
    }
}

/// The agent panel's own terms, on the same standing as
/// [`an_open_tree_keeps_its_cursor_row_across_a_cycle`]: its transcript
/// lives in [`Model::ai_panel`], which a placement flip never reaches.
#[test]
fn an_open_panel_keeps_its_transcript_across_a_cycle() {
    use crate::native::geometry::{NativeSurface, SurfacePlacement};

    let mut m = focused_windowed_agent();
    m.ai_panel_mut().transcript.append_or_extend(
        Some("m0"),
        "a message the cycle must not lose",
        crate::native::ai_panel::TranscriptRole::Agent,
    );
    let before = panel_transcript_texts(&m);

    // same unconfigured floor as the tree's own cycle pin: windowed ->
    // overlay -> overlay, named so a ring that never moves the panel
    // passes nothing here by accident.
    let expected_placement = [
        SurfacePlacement::Windowed,
        SurfacePlacement::Overlay,
        SurfacePlacement::Overlay,
    ];
    for expected in expected_placement {
        let _ = update(&mut m, cycle_surfaces_invoke());
        assert_eq!(
            m.surfaces.layout(NativeSurface::Agent).placement,
            expected,
            "the ring did not move the panel to its own next stop"
        );
        assert_eq!(
            panel_transcript_texts(&m),
            before,
            "a placement cycle step touched a transcript a placement change never owns"
        );
        assert!(
            m.ai_panel_overlay_open(),
            "a cycle step closed the panel rather than moving where it draws"
        );
    }
}

/// A cycle step taken while the tree's open is still pending retires that
/// open: the generation moves, so the stale reply below reads as one, and
/// `pending_open` clears since nothing here is waiting on the retired call's
/// outcome any more.
#[test]
fn a_cycle_step_retires_a_pending_open_instead_of_leaving_it_to_land() {
    use crate::native::geometry::NativeSurface;

    let mut m = windowed_tree_model();
    // the shared ring starts at its own `config` stop, which this fixture's
    // explicit `Windowed` layout already sits at (`advance_ring`'s doc);
    // one throwaway step first moves the ring itself to the `windowed`
    // stop with nothing to retile yet, so the step under test is the one
    // that actually steps the tree on to `overlay`
    let _ = update(&mut m, cycle_surfaces_invoke());

    let effects = update(&mut m, tree_toggle());
    let stale_generation = opened_generation(&effects);
    assert!(
        m.surfaces.pending_open(NativeSurface::Tree),
        "the open must be pending before the window it asked for lands"
    );

    let _ = update(&mut m, cycle_surfaces_invoke());
    assert_ne!(
        m.surfaces.generation(NativeSurface::Tree),
        stale_generation,
        "a retile taken mid-open must retire the open in flight"
    );
    assert!(
        !m.surfaces.pending_open(NativeSurface::Tree),
        "nothing is waiting on the retired open's own reply any more"
    );

    let effects = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: stale_generation,
            surface: NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::CloseNativeWindow { win })] if *win == TREE_WIN.0
        ),
        "the retired open's own late reply must close the window it names: {effects:?}"
    );
    assert!(
        m.engine
            .grids()
            .native_window(NativeSurface::Tree)
            .is_none(),
        "a stale reply must never claim the window it names"
    );
}

/// [`a_cycle_step_retires_a_pending_open_instead_of_leaving_it_to_land`],
/// through `:View ai close`: the one close a windowed surface answers with
/// no live focus to gate it on, since `close_windowed_agent` is reachable
/// the moment the panel is windowed at all, pending open included.
#[test]
fn closing_a_pending_windowed_agent_retires_its_open_instead_of_leaving_it_to_land() {
    use crate::native::geometry::NativeSurface;

    let mut m = windowed_agent_model();
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    let stale_generation = opened_generation(&effects);
    assert!(m.surfaces.pending_open(NativeSurface::Agent));

    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "close".to_string(),
        },
    );
    assert_ne!(
        m.surfaces.generation(NativeSurface::Agent),
        stale_generation
    );
    assert!(!m.surfaces.pending_open(NativeSurface::Agent));

    let effects = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: stale_generation,
            surface: NativeSurface::Agent,
            win: crate::events::WinHandle(9001),
        },
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::CloseNativeWindow { win })] if *win == 9001
        ),
        "the retired open's own late reply must close the window it names: {effects:?}"
    );
}

/// A gaps flip changes what every window owes, including those whose slot
/// stayed: [`GridRegistry::pending_inner_request`] keys its guard on
/// `(slot, look, margin_top)`, so the look half of that key alone is enough
/// to force a resend. A flip to gapless sends `(0, 0)` -- nvim reads a
/// non-positive request as none at all and hands the window its whole slot
/// back -- and a flip to gapped resends every inset, even for a window that
/// never moved.
#[test]
fn toggle_gaps_reattaches_the_outer_grid_and_resends_every_request() {
    let mut m = vsplit_model();
    m.look = crate::model::Look::new(crate::model::Panes::Tiles, true);

    let effects = update(&mut m, gaps_invoke());
    let resizes = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Rpc(RpcCall::TryResize { .. })))
        .count();
    assert_eq!(
        resizes, 1,
        "the outer grid must reattach exactly once: {effects:?}"
    );
    let gapless: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::TryResizeGrid {
                grid,
                width,
                height,
            }) => Some((*grid, *width, *height)),
            _ => None,
        })
        .collect();
    assert_eq!(
        gapless.len(),
        2,
        "both window grids must resend under the new look: {effects:?}"
    );
    assert!(
        gapless.iter().all(|(_, w, h)| *w == 0 && *h == 0),
        "a flip to gapless must send (0, 0), not the slot it already held: {gapless:?}"
    );

    let effects = update(&mut m, gaps_invoke());
    let gapped: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::TryResizeGrid {
                grid,
                width,
                height,
            }) => Some((*grid, *width, *height)),
            _ => None,
        })
        .collect();
    assert_eq!(
        gapped.len(),
        2,
        "both window grids must resend on the way back too: {effects:?}"
    );
    assert!(
        gapped.iter().all(|(_, w, h)| *w != 0 || *h != 0),
        "a flip to gapped must resend a real inset, even for a window that \
         never moved: {gapped:?}"
    );
}

/// A resize key inside the stream's own left tile carries the stepped
/// share to nvim as a width, the same axis [`a_resize_key_in_the_windowed_tree_resizes_its_window`]
/// asserts for the sidebar -- proving `resize_windowed_step`'s width arm
/// and its wiring through `notifications_pane_key`.
#[test]
fn a_resize_key_in_the_windowed_stream_resizes_its_width_on_a_side_anchor() {
    let mut m = focused_windowed_notifications();
    let before = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Notifications)
        .size;
    let effects = update(&mut m, key("<S-Right>"));
    let after = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Notifications)
        .size;
    assert_ne!(after, before, "the key stepped no share at all");
    let cells = crate::native::geometry::share(m.engine.grids().global().size().0, after).max(1);
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::SetWindowSize {
                win,
                width: Some(width),
                height: None,
                ..
            })] if *win == NOTIFICATIONS_WIN.0 && *width == cells
        ),
        "a left-anchored stream must resize in columns, not rows: {effects:?}"
    );
}

/// The same key, with the stream pinned to the bottom edge instead: the
/// stepped share now has to reach nvim as a height, since
/// [`resize_windowed_step`] follows
/// `WinSplit::for_anchor(anchor).is_vertical()`.
#[test]
fn a_resize_key_in_the_windowed_ticker_resizes_its_height_on_a_top_or_bottom_anchor() {
    let mut m = focused_windowed_notifications();
    let before = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Notifications)
        .size;
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Notifications,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            crate::native::geometry::Anchor::Bottom,
            before,
        ),
    );
    let effects = update(&mut m, key("<S-Right>"));
    let after = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Notifications)
        .size;
    assert_ne!(after, before, "the key stepped no share at all");
    let cells = crate::native::geometry::share(m.engine.grids().global().size().1, after).max(1);
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::SetWindowSize {
                win,
                width: None,
                height: Some(height),
                ..
            })] if *win == NOTIFICATIONS_WIN.0 && *height == cells
        ),
        "a bottom-anchored ticker must resize in rows, not columns: {effects:?}"
    );
}

/// Two windowed surfaces pinned to the same edge keep one width: resizing
/// the focused one has to carry its stepped share onto the other's own
/// layout too, in the model alone, so a later open of the sibling does not
/// reopen it at a stale share nvim's own `win_pos` would then have to
/// correct.
#[test]
fn resizing_a_windowed_sidebar_carries_its_new_width_to_a_sibling_stacked_on_the_same_edge() {
    let mut m = focused_windowed_agent();
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Notifications,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            crate::native::geometry::Anchor::Right,
            m.surfaces
                .layout(crate::native::geometry::NativeSurface::Agent)
                .size,
        ),
    );
    let _ = update(&mut m, key("<S-Right>"));
    let agent_after = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Agent)
        .size;
    let stream_after = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Notifications)
        .size;
    assert_eq!(
        agent_after, stream_after,
        "a sibling pinned to the same edge must follow the resized share, not \
         keep its own stale one"
    );
}

/// The sibling sync above carries a resized sidebar's new share into the
/// other windowed surface's `layout.size`; it has to carry the same number
/// into that surface's own loose field too (`tree_width_pct` or
/// `ai_panel_width_pct`), since that field is what its own resize key
/// steps from and what an overlay open of it reads.
#[test]
fn resizing_a_windowed_sidebar_carries_its_new_width_into_a_siblings_own_loose_field() {
    let mut m = focused_windowed_tree();
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            m.surfaces
                .layout(crate::native::geometry::NativeSurface::Tree)
                .anchor,
            m.ai_panel_width_pct,
        ),
    );
    let before = m.ai_panel_width_pct;
    let _ = update(&mut m, key("<S-Right>"));
    assert_ne!(
        m.ai_panel_width_pct, before,
        "the sibling's own loose copy of its share must follow the resize too"
    );
    assert_eq!(
        m.ai_panel_width_pct,
        m.surfaces
            .layout(crate::native::geometry::NativeSurface::Agent)
            .size,
        "the loose field and the layout must agree after the carry"
    );
}

/// A width stepped while the tree floats has to survive the next ring step
/// to windowed: `open_native_window` reads `layout.size` alone, so a resize
/// taken as an overlay that never wrote it back would open the window at
/// whatever share the config or the last windowed spell left there, and the
/// one the user just chose would be lost.
#[test]
fn a_width_stepped_while_the_tree_floats_survives_the_next_ring_step_to_windowed() {
    use crate::native::geometry::NativeSurface;

    let mut m = model();
    m.surfaces.set_layout(
        NativeSurface::Tree,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Overlay,
            crate::native::geometry::Anchor::Left,
            30,
        ),
    );
    let _ = update(&mut m, tree_toggle());
    let before = m.tree_width_pct;
    let _ = update(&mut m, key("<S-Right>"));
    let stepped = m.tree_width_pct;
    assert_ne!(stepped, before, "the key must step the float's own share");
    assert_eq!(
        m.surfaces.layout(NativeSurface::Tree).size,
        stepped,
        "the stepped share must already sit in the layout, not just in tree_width_pct"
    );

    let effects = update(&mut m, cycle_surfaces_invoke());
    let opened = effects.iter().find_map(|effect| match effect {
        Effect::Rpc(RpcCall::OpenNativeWindow { surface, size, .. })
            if *surface == NativeSurface::Tree =>
        {
            Some(*size)
        }
        _ => None,
    });
    assert_eq!(
        opened,
        Some(stepped),
        "the ring step must open the window at the width the user left the float at"
    );
}

/// A second windowed surface opening onto an edge a first one already
/// holds sets the shared nvim column's width to its own size (the open
/// chunk's stacking branch: `nvim_win_set_width`/`nvim_win_set_height` on
/// either window in a shared column resizes both), so the reply that
/// claims its window has to carry that width into the sibling's own loose
/// field exactly as a resize key does. Left unsynced, the tree's model
/// share stays at whatever it opened with while the column nvim actually
/// drew is at the agent panel's own newly opened share.
#[test]
fn a_second_surface_opening_onto_a_shared_edge_carries_its_size_into_the_first_ones_model_share() {
    let mut m = focused_windowed_tree();
    let anchor = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Tree)
        .anchor;
    let before = m.tree_width_pct;
    let newcomer_size = if before < 50 { before + 7 } else { before - 7 };
    m.surfaces.set_layout(
        crate::native::geometry::NativeSurface::Agent,
        crate::native::geometry::SurfaceLayout::new(
            crate::native::geometry::SurfacePlacement::Windowed,
            anchor,
            newcomer_size,
        ),
    );
    m.ai_trusted = true;

    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ai".to_string(),
            verb: "open".to_string(),
        },
    );
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );

    assert_eq!(
        m.tree_width_pct, newcomer_size,
        "the tree's own loose share must follow the agent panel's open onto \
         the same edge"
    );
    assert_eq!(
        m.surfaces
            .layout(crate::native::geometry::NativeSurface::Tree)
            .size,
        newcomer_size,
        "the tree's layout must agree with the loose field after the carry"
    );
}

/// `<C-w>>`/`<C-w><` -- nvim's own window-resize chord, two keys where the
/// tests above press one -- resolves inside a windowed tree exactly as the
/// single key does: the chord's first key arms `model.pending_chord` and the
/// dispatch guard has to let it survive `Focus::Pane(Tree)`, which holds no
/// [`OverlayKind`] for the guard's original overlay-only check to find.
#[test]
fn the_resize_chord_resolves_inside_a_windowed_tree() {
    let mut m = focused_windowed_tree();
    let before = m.tree_width_pct;

    let effects = update(&mut m, key("<C-w>"));
    assert!(effects.is_empty(), "the first key decides nothing yet");
    assert_eq!(m.tree_width_pct, before, "and moves nothing yet");

    let effects = update(&mut m, key(">"));
    assert_ne!(
        m.tree_width_pct, before,
        "the chord stepped no share at all"
    );
    let cells =
        crate::native::geometry::share(m.engine.grids().global().size().0, m.tree_width_pct).max(1);
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::SetWindowSize {
                win,
                width: Some(width),
                height: None,
                ..
            })] if *win == TREE_WIN.0 && *width == cells
        ),
        "the chord's resize never reached the window: {effects:?}"
    );
}

/// [`the_resize_chord_resolves_inside_a_windowed_tree`], for the agent
/// panel.
#[test]
fn the_resize_chord_resolves_inside_a_windowed_agent_panel() {
    let mut m = focused_windowed_agent();
    let before = m.ai_panel_width_pct;

    let _ = update(&mut m, key("<C-w>"));
    assert_eq!(m.ai_panel_width_pct, before, "the first key moves nothing");

    let effects = update(&mut m, key(">"));
    assert_ne!(
        m.ai_panel_width_pct, before,
        "the chord stepped no share at all"
    );
    let cells =
        crate::native::geometry::share(m.engine.grids().global().size().0, m.ai_panel_width_pct)
            .max(1);
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::SetWindowSize {
                win,
                width: Some(width),
                height: None,
                ..
            })] if *win == AGENT_WIN.0 && *width == cells
        ),
        "the chord's resize never reached the window: {effects:?}"
    );
}

/// [`the_resize_chord_resolves_inside_a_windowed_tree`], for the
/// notification stream.
#[test]
fn the_resize_chord_resolves_inside_a_windowed_stream() {
    let mut m = focused_windowed_notifications();
    let before = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Notifications)
        .size;

    let _ = update(&mut m, key("<C-w>"));
    let effects = update(&mut m, key("<lt>"));
    let after = m
        .surfaces
        .layout(crate::native::geometry::NativeSurface::Notifications)
        .size;
    assert_ne!(after, before, "the chord stepped no share at all");
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::SetWindowSize {
                win,
                width: Some(_),
                height: None,
                ..
            })] if *win == NOTIFICATIONS_WIN.0
        ),
        "the chord's resize never reached the window: {effects:?}"
    );
}

/// Every windowed surface that owns a `<C-w>` resize chord of its own
/// (tree, agent panel, stream) against every shape a follower can take:
/// one this build resolves as its own resize, which must never reach nvim
/// at all, and one it does not, which must reach nvim as the prefix and
/// the follower together -- never the prefix alone, with the follower left
/// to complete a window command nvim is still waiting on.
#[test]
fn ctrl_w_prefix_and_follower_travel_together_for_every_windowed_surface() {
    struct Case {
        name: &'static str,
        model: fn() -> Model,
        follower: &'static str,
        resolved_in_view: bool,
    }
    let cases = [
        Case {
            name: "tree resize",
            model: focused_windowed_tree,
            follower: ">",
            resolved_in_view: true,
        },
        Case {
            name: "tree switch",
            model: focused_windowed_tree,
            follower: "w",
            resolved_in_view: false,
        },
        Case {
            name: "tree jump to previous",
            model: focused_windowed_tree,
            follower: "p",
            resolved_in_view: false,
        },
        Case {
            name: "agent resize",
            model: focused_windowed_agent,
            follower: ">",
            resolved_in_view: true,
        },
        Case {
            name: "agent switch",
            model: focused_windowed_agent,
            follower: "w",
            resolved_in_view: false,
        },
        Case {
            name: "agent jump to previous",
            model: focused_windowed_agent,
            follower: "p",
            resolved_in_view: false,
        },
        Case {
            name: "stream resize",
            model: focused_windowed_notifications,
            follower: "<lt>",
            resolved_in_view: true,
        },
        Case {
            name: "stream switch",
            model: focused_windowed_notifications,
            follower: "w",
            resolved_in_view: false,
        },
        Case {
            name: "stream jump to previous",
            model: focused_windowed_notifications,
            follower: "p",
            resolved_in_view: false,
        },
        // nvim's own next-window chord, typed the way muscle memory
        // types it: the resolver re-arms `pending_chord` for a follower
        // that completes nothing, keeping the prefix, and each pane owns no
        // share for either tap to step, so the pair must reach nvim
        // together and leave nothing armed behind it.
        Case {
            name: "tree next window",
            model: focused_windowed_tree,
            follower: "<C-w>",
            resolved_in_view: false,
        },
        Case {
            name: "agent next window",
            model: focused_windowed_agent,
            follower: "<C-w>",
            resolved_in_view: false,
        },
        Case {
            name: "stream next window",
            model: focused_windowed_notifications,
            follower: "<C-w>",
            resolved_in_view: false,
        },
    ];
    for case in cases {
        let mut m = (case.model)();
        let armed = update(&mut m, key("<C-w>"));
        assert!(
            armed.is_empty(),
            "{}: the prefix alone must reach nvim nothing at all: {armed:?}",
            case.name
        );
        let effects = update(&mut m, key(case.follower));
        if case.resolved_in_view {
            assert!(
                !effects
                    .iter()
                    .any(|e| matches!(e, Effect::Rpc(RpcCall::Input { .. }))),
                "{}: a follower this build resolves as its own must never \
                 reach nvim: {effects:?}",
                case.name
            );
        } else {
            assert!(
                matches!(
                    &effects[..],
                    [
                        Effect::Rpc(RpcCall::Input { notation }),
                        Effect::Rpc(RpcCall::ConfirmWindowLeave),
                    ] if *notation == format!("<C-w>{}", case.follower)
                ),
                "{}: the prefix and the follower must reach nvim together: \
                 {effects:?}",
                case.name
            );
        }
        assert!(
            m.pending_chord.is_none(),
            "{}: nothing may stay armed once the follower has been \
             resolved: {:?}",
            case.name,
            m.pending_chord
        );
    }
}

/// The palette has no share of its own for the chord to step -- it paints
/// a cover tile with no nvim window and no [`resize_windowed_step`]-style
/// sidebar geometry behind it -- so its own contract is narrower: the chord must
/// not be eaten by the dispatch guard the way a stale prefix from another
/// surface would be. Both keys reach nvim as ordinary input, the same path
/// [`a_key_in_the_windowed_palette_reaches_the_engine`] proves for a plain
/// character, and nvim's own `<C-w>>` handling does the rest.
///
/// Checking the two `Input` effects alone cannot fail: the palette's own
/// key arm forwards every notation unconditionally and never calls
/// [`take_binding`], so nothing in this path can intercept a key whatever
/// the chord machinery does with it. `model.pending_chord` is what a
/// mistaken future wiring of the palette through the shared
/// tree/agent/stream binding lookup would actually touch, so that is the
/// state this pins: unarmed before, still unarmed after, on both keys.
#[test]
fn the_resize_chords_first_key_survives_inside_a_windowed_palette() {
    let mut m = windowed_palette_model();
    let _ = update(&mut m, cmdline_show());
    assert_eq!(
        m.focus(),
        Focus::Engine,
        "a windowed palette carries no pane for nvim's cursor to sit in"
    );
    assert!(
        m.pending_chord.is_none(),
        "nothing armed a chord before either key was pressed"
    );

    let effects = update(&mut m, key("<C-w>"));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<C-w>"
        ),
        "the chord's first key must reach nvim, not be swallowed waiting \
         for a follower this surface never resolves itself: {effects:?}"
    );
    assert!(
        m.pending_chord.is_none(),
        "the palette's key arm armed a chord prefix it never consumes: {:?}",
        m.pending_chord
    );
    let effects = update(&mut m, key(">"));
    assert!(
        matches!(
            &effects[..],
            [Effect::Rpc(RpcCall::Input { notation })] if notation == ">"
        ),
        "the chord's second key must reach nvim too: {effects:?}"
    );
    assert!(
        m.pending_chord.is_none(),
        "a chord prefix survived the follower that should have consumed it: {:?}",
        m.pending_chord
    );
}

/// Unlike the resize chord, `<C-w>w` (switch to the next window) names no
/// action this build claims -- both keys have to reach nvim raw, together,
/// or the windowed stream would swallow an ordinary window command as a
/// no-op history keystroke. The prefix is held until its follower arrives:
/// nvim must never be told a window command is coming and then be left
/// without a follower, which is what the resize chord below would do to it.
/// See [`the_resize_chord_resolves_inside_a_windowed_stream`] for the
/// sibling chord this same `<C-w>` prefix also has to still resolve.
#[test]
fn a_window_command_the_resize_chord_does_not_claim_still_reaches_nvim_from_the_stream() {
    let mut m = focused_windowed_notifications();

    let effects = update(&mut m, key("<C-w>"));
    assert!(
        effects.is_empty(),
        "the prefix alone must reach nvim nothing until its follower is known: {effects:?}"
    );
    let effects = update(&mut m, key("w"));
    assert!(
        matches!(
            &effects[..],
            [
                Effect::Rpc(RpcCall::Input { notation }),
                Effect::Rpc(RpcCall::ConfirmWindowLeave),
            ] if notation == "<C-w>w"
        ),
        "the prefix and the follower must reach nvim together, not be lost \
         to history navigation: {effects:?}"
    );
}

/// `Msg::FeatureInvoke { feature: "window", .. }`, as a chord or a leader
/// key sends it.
fn window_invoke(verb: &str) -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: "window".to_string(),
        verb: verb.to_string(),
    }
}

/// A lone window filling the whole editor area, wide -- `window new`'s
/// vertical-split case.
fn wide_single_window_model() -> Model {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            },
            UiEvent::GridResize {
                grid: 2,
                width: 80,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(2000),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
        ]),
    );
    m
}

/// The same lone window, narrow and tall -- `window new`'s
/// horizontal-split case.
fn tall_single_window_model() -> Model {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 10,
            height: 24,
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 10,
                height: 24,
            },
            UiEvent::GridResize {
                grid: 2,
                width: 10,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(2001),
                startrow: 0,
                startcol: 0,
                width: 10,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
        ]),
    );
    m
}

/// `window new` reads the focused tile's own rect: a wide tile splits
/// beside itself, a tall one below.
#[test]
fn a_new_tile_splits_the_longer_side() {
    let mut wide = wide_single_window_model();
    let effects = update(&mut wide, window_invoke("new"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<C-w>v"
        ),
        "a wide tile must split vertically: {effects:?}"
    );

    let mut tall = tall_single_window_model();
    let effects = update(&mut tall, window_invoke("new"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<C-w>s"
        ),
        "a tall tile must split horizontally: {effects:?}"
    );
}

/// nvim's report of the layout `redraw` lays out over `m`'s own: every
/// tiled window `m` lays out, moved to where a `WinPos` in `redraw` puts
/// it, less the windows `redraw` hides or closes, with the cursor in the
/// grid a `GridCursorGoto` in it names. `zoom` is the window nvim keeps a
/// zoom around, 0 for none. A window is squeezed on both axes where
/// `squeezed` names it, or, with `None`, on each axis it is one cell
/// across.
fn layout_report(
    m: &Model,
    redraw: &Msg,
    zoom: u64,
    squeezed: Option<&[u64]>,
) -> crate::native::placement::LayoutReport {
    use crate::grid::registry::PaneKind;
    type Slot = (u16, u16, u16, u16);
    let grids = m.engine.grids();
    let mut windows: Vec<(GridId, u64, Slot)> = grids
        .panes_in_z_order()
        .into_iter()
        .filter(|pane| {
            pane.id != GLOBAL_GRID
                && matches!(pane.kind, PaneKind::Window | PaneKind::Native { .. })
        })
        .filter_map(|pane| {
            let win = grids.window_handle(pane.id)?;
            Some((pane.id, win.0, pane.slot))
        })
        .collect();
    let mut current = grids.focused_window_grid();
    let Msg::Redraw(events) = redraw else {
        panic!("a layout is laid out by a redraw");
    };
    let cells = |n: u64| u16::try_from(n).unwrap_or(u16::MAX);
    for event in events {
        match event {
            UiEvent::WinPos {
                grid,
                win,
                startrow,
                startcol,
                width,
                height,
            } => {
                windows.retain(|window| window.0 != GridId(*grid));
                windows.push((
                    GridId(*grid),
                    win.0,
                    (
                        cells(*startrow),
                        cells(*startcol),
                        cells(*width),
                        cells(*height),
                    ),
                ));
            }
            UiEvent::WinHide { grid } | UiEvent::WinClose { grid } => {
                windows.retain(|window| window.0 != GridId(*grid));
            }
            UiEvent::GridCursorGoto { grid, .. } => current = Some(GridId(*grid)),
            _ => {}
        }
    }
    let current = current
        .and_then(|grid| {
            windows
                .iter()
                .find(|window| window.0 == grid)
                .map(|window| window.1)
                .or_else(|| grids.window_handle(grid).map(|win| win.0))
        })
        .unwrap_or(0);
    crate::native::placement::LayoutReport {
        tab: 1,
        generation: m.surfaces.layout_generation(),
        zoom,
        current,
        focus: (20, 1),
        windows: windows
            .into_iter()
            .map(|(_, win, (row, col, width, height))| {
                let named = squeezed.map(|at| at.contains(&win));
                crate::native::placement::WindowReport {
                    win,
                    width,
                    height,
                    row,
                    col,
                    narrowest: named.unwrap_or(width <= 1),
                    shortest: named.unwrap_or(height <= 1),
                    frame: None,
                }
            })
            .collect(),
    }
}

/// Feeds `m` nvim's report of the layout `redraw` lays out, as
/// [`layout_report`] reads it, and then `redraw`, the order nvim sends
/// them in. Answers the effects of both.
fn reported(m: &mut Model, redraw: Msg, zoom: u64, squeezed: Option<&[u64]>) -> Vec<Effect> {
    let report = layout_report(m, &redraw, zoom, squeezed);
    let mut effects = update(m, Msg::LayoutReported(report));
    effects.extend(update(m, redraw));
    effects
}

/// `window zoom` fills whichever tile is focused, and the second press
/// restores the zoom nvim answered with.
///
/// The second press's `WinPos` pair is a real nvim's own answer to
/// `<C-w>_<C-w>|` against an 80-column, 24-row `vsplit` (`nvim --headless
/// -u NONE -i NONE --cmd 'set lines=24 columns=80' -c vsplit -c 'wincmd _'
/// -c 'wincmd |'`, then `winwidth()`/`winheight()` on each window): the
/// sibling keeps its own one-cell separator column and is squeezed to
/// `winminwidth`'s default of 1, so the focused window lands at 78, never
/// the 80 a `focused == tiled_bounds` reading would require.
#[test]
fn zoom_fills_the_screen_and_the_second_press_puts_the_layout_back() {
    let mut m = vsplit_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridCursorGoto {
            grid: 6,
            row: 0,
            col: 0,
        }]),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "a window whose sibling is not yet squeezed to its minimum must fill: {effects:?}"
    );

    let _ = reported(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: 6,
                win: crate::events::WinHandle(1003),
                startrow: 0,
                startcol: 0,
                width: 78,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 5,
                win: crate::events::WinHandle(1002),
                startrow: 0,
                startcol: 79,
                width: 1,
                height: 24,
            },
            UiEvent::Flush,
        ]),
        1003,
        None,
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, sizes, .. })] if sizes.is_empty()
        ),
        "the second press must restore the zoom nvim showed: {effects:?}"
    );
}

/// `window flip` turns a side-by-side pair into a stacked one and back,
/// read off the two tiled panes' own rects.
#[test]
fn flip_turns_a_side_by_side_pair_into_a_stacked_one_and_back() {
    let mut side_by_side = vsplit_model();
    let effects = update(&mut side_by_side, window_invoke("flip"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<C-w>t<C-w>K"
        ),
        "a side-by-side pair must stack: {effects:?}"
    );

    let mut stacked = model();
    let _ = update(
        &mut stacked,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut stacked,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width: 80,
                height: 24,
            },
            UiEvent::GridResize {
                grid: 6,
                width: 80,
                height: 11,
            },
            UiEvent::GridResize {
                grid: 5,
                width: 80,
                height: 12,
            },
            UiEvent::WinPos {
                grid: 6,
                win: crate::events::WinHandle(1003),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 11,
            },
            UiEvent::WinPos {
                grid: 5,
                win: crate::events::WinHandle(1002),
                startrow: 12,
                startcol: 0,
                width: 80,
                height: 12,
            },
        ]),
    );
    let effects = update(&mut stacked, window_invoke("flip"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::Input { notation })] if notation == "<C-w>t<C-w>H"
        ),
        "a stacked pair must go side by side: {effects:?}"
    );
}

/// A windowed tree sidebar is no tile to `new` and `flip`, which read
/// [`tiled_panes`](super::window_verbs) off buffer windows alone, so neither
/// acts on the sidebar or counts it toward the pair `flip` answers to.
/// `zoom` reads the sidebar as a window like any other: from the sidebar it
/// zooms the sidebar and a second press puts the layout back, and from the
/// buffer window beside the sidebar it zooms that window.
#[test]
fn window_verbs_split_and_flip_buffer_windows_and_zoom_the_sidebar_too() {
    let mut cursor_in_sidebar = focused_windowed_tree();
    let effects = update(&mut cursor_in_sidebar, window_invoke("new"));
    assert!(
        visible_texts(&cursor_in_sidebar)
            .iter()
            .any(|line| line.contains("window new")),
        "the cursor sits in the sidebar, not a tile: {effects:?} {:?}",
        visible_texts(&cursor_in_sidebar)
    );

    let mut zoom_from_sidebar = focused_windowed_tree();
    let effects = update(&mut zoom_from_sidebar, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the sidebar zooms: {effects:?}"
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::ConfirmWindowLeave))),
        "a zoom moves no cursor, so nvim is not asked where it went: {effects:?}"
    );
    assert_eq!(
        zoom_from_sidebar.engine.grids().native_pane_focus(),
        Some(crate::native::geometry::NativeSurface::Tree),
        "the zoomed sidebar lost the keyboard"
    );
    assert!(
        !visible_texts(&zoom_from_sidebar)
            .iter()
            .any(|line| line.contains("window zoom")),
        "zoom from the sidebar raised a notice: {:?}",
        visible_texts(&zoom_from_sidebar)
    );
    let _ = reported(
        &mut zoom_from_sidebar,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: TREE_WIN,
                startrow: 0,
                startcol: 0,
                width: 78,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 79,
                width: 1,
                height: 24,
            },
            UiEvent::Flush,
        ]),
        TREE_WIN.0,
        None,
    );
    let effects = update(&mut zoom_from_sidebar, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, sizes, .. })]
                if sizes.as_slice() == [(TREE_WIN.0, Some(24), None)]
        ),
        "the zoomed sidebar goes back to its 30% share and the rest equalize: {effects:?}"
    );
    assert_eq!(
        zoom_from_sidebar.engine.grids().native_pane_focus(),
        Some(crate::native::geometry::NativeSurface::Tree),
        "the equalized sidebar lost the keyboard"
    );
    let effects = reported(
        &mut zoom_from_sidebar,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: TREE_WIN,
                startrow: 0,
                startcol: 0,
                width: 24,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 25,
                width: 55,
                height: 24,
            },
            UiEvent::Flush,
        ]),
        0,
        None,
    );
    assert!(
        zoom_from_sidebar.surfaces.zooms.is_empty() && !resizes(&effects),
        "the layout put back ends the zoom and sends nothing more: {effects:?} {:?}",
        zoom_from_sidebar.surfaces.zooms
    );

    let mut zoom_beside_sidebar = focused_windowed_tree();
    let _ = update(
        &mut zoom_beside_sidebar,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let effects = update(&mut zoom_beside_sidebar, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the buffer beside the sidebar zooms: {effects:?}"
    );
    let _ = reported(
        &mut zoom_beside_sidebar,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: TREE_WIN,
                startrow: 0,
                startcol: 0,
                width: 1,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 2,
                width: 78,
                height: 24,
            },
            UiEvent::Flush,
        ]),
        1000,
        None,
    );
    let effects = update(&mut zoom_beside_sidebar, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, sizes, .. })]
                if sizes.as_slice() == [(TREE_WIN.0, Some(24), None)]
        ),
        "the squeezed sidebar goes back to its share as the buffer equalizes: {effects:?}"
    );

    // the sidebar plus its one buffer window is two panes in
    // `panes_in_z_order`, exactly `flip`'s pair shape, so this is the case
    // most likely to slip through counting the sidebar as a tile
    let mut sidebar_and_one_buffer = focused_windowed_tree();
    let effects = update(&mut sidebar_and_one_buffer, window_invoke("flip"));
    assert!(
        visible_texts(&sidebar_and_one_buffer)
            .iter()
            .any(|line| line.contains("window flip")),
        "one buffer window is not a pair to flip: {effects:?} {:?}",
        visible_texts(&sidebar_and_one_buffer)
    );
}

/// `tree | (wide over (left | right))` on 80 columns, `wide` taking every
/// column the tree leaves, behind one flush.
fn wide_over_pair_placed(tree: u64, left: u64, right: u64) -> Msg {
    let mut events = vec![UiEvent::WinPos {
        grid: TREE_GRID,
        win: TREE_WIN,
        startrow: 0,
        startcol: 0,
        width: tree,
        height: 24,
    }];
    for (grid, win, startrow, startcol, width, height) in [
        (2, 1000, 0, tree, 80 - tree, 11),
        (3, 1001, 12, tree, left, 12),
        (4, 1002, 12, tree + left + 1, right, 12),
    ] {
        events.push(UiEvent::GridResize {
            grid,
            width,
            height,
        });
        events.push(UiEvent::WinPos {
            grid,
            win: crate::events::WinHandle(win),
            startrow,
            startcol,
            width,
            height,
        });
    }
    events.push(UiEvent::Flush);
    Msg::Redraw(events)
}

/// A tree width nvim reports beside a window opened since, after a layout
/// evened out around it, or on a screen that grew and handed the tree the
/// new columns, is no width the person gave it, and the share stays.
#[test]
fn a_tree_width_beside_a_new_window_or_a_new_screen_is_no_share() {
    let tree = crate::native::geometry::NativeSurface::Tree;
    let mut split = focused_windowed_tree();
    let _ = resized_in_nvim(
        &mut split,
        Msg::Redraw(vec![
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: TREE_WIN,
                startrow: 0,
                startcol: 0,
                width: 10,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 10,
                width: 70,
                height: 12,
            },
            UiEvent::GridResize {
                grid: 3,
                width: 70,
                height: 11,
            },
            UiEvent::WinPos {
                grid: 3,
                win: crate::events::WinHandle(1001),
                startrow: 13,
                startcol: 10,
                width: 70,
                height: 11,
            },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(split.surfaces.layout(tree).size, 30, "beside a new window");

    let mut evened = focused_windowed_tree();
    let _ = update(&mut evened, wide_over_pair_placed(24, 27, 28));
    let _ = resized_in_nvim(&mut evened, wide_over_pair_placed(10, 34, 35));
    assert_eq!(
        evened.surfaces.layout(tree).size,
        30,
        "with a layout evened out"
    );

    let mut grown = focused_windowed_tree();
    let _ = update(&mut grown, grid_resized(94, 24));
    let _ = resized_in_nvim(&mut grown, tree_and_buffer_placed(38, 56));
    assert_eq!(grown.surfaces.layout(tree).size, 30, "on a wider screen");
}

/// The tree's window placed at `tree` columns and the buffer window beside
/// it at `buffer`, flush against it as [`focused_windowed_tree`]
/// lays the two out, behind one flush.
fn tree_and_buffer_placed(tree: u64, buffer: u64) -> Msg {
    Msg::Redraw(vec![
        UiEvent::WinPos {
            grid: TREE_GRID,
            win: TREE_WIN,
            startrow: 0,
            startcol: 0,
            width: tree,
            height: 24,
        },
        UiEvent::WinPos {
            grid: 2,
            win: crate::events::WinHandle(1000),
            startrow: 0,
            startcol: tree,
            width: buffer,
            height: 24,
        },
        UiEvent::Flush,
    ])
}

/// A sidebar at its minimum, or one squeezing its one neighbour to the
/// minimum, keeps the share it had: nvim reports the same layouts for a
/// `<C-w>|` in the neighbour or in the sidebar, which is a zoom by hand.
/// The cursor entering the squeezed window afterwards widens it to
/// `winwidth`, which leaves the share alone as well, and so does a nudge
/// that leaves the sidebar wider than the widest share. A drag to a width
/// inside the shares is taken.
#[test]
fn a_sidebar_at_either_extreme_keeps_its_share() {
    let tree = crate::native::geometry::NativeSurface::Tree;
    let mut narrow = focused_windowed_tree();
    let _ = resized_in_nvim(&mut narrow, tree_and_buffer_placed(1, 79));
    assert_eq!(
        narrow.surfaces.layout(tree).size,
        30,
        "the sidebar at its minimum was taken as its share"
    );
    let _ = resized_in_nvim(&mut narrow, tree_and_buffer_placed(20, 60));
    assert_eq!(
        narrow.surfaces.layout(tree).size,
        30,
        "the sidebar entered from its minimum was taken as its share"
    );

    let mut wide = focused_windowed_tree();
    let _ = resized_in_nvim(&mut wide, tree_and_buffer_placed(79, 1));
    assert_eq!(
        wide.surfaces.layout(tree).size,
        30,
        "the sidebar squeezing its neighbour to the minimum was taken as its share"
    );
    let _ = resized_in_nvim(&mut wide, tree_and_buffer_placed(60, 20));
    assert_eq!(
        wide.surfaces.layout(tree).size,
        30,
        "the neighbour entered from its minimum gave the sidebar a share"
    );
    let _ = resized_in_nvim(&mut wide, tree_and_buffer_placed(58, 22));
    assert_eq!(
        wide.surfaces.layout(tree).size,
        30,
        "a nudge from the maximised sidebar, still wider than the widest share, was taken"
    );
    let _ = resized_in_nvim(&mut wide, tree_and_buffer_placed(50, 30));
    assert_eq!(
        wide.surfaces.layout(tree).size,
        63,
        "a drag after the zoom by hand ended gave the sidebar no share"
    );
}

/// A terminal resize puts the tree back at its share with a request that
/// spreads the cells it takes over every window beside it, two buffers or
/// three, so the window next to it never pays alone. A resize key on the
/// tree moves its edge, so the window next to it pays, as a dragged
/// separator moves it.
#[test]
fn a_terminal_resize_spreads_the_trees_share_over_the_windows_beside_it() {
    use crate::native::geometry::{share, NativeSurface};
    for buffers in [2_u64, 3] {
        let mut m = focused_windowed_tree();
        let width = (79 - 24 - buffers) / buffers;
        let mut placed = vec![UiEvent::WinPos {
            grid: TREE_GRID,
            win: TREE_WIN,
            startrow: 0,
            startcol: 0,
            width: 24,
            height: 24,
        }];
        for n in 0..buffers {
            placed.push(UiEvent::GridResize {
                grid: 2 + n,
                width,
                height: 24,
            });
            placed.push(UiEvent::WinPos {
                grid: 2 + n,
                win: crate::events::WinHandle(1000 + n),
                startrow: 0,
                startcol: 25 + n * (width + 1),
                width,
                height: 24,
            });
        }
        placed.push(UiEvent::Flush);
        let _ = update(&mut m, Msg::Redraw(placed));
        let taken = update(&mut m, grid_resized(120, 24));
        let cells = share(120, m.surfaces.layout(NativeSurface::Tree).size);
        assert!(
            matches!(
                taken.as_slice(),
                [Effect::Rpc(RpcCall::SpreadWindowSize { win, width: Some(w), height: None, .. })]
                    if *win == TREE_WIN.0 && *w == cells
            ),
            "{buffers} buffers: the tree's share was not spread over them: {taken:?}"
        );
        let stepped = update(&mut m, key("<S-Right>"));
        assert!(
            matches!(
                stepped.as_slice(),
                [Effect::Rpc(RpcCall::SetWindowSize { win, .. })] if *win == TREE_WIN.0
            ),
            "{buffers} buffers: a resize key on the tree spread its edge: {stepped:?}"
        );
    }
}

/// The tree's window placed at `tree` columns and two buffer windows beside
/// it at `a` and `b`, behind one flush.
fn tree_and_two_buffers_placed(tree: u64, a: u64, b: u64) -> Msg {
    Msg::Redraw(vec![
        UiEvent::GridResize {
            grid: 3,
            width: b,
            height: 24,
        },
        UiEvent::WinPos {
            grid: TREE_GRID,
            win: TREE_WIN,
            startrow: 0,
            startcol: 0,
            width: tree,
            height: 24,
        },
        UiEvent::WinPos {
            grid: 2,
            win: crate::events::WinHandle(1000),
            startrow: 0,
            startcol: tree + 1,
            width: a,
            height: 24,
        },
        UiEvent::WinPos {
            grid: 3,
            win: crate::events::WinHandle(1001),
            startrow: 0,
            startcol: tree + a + 2,
            width: b,
            height: 24,
        },
        UiEvent::Flush,
    ])
}

/// A windowed tree at 24 columns beside two buffers, the first of them
/// zoomed by the verb and shown zoomed: the tree and the second buffer are
/// squeezed to one column.
fn verb_zoomed_beside_tree() -> Model {
    verb_zoomed_on(focused_windowed_tree())
}

/// [`verb_zoomed_beside_tree`] from `m`.
fn verb_zoomed_on(mut m: Model) -> Model {
    let _ = update(&mut m, tree_and_two_buffers_placed(24, 27, 27));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let generation = m.surfaces.layout_generation();
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, sizes, .. })]
                if sizes.as_slice() == [(TREE_WIN.0, Some(24), None)]
        ),
        "the buffer zooms, carrying the tree's share: {effects:?}"
    );
    assert_eq!(
        m.surfaces.layout_generation(),
        generation + 1,
        "the press spent a generation on a size it only read"
    );
    assert!(
        !m.surfaces
            .awaits_size(crate::native::geometry::NativeSurface::Tree),
        "the press awaits a size no call of its own asked for"
    );
    let effects = reported(&mut m, tree_and_two_buffers_placed(1, 76, 1), 1000, None);
    assert!(
        !resizes(&effects),
        "the zoom itself sent a size: {effects:?}"
    );
    assert_eq!(
        m.surfaces
            .layout(crate::native::geometry::NativeSurface::Tree)
            .size,
        30,
        "the zoom set the share"
    );
    m
}

/// Whether `effects` end the zoom nvim keeps around the first buffer
/// window: drop the layout nvim saved for it, or even the windows out.
fn forgets_the_zoom(effects: &[Effect]) -> bool {
    effects.iter().any(|e| {
        matches!(
            e,
            Effect::Rpc(RpcCall::ForgetZoom { win: 1000 } | RpcCall::EvenOutZoom { .. })
        )
    })
}

/// A zoom the verb made and the person ended with their own `<C-w>=` sets
/// the pinned sidebar the zoom squeezed back to its share, and the squeezed
/// width is never kept as one.
#[test]
fn a_zoom_ended_by_the_persons_own_equalize_puts_the_sidebar_back() {
    let tree = crate::native::geometry::NativeSurface::Tree;
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(&mut m, tree_and_two_buffers_placed(1, 38, 39), 1000, None);
    assert!(
        resets_the_tree(&effects),
        "the sidebar the zoom squeezed is not set back to its share: {effects:?}"
    );
    assert!(
        forgets_the_zoom(&effects),
        "nvim kept the layout of a zoom that ended: {effects:?}"
    );
    assert_eq!(
        m.surfaces.layout(tree).size,
        30,
        "the squeezed width was kept as the share"
    );
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// A zoom the verb made, then the person's own zoom of another window: the
/// zoom the verb made is over, and the person's own is left standing, with
/// the sidebar it squeezes neither resized nor taken as a share.
#[test]
fn a_zoom_the_person_makes_of_another_window_is_left_alone() {
    let tree = crate::native::geometry::NativeSurface::Tree;
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(&mut m, tree_and_two_buffers_placed(1, 1, 76), 1000, None);
    assert!(
        !resizes(&effects),
        "the person's own zoom was fought: {effects:?}"
    );
    assert!(
        forgets_the_zoom(&effects),
        "nvim kept the layout of a zoom that ended: {effects:?}"
    );
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
    assert_eq!(
        m.surfaces.layout(tree).size,
        30,
        "the squeezed width was kept as the share"
    );
}

/// A zoom the verb made, ended by the person widening the sidebar past its
/// share: only a surface the zoom left at its minimum is set back, so the
/// sidebar keeps the width the person gave it.
#[test]
fn an_ended_zoom_leaves_a_sidebar_the_person_widened_alone() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(&mut m, tree_and_two_buffers_placed(40, 37, 1), 1000, None);
    assert!(
        !resizes(&effects),
        "the widened sidebar was set back: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// A zoom the verb made whose window closes on a tabpage not shown ends
/// without a size: the sidebar on the tabpage shown was never squeezed by
/// it.
#[test]
fn a_zoom_closed_on_another_tabpage_resizes_nothing_here() {
    let mut m = verb_zoomed_beside_tree();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinHide { grid: 2 },
            UiEvent::WinHide { grid: 3 },
            UiEvent::Flush,
        ]),
    );
    assert_eq!(m.surfaces.zooms.len(), 1, "the hidden zoom was dropped");
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: 2 },
            UiEvent::GridDestroy { grid: 2 },
            UiEvent::Flush,
        ]),
    );
    assert!(
        !resizes(&effects),
        "a zoom on another tabpage resized the sidebar here: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
    assert!(m.surfaces.zooms.is_empty(), "the closed zoom is still held");
}

/// A replacement engine numbers its windows and grids from the start
/// again, so a zoom recorded against the engine it replaces is dropped
/// with that engine's windows.
#[test]
fn a_replaced_engine_takes_its_zooms_with_it() {
    let mut m = verb_zoomed_beside_tree();
    assert_eq!(m.surfaces.zooms.len(), 1);
    m.forget_engine_windows();
    assert!(
        m.surfaces.zooms.is_empty(),
        "a zoom of the dead engine is still held"
    );
}

/// `placed` with the cursor moved into `grid` in the same flush.
fn with_cursor_in(placed: Msg, grid: u64) -> Msg {
    let Msg::Redraw(mut events) = placed else {
        panic!("a placement is a redraw");
    };
    events.insert(
        events.len() - 1,
        UiEvent::GridCursorGoto {
            grid,
            row: 0,
            col: 0,
        },
    );
    Msg::Redraw(events)
}

/// The cursor moved into the buffer the zoom squeezed, which nvim widens
/// to `winwidth`: the zoom stands, nothing is resized and nothing is
/// forgotten. Moving back leaves it standing, the second press from the
/// zoomed window puts the layout back, and the person's own `<C-w>|` from
/// the squeezed buffer leaves the tree squeezed.
#[test]
fn entering_the_window_a_zoom_squeezed_keeps_the_zoom() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(
        &mut m,
        with_cursor_in(tree_and_two_buffers_placed(1, 57, 20), 3),
        1000,
        None,
    );
    assert!(
        effects.iter().all(|e| !matches!(
            e,
            Effect::Rpc(
                RpcCall::SetWindowSize { .. }
                    | RpcCall::SpreadWindowSize { .. }
                    | RpcCall::ZoomWindow { .. }
                    | RpcCall::EvenOutZoom { .. }
                    | RpcCall::ForgetZoom { .. }
            )
        )),
        "entering the squeezed window ended the zoom: {effects:?}"
    );
    assert!(
        matches!(m.surfaces.zooms.as_slice(), [record] if record.stage == crate::native::placement::Zoom::Shown),
        "the zoom no longer stands: {:?}",
        m.surfaces.zooms
    );
    let _ = update(
        &mut m,
        with_cursor_in(tree_and_two_buffers_placed(1, 57, 20), 2),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, .. })]
        ),
        "the second press from the zoomed window zoomed again: {effects:?}"
    );

    let mut own = verb_zoomed_beside_tree();
    let _ = reported(
        &mut own,
        with_cursor_in(tree_and_two_buffers_placed(1, 57, 20), 3),
        1000,
        None,
    );
    let effects = reported(&mut own, tree_and_two_buffers_placed(1, 1, 76), 1000, None);
    assert!(
        !resizes(&effects),
        "the person's own zoom from the squeezed window was fought: {effects:?}"
    );
}

/// `tree | a | ((b | d) over c)`, each placed at the given columns behind
/// one flush, with `b` and `d` 12 rows above `c`.
fn column_over_pair_placed(tree: u64, a: u64, b: u64, d: u64, c: u64) -> Msg {
    let mut events = vec![UiEvent::WinPos {
        grid: TREE_GRID,
        win: TREE_WIN,
        startrow: 0,
        startcol: 0,
        width: tree,
        height: 24,
    }];
    let right = tree + a + 2;
    for (grid, win, startrow, startcol, width, height) in [
        (2, 1000, 0, tree + 1, a, 24),
        (3, 1001, 0, right, b, 12),
        (4, 1002, 0, right + b + 1, d, 12),
        (5, 1003, 13, right, c, 11),
    ] {
        events.push(UiEvent::GridResize {
            grid,
            width,
            height,
        });
        events.push(UiEvent::WinPos {
            grid,
            win: crate::events::WinHandle(win),
            startrow,
            startcol,
            width,
            height,
        });
    }
    events.push(UiEvent::Flush);
    Msg::Redraw(events)
}

/// The verb's zoom of `a` in `tree | a | ((b | d) over c)` stands while the
/// cursor visits `b` or `d`: nvim widens the entered window to `winwidth`,
/// and `c` below the pair widens with it by the same columns, past
/// `winwidth` itself. The second press from `a` puts the layout back.
#[test]
fn entering_a_squeezed_window_beside_another_over_a_third_keeps_the_zoom() {
    for (grid, entered) in [
        (3, column_over_pair_placed(1, 55, 20, 1, 22)),
        (4, column_over_pair_placed(1, 55, 1, 20, 22)),
    ] {
        let mut m = focused_windowed_tree();
        let _ = update(
            &mut m,
            with_cursor_in(column_over_pair_placed(24, 27, 13, 13, 27), 2),
        );
        let effects = update(&mut m, window_invoke("zoom"));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
            ),
            "{effects:?}"
        );
        let _ = reported(&mut m, column_over_pair_placed(1, 74, 1, 1, 3), 1000, None);
        let effects = reported(&mut m, with_cursor_in(entered, grid), 1000, None);
        assert!(
            !resizes(&effects) && !forgets_the_zoom(&effects),
            "entering grid {grid} ended the zoom: {effects:?}"
        );
        assert!(
            matches!(m.surfaces.zooms.as_slice(), [record] if record.stage == crate::native::placement::Zoom::Shown),
            "entering grid {grid}: the zoom no longer stands: {:?}",
            m.surfaces.zooms
        );
    }
}

/// A `<C-w>=` nvim reads while the verb's zoom stands ends it, though no
/// window moves: nvim reports the zoom gone, and the tree goes back to its
/// share with the windows around it evened out.
#[test]
fn an_equalize_that_moves_nothing_ends_the_zoom_and_puts_the_tree_back() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(&mut m, tree_and_two_buffers_placed(1, 76, 1), 0, None);
    assert!(
        resets_the_tree(&effects),
        "the tree stayed squeezed: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// `placed` with every window and grid `rows` tall.
fn rows_tall(placed: Msg, rows: u64) -> Msg {
    let Msg::Redraw(mut events) = placed else {
        panic!("a placement is a redraw");
    };
    for event in &mut events {
        if let UiEvent::WinPos { height, .. } | UiEvent::GridResize { height, .. } = event {
            *height = rows;
        }
    }
    Msg::Redraw(events)
}

/// A terminal resize while the verb's zoom stands sends no size for the
/// tree it squeezed, the zoom stands through nvim's answer at the new
/// size, every window there taller than the zoom left it, and the second
/// press puts the layout back.
#[test]
fn a_terminal_resize_keeps_the_zoom() {
    let mut m = verb_zoomed_beside_tree();
    let effects = update(&mut m, grid_resized(100, 30));
    assert!(
        !resizes(&effects),
        "the resize set the squeezed tree back: {effects:?}"
    );
    let effects = reported(
        &mut m,
        rows_tall(tree_and_two_buffers_placed(1, 96, 1), 30),
        1000,
        None,
    );
    assert!(
        !resizes(&effects) && !forgets_the_zoom(&effects),
        "nvim's answer at the new size ended the zoom: {effects:?}"
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, .. })]
        ),
        "the second press after the resize zoomed again: {effects:?}"
    );
}

/// A row the command line takes for a moment and gives back, as nvim lays
/// a tabpage out under `cmdheight=0` while a command runs, leaves the
/// verb's zoom standing: every window is one row shorter in one report and
/// back in the next, and the second press puts the layout back.
#[test]
fn a_row_the_command_line_takes_and_gives_back_keeps_the_zoom() {
    let mut m = verb_zoomed_beside_tree();
    for rows in [23, 24] {
        let effects = reported(
            &mut m,
            rows_tall(tree_and_two_buffers_placed(1, 76, 1), rows),
            1000,
            None,
        );
        assert!(
            !resizes(&effects) && !forgets_the_zoom(&effects),
            "the zoom ended at {rows} rows: {effects:?}"
        );
    }
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, .. })]
        ),
        "the second press zoomed again: {effects:?}"
    );
}

/// A minimum nvim raises under the verb's zoom on a screen of the same
/// size, as a winbar or a global status line does to a window squeezed on
/// its rows, leaves the zoom standing while the window is still at its
/// minimum. A move that lifts it off its minimum still ends the zoom.
#[test]
fn a_minimum_raised_under_the_zoom_keeps_it() {
    let mut m = verb_zoomed_beside_tree();
    let raised = reported(
        &mut m,
        tree_and_two_buffers_placed(2, 74, 2),
        1000,
        Some(&[TREE_WIN.0, 1001]),
    );
    assert!(
        !resizes(&raised) && !forgets_the_zoom(&raised),
        "the zoom ended at a raised minimum: {raised:?}"
    );
    assert_eq!(m.surfaces.zoomed_windows(), [1000]);
    let _ = reported(
        &mut m,
        tree_and_two_buffers_placed(2, 70, 6),
        1000,
        Some(&[TREE_WIN.0]),
    );
    assert!(
        m.surfaces.zooms.is_empty(),
        "a window moved off its minimum left the zoom standing"
    );
}

/// The share stays where it was through the widths the verb's zoom leaves
/// the tree at: a hand zoom of another window and nvim placing the tree
/// again, the cursor visiting the tree while the zoom stands, and a drag of
/// the tree's edge that ends the zoom.
#[test]
fn a_width_a_zoom_leaves_the_tree_at_is_never_its_share() {
    let tree = crate::native::geometry::NativeSurface::Tree;
    let mut hand = verb_zoomed_beside_tree();
    let _ = reported(&mut hand, tree_and_two_buffers_placed(1, 1, 76), 1000, None);
    let _ = reported(&mut hand, tree_and_two_buffers_placed(1, 1, 76), 1000, None);
    let _ = update(&mut hand, tree_and_two_buffers_placed(1, 1, 76));
    assert_eq!(hand.surfaces.layout(tree).size, 30, "after a hand zoom");

    let mut visited = verb_zoomed_beside_tree();
    let _ = reported(
        &mut visited,
        with_cursor_in(tree_and_two_buffers_placed(20, 57, 1), TREE_GRID),
        1000,
        None,
    );
    assert!(
        matches!(visited.surfaces.zooms.as_slice(), [record] if record.stage == crate::native::placement::Zoom::Shown),
        "visiting the tree ended the zoom: {:?}",
        visited.surfaces.zooms
    );
    assert_eq!(visited.surfaces.layout(tree).size, 30, "visiting the tree");

    let mut dragged = verb_zoomed_beside_tree();
    let _ = reported(
        &mut dragged,
        tree_and_two_buffers_placed(10, 67, 1),
        1000,
        None,
    );
    assert!(dragged.surfaces.zooms.is_empty(), "the drag left the zoom");
    assert_eq!(
        dragged.surfaces.layout(tree).size,
        30,
        "a drag that ended the zoom"
    );
}

/// A window that grew in width over the verb's zoom fills the screen only
/// where each window beside it is at its minimum width: one beside it at
/// its minimum height alone leaves the person's resize an ordinary one, and
/// the tree the zoom squeezed goes back to its share.
#[test]
fn a_window_beside_at_its_minimum_height_alone_is_no_hand_zoom() {
    let mut m = verb_zoomed_beside_tree();
    let mut report = layout_report(&m, &tree_and_two_buffers_placed(1, 40, 37), 1000, None);
    for window in &mut report.windows {
        if window.win == 1000 {
            window.shortest = true;
        }
    }
    let mut effects = update(&mut m, Msg::LayoutReported(report));
    effects.extend(update(&mut m, tree_and_two_buffers_placed(1, 40, 37)));
    assert!(
        resets_the_tree(&effects),
        "a window at its minimum height read as squeezed on width: {effects:?}"
    );
}

/// A handler in the person's config that evens the windows out on a
/// terminal resize leaves the window the zoom squeezed wider than its
/// minimum in nvim's answer at the new size, which still names the zoom:
/// the zoom has ended, and the tree goes back to its share of the grid
/// view asked nvim for, which nvim answers ahead of drawing it.
#[test]
fn a_resize_the_config_evens_out_ends_the_zoom() {
    let mut m = verb_zoomed_beside_tree();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 100,
            height: 30,
        },
    );
    let effects = reported(
        &mut m,
        rows_tall(tree_and_two_buffers_placed(1, 48, 47), 30),
        1000,
        None,
    );
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::EvenOutZoom { sizes, .. })
                if sizes.as_slice() == [(TREE_WIN.0, Some(30), None)]
        )),
        "the evened layout was taken as the zoom: {effects:?}"
    );
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// The zoomed window closed, its columns going to the tree beside it, so
/// no surface is squeezed any more: the layout is put back all the same,
/// since a window that keeps its own height or width stays where the zoom
/// squeezed it otherwise.
#[test]
fn closing_the_zoomed_window_puts_the_layout_back_with_no_surface_squeezed() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: 2 },
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: TREE_WIN,
                startrow: 0,
                startcol: 0,
                width: 40,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 3,
                win: crate::events::WinHandle(1001),
                startrow: 0,
                startcol: 41,
                width: 39,
                height: 24,
            },
            UiEvent::Flush,
        ]),
        0,
        None,
    );
    assert!(
        resets_the_tree(&effects),
        "the close left the layout as nvim's close made it: {effects:?}"
    );
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// `left | (top over (a | b))`, each placed at the given columns and rows
/// behind one flush, with `top` 10 rows above `a` and `b`.
fn nested_placed(left: u64, top: u64, a: u64, b: u64, rows: (u64, u64)) -> Msg {
    let mut events = Vec::new();
    for (grid, win, startrow, startcol, width, height) in [
        (2, 1000, 0, 0, left, 24),
        (3, 1001, 0, left + 1, top, rows.0),
        (4, 1002, rows.0 + 1, left + 1, a, rows.1),
        (5, 1003, rows.0 + 1, left + a + 2, b, rows.1),
    ] {
        events.push(UiEvent::GridResize {
            grid,
            width,
            height,
        });
        events.push(UiEvent::WinPos {
            grid,
            win: crate::events::WinHandle(win),
            startrow,
            startcol,
            width,
            height,
        });
    }
    events.push(UiEvent::Flush);
    Msg::Redraw(events)
}

/// A zoom of the left window beside a split holding a side-by-side pair
/// leaves the window above that pair wider and taller than `winminwidth`
/// and `winminheight`, the shape a real nvim gives it. The zoom shows once
/// nvim answers with it, a press while it is on its way sends nothing, the
/// second press puts the layout back, and nvim's answer to that ends the
/// zoom.
#[test]
fn a_zoom_over_nested_splits_shows_and_the_second_press_restores_it() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(&mut m, nested_placed(30, 49, 24, 24, (10, 13)));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the left window zooms: {effects:?}"
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        effects.is_empty(),
        "a press while the zoom is on its way sent something: {effects:?}"
    );
    let _ = reported(
        &mut m,
        nested_placed(76, 3, 1, 1, (10, 13)),
        1000,
        Some(&[1001, 1002, 1003]),
    );
    assert!(
        matches!(m.surfaces.zooms.as_slice(), [record] if record.stage == crate::native::placement::Zoom::Shown),
        "the nested zoom never showed: {:?}",
        m.surfaces.zooms
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, .. })]
        ),
        "the second press zoomed again: {effects:?}"
    );
    let _ = reported(&mut m, nested_placed(30, 49, 24, 24, (10, 13)), 0, None);
    assert!(
        m.surfaces.zooms.is_empty(),
        "the restored layout still holds the zoom: {:?}",
        m.surfaces.zooms
    );
}

/// `:tabclose` of the tabpage a zoom the verb made stands on, with no tab
/// line of view's to say which tabpage is shown: the tabpage nvim shows
/// next keeps the tree the person's own zoom squeezed there, since none of
/// the zoom's windows is laid out any more.
#[test]
fn closing_the_zoomed_tabpage_resizes_nothing_on_the_next() {
    let place = |grid: u64, win: u64, startcol: u64, width: u64| UiEvent::WinPos {
        grid,
        win: crate::events::WinHandle(win),
        startrow: 0,
        startcol,
        width,
        height: 24,
    };
    let mut m = focused_windowed_tree();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinHide { grid: TREE_GRID },
            UiEvent::GridResize {
                grid: 3,
                width: 40,
                height: 24,
            },
            place(2, 1000, 0, 39),
            place(3, 1001, 40, 40),
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the buffer zooms: {effects:?}"
    );
    let _ = reported(
        &mut m,
        Msg::Redraw(vec![
            place(2, 1000, 0, 78),
            place(3, 1001, 79, 1),
            UiEvent::Flush,
        ]),
        1000,
        None,
    );
    let closed = Msg::Redraw(vec![
        UiEvent::WinClose { grid: 2 },
        UiEvent::GridDestroy { grid: 2 },
        UiEvent::WinClose { grid: 3 },
        UiEvent::GridDestroy { grid: 3 },
        UiEvent::GridResize {
            grid: 8,
            width: 78,
            height: 24,
        },
        place(TREE_GRID, TREE_WIN.0, 0, 1),
        place(8, 1008, 2, 78),
        UiEvent::Flush,
    ]);
    let mut next = layout_report(&m, &closed, 0, None);
    next.tab = 2;
    let mut effects = update(&mut m, Msg::LayoutReported(next));
    effects.extend(update(&mut m, closed));
    assert!(
        !resizes(&effects),
        "the tabpage shown next had its tree resized: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
    assert!(m.surfaces.zooms.is_empty(), "the closed zoom is still held");
}

/// `left | (top over (a | b))` already zoomed by hand around `left`: the
/// press asks for a zoom, nvim finds nothing to move and evens the layout
/// out instead, its answer keeps no zoom, and the press after that zooms
/// again.
#[test]
fn the_verb_on_a_nested_layout_zoomed_by_hand_evens_it_out() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut m,
        with_cursor_in(nested_placed(76, 3, 1, 1, (10, 13)), 2),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the press on a layout zoomed by hand asked for no zoom: {effects:?}"
    );
    let effects = reported(&mut m, nested_placed(39, 40, 19, 20, (11, 12)), 0, None);
    assert!(
        !forgets_the_zoom(&effects),
        "the press nvim evened out read as a zoom ended outside the verb: {effects:?}"
    );
    assert!(
        m.surfaces.zooms.is_empty(),
        "the evened layout still holds a zoom: {:?}",
        m.surfaces.zooms
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the evened layout did not zoom: {effects:?}"
    );
}

/// A press whose answer moves no window: nvim keeps no zoom, so the press
/// after it asks for a zoom again and no press is left sending nothing.
#[test]
fn a_zoom_that_moves_nothing_never_holds_the_verb() {
    let mut m = vsplit_model();
    let flushed = |m: &mut Model| {
        let _ = reported(m, Msg::Redraw(vec![UiEvent::Flush]), 0, None);
    };
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 6,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    for restore in [false, false, false] {
        let effects = update(&mut m, window_invoke("zoom"));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Rpc(RpcCall::ZoomWindow { restore: sent, .. })] if *sent == restore
            ),
            "the press after an answer that moved nothing sent {effects:?}"
        );
        flushed(&mut m);
    }
}

/// `tree | x | (a over (b | c))` at `widths` behind one flush, with `a`
/// `rows.0` rows tall above `b` and `c` at `rows.1`.
fn tree_beside_nested_placed(widths: [u64; 5], rows: (u64, u64)) -> Msg {
    let [tree, x, a, b, c] = widths;
    let mut events = vec![UiEvent::WinPos {
        grid: TREE_GRID,
        win: TREE_WIN,
        startrow: 0,
        startcol: 0,
        width: tree,
        height: 24,
    }];
    for (grid, win, startrow, startcol, width, height) in [
        (2, 1000, 0, tree + 1, x, 24),
        (3, 1001, 0, tree + x + 2, a, rows.0),
        (4, 1002, rows.0 + 1, tree + x + 2, b, rows.1),
        (5, 1003, rows.0 + 1, tree + x + b + 3, c, rows.1),
    ] {
        events.push(UiEvent::GridResize {
            grid,
            width,
            height,
        });
        events.push(UiEvent::WinPos {
            grid,
            win: crate::events::WinHandle(win),
            startrow,
            startcol,
            width,
            height,
        });
    }
    events.push(UiEvent::Flush);
    Msg::Redraw(events)
}

/// The verb zooms the window above a side-by-side pair, and the person
/// then zooms the window beside it by hand: nvim reads the window above
/// the pair as narrow as the pair allows, so the person's zoom is left
/// standing with the tree squeezed under it.
#[test]
fn a_zoom_the_person_makes_of_another_window_in_a_nested_layout_is_left_alone() {
    let mut m = focused_windowed_tree();
    let _ = update(
        &mut m,
        with_cursor_in(tree_beside_nested_placed([24, 26, 28, 13, 14], (10, 13)), 3),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the window above the pair zooms: {effects:?}"
    );
    let _ = reported(
        &mut m,
        tree_beside_nested_placed([1, 1, 76, 38, 37], (22, 1)),
        1001,
        None,
    );
    assert!(
        matches!(m.surfaces.zooms.as_slice(), [record] if record.stage == crate::native::placement::Zoom::Shown),
        "the zoom never showed: {:?}",
        m.surfaces.zooms
    );
    let effects = reported(
        &mut m,
        tree_beside_nested_placed([1, 74, 3, 1, 1], (22, 1)),
        1001,
        Some(&[TREE_WIN.0, 1001, 1002, 1003]),
    );
    assert!(
        !resizes(&effects),
        "the person's own nested zoom was fought: {effects:?}"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::ForgetZoom { win: 1001 }))),
        "nvim kept the layout of a zoom that ended: {effects:?}"
    );
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// The verb zooms a buffer, the cursor moves into the buffer it squeezed,
/// and the press comes from there: the zoom is put back, and the tree
/// keeps the share it had before the zoom.
#[test]
fn the_press_from_the_window_the_cursor_moved_into_puts_the_zoom_back() {
    let tree = crate::native::geometry::NativeSurface::Tree;
    let mut m = verb_zoomed_beside_tree();
    let _ = reported(
        &mut m,
        with_cursor_in(tree_and_two_buffers_placed(1, 57, 20), 3),
        1000,
        None,
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, .. })]
        ),
        "the press from the entered window zoomed over the zoom: {effects:?}"
    );
    let effects = reported(&mut m, tree_and_two_buffers_placed(24, 27, 27), 0, None);
    assert!(
        !forgets_the_zoom(&effects),
        "the restored zoom read as ended outside the verb: {effects:?}"
    );
    assert!(
        m.surfaces.zooms.is_empty(),
        "the restored layout still holds the zoom: {:?}",
        m.surfaces.zooms
    );
    assert_eq!(m.surfaces.layout(tree).size, 30, "the tree's share moved");
}

/// The cursor moved through the buffer the zoom squeezed, and then a
/// `<C-w>=` on a narrow terminal leaves the tree no wider than
/// `'winwidth'`: the tree was never entered, so the zoom reads as ended.
#[test]
fn an_equalize_on_a_narrow_terminal_ends_a_zoom_the_cursor_moved_through() {
    let mut m = verb_zoomed_beside_tree();
    let _ = reported(
        &mut m,
        with_cursor_in(tree_and_two_buffers_placed(1, 57, 20), 3),
        1000,
        None,
    );
    let effects = reported(
        &mut m,
        with_cursor_in(tree_and_two_buffers_placed(20, 38, 20), 3),
        1000,
        None,
    );
    assert!(
        forgets_the_zoom(&effects),
        "the equalize did not end the zoom: {effects:?}"
    );
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// Each window placed at its rect (grid, window, row, column, columns,
/// rows), with the cursor in `cursor`, behind one flush.
fn rects_placed(rects: &[(u64, u64, u64, u64, u64, u64)], cursor: u64) -> Msg {
    let mut events = Vec::new();
    for &(grid, win, startrow, startcol, width, height) in rects {
        events.push(UiEvent::GridResize {
            grid,
            width,
            height,
        });
        events.push(UiEvent::WinPos {
            grid,
            win: crate::events::WinHandle(win),
            startrow,
            startcol,
            width,
            height,
        });
    }
    events.push(UiEvent::GridCursorGoto {
        grid: cursor,
        row: 0,
        col: 0,
    });
    events.push(UiEvent::Flush);
    Msg::Redraw(events)
}

/// The press on a layout the person zoomed by hand, read off two layouts
/// view's own rects cannot tell from an unzoomed one: nvim 0.12's answer to
/// `wincmd |` on the left window of
/// `Q | (P over ((d|e) over f | a over (b|c)))` at 120x40, and its answer
/// to `wincmd _` on the top window of `A over B` under `winbar=%f`, where
/// B keeps its winbar row above `winminheight`. The press asks nvim for a
/// zoom, nvim finds the layout already zoomed and evens it out, and its
/// answer keeps no zoom and forgets none.
#[test]
fn a_press_on_a_layout_zoomed_by_hand_is_evened_out_by_nvim() {
    let staggered = [
        (2, 1000, 0, 0, 112, 38),
        (3, 1001, 0, 113, 7, 12),
        (4, 1002, 13, 113, 1, 4),
        (5, 1003, 13, 115, 1, 4),
        (6, 1004, 18, 113, 3, 20),
        (7, 1005, 13, 117, 3, 14),
        (8, 1006, 28, 117, 1, 10),
        (9, 1007, 28, 119, 1, 10),
    ];
    let winbar = [(2, 1000, 0, 0, 80, 19), (3, 1001, 20, 0, 80, 2)];
    for (size, rects) in [((120, 40), &staggered[..]), ((80, 24), &winbar[..])] {
        let mut m = model();
        let _ = update(
            &mut m,
            Msg::Resized {
                width: size.0,
                height: size.1,
            },
        );
        let _ = update(&mut m, rects_placed(rects, 2));
        let effects = update(&mut m, window_invoke("zoom"));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
            ),
            "the press asked for no zoom: {effects:?}"
        );
        let evened: Vec<_> = rects
            .iter()
            .map(|&(grid, win, row, col, _, _)| (grid, win, row, col, 10, 10))
            .collect();
        let effects = reported(&mut m, rects_placed(&evened, 2), 0, Some(&[]));
        assert!(
            m.surfaces.zooms.is_empty() && !forgets_the_zoom(&effects),
            "nvim evened the layout out and view still holds a zoom: {effects:?} {:?}",
            m.surfaces.zooms
        );
        let effects = update(&mut m, window_invoke("zoom"));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
            ),
            "the evened layout did not zoom: {effects:?}"
        );
    }
}

/// The verb zooms a buffer beside the tree, then `:vsplit` from the zoomed
/// window halves it: a window opened since the zoom ends it, and the tree
/// the zoom squeezed goes back to its share.
#[test]
fn a_split_while_zoomed_ends_the_zoom() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 9,
                width: 37,
                height: 24,
            },
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: TREE_WIN,
                startrow: 0,
                startcol: 0,
                width: 1,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 9,
                win: crate::events::WinHandle(1009),
                startrow: 0,
                startcol: 2,
                width: 37,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 40,
                width: 38,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 3,
                win: crate::events::WinHandle(1001),
                startrow: 0,
                startcol: 79,
                width: 1,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: 9,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
        1000,
        None,
    );
    assert!(
        forgets_the_zoom(&effects),
        "a split while zoomed kept the zoom: {effects:?}"
    );
    assert!(
        resets_the_tree(&effects),
        "the tree the zoom squeezed was left squeezed: {effects:?}"
    );
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// `winbar=%f`, `tree | (A over B)`: the verb zooms A, then the person
/// zooms B by hand. A keeps its winbar row above `winminheight`, and nvim
/// reads it squeezed all the same, so the person's zoom is left standing.
#[test]
fn a_zoom_the_person_makes_of_another_window_under_a_winbar_is_left_alone() {
    let mut m = focused_windowed_tree();
    let lay = |tree: u64, a: (u64, u64, u64), b: (u64, u64, u64), cursor: u64| {
        let mut rects = vec![(TREE_GRID, TREE_WIN.0, 0, 0, tree, 22)];
        for (grid, win, (row, width, height)) in [(2, 1000, a), (3, 1001, b)] {
            rects.push((grid, win, row, tree + 1, width, height));
        }
        rects_placed(&rects, cursor)
    };
    let _ = update(&mut m, lay(24, (0, 55, 10), (11, 55, 11), 2));
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "A zooms: {effects:?}"
    );
    let _ = reported(
        &mut m,
        lay(1, (0, 78, 19), (20, 78, 2), 2),
        1000,
        Some(&[TREE_WIN.0, 1001]),
    );
    assert!(
        matches!(m.surfaces.zooms.as_slice(), [record] if record.stage == crate::native::placement::Zoom::Shown),
        "the zoom never showed: {:?}",
        m.surfaces.zooms
    );
    let effects = reported(
        &mut m,
        lay(1, (0, 78, 2), (3, 78, 19), 3),
        1000,
        Some(&[TREE_WIN.0, 1000]),
    );
    assert!(
        !resizes(&effects),
        "the person's own zoom was fought: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// A report nvim sent before it ran the press (a resize in flight, a
/// remote round trip) arrives first, and only then the zoom: the stale
/// report leaves the press waiting, and the person's own `<C-w>=` after
/// the zoom still sets the tree back to its share.
#[test]
fn a_report_from_before_the_press_leaves_the_zoom_waiting() {
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, tree_and_two_buffers_placed(24, 27, 27));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the buffer zooms: {effects:?}"
    );
    let in_flight = tree_and_two_buffers_placed(24, 27, 27);
    let mut stale = layout_report(&m, &in_flight, 0, None);
    stale.generation -= 1;
    let _ = update(&mut m, Msg::LayoutReported(stale));
    let _ = update(&mut m, in_flight);
    assert!(
        matches!(m.surfaces.zooms.as_slice(), [record] if record.stage == crate::native::placement::Zoom::Asked),
        "a report from before the press answered it: {:?}",
        m.surfaces.zooms
    );
    let _ = reported(&mut m, tree_and_two_buffers_placed(1, 76, 1), 1000, None);
    let effects = reported(&mut m, tree_and_two_buffers_placed(1, 38, 39), 1000, None);
    assert!(
        resets_the_tree(&effects),
        "the tree was left squeezed after the zoom ended: {effects:?}"
    );
}

/// A layout nvim reports from another tabpage leaves the zoom the verb made
/// standing, though none of the zoom's windows is in it, and the press
/// back on the zoom's own tabpage puts the layout back.
#[test]
fn a_report_from_another_tabpage_leaves_the_zoom_standing() {
    let mut m = verb_zoomed_beside_tree();
    let other = Msg::Redraw(vec![
        UiEvent::WinHide { grid: TREE_GRID },
        UiEvent::WinHide { grid: 2 },
        UiEvent::WinHide { grid: 3 },
        UiEvent::GridResize {
            grid: 8,
            width: 80,
            height: 24,
        },
        UiEvent::WinPos {
            grid: 8,
            win: crate::events::WinHandle(1008),
            startrow: 0,
            startcol: 0,
            width: 80,
            height: 24,
        },
        UiEvent::Flush,
    ]);
    let mut report = layout_report(&m, &other, 0, None);
    report.tab = 2;
    let mut effects = update(&mut m, Msg::LayoutReported(report));
    effects.extend(update(&mut m, other));
    assert!(
        !forgets_the_zoom(&effects),
        "a report from another tabpage ended the zoom: {effects:?}"
    );
    assert!(
        matches!(m.surfaces.zooms.as_slice(), [record] if record.stage == crate::native::placement::Zoom::Shown),
        "the zoom no longer stands: {:?}",
        m.surfaces.zooms
    );
}

/// Whether `effects` set the tree back to its 24-column share.
fn resets_the_tree(effects: &[Effect]) -> bool {
    effects.iter().any(|e| {
        matches!(
            e,
            Effect::Rpc(RpcCall::EvenOutZoom { sizes, .. })
                if sizes.as_slice() == [(TREE_WIN.0, Some(24), None)]
        )
    })
}

/// Whether `effects` resize any window: a size request, or a layout put
/// back or evened out.
fn resizes(effects: &[Effect]) -> bool {
    effects.iter().any(|e| {
        matches!(
            e,
            Effect::Rpc(
                RpcCall::SetWindowSize { .. }
                    | RpcCall::SpreadWindowSize { .. }
                    | RpcCall::ZoomWindow { .. }
                    | RpcCall::EvenOutZoom { .. }
            )
        )
    })
}

/// The tree beside two buffers with the cursor in the first, and the
/// press made there. nvim's answer zooms the second buffer: a `<C-w>l`
/// reached nvim ahead of the press, and view had not drawn it.
fn press_racing_a_window_switch() -> Model {
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, tree_and_two_buffers_placed(24, 27, 27));
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "the buffer zooms: {effects:?}"
    );
    let _ = reported(
        &mut m,
        with_cursor_in(tree_and_two_buffers_placed(1, 1, 76), 3),
        1001,
        None,
    );
    m
}

/// A press that reached nvim after a window switch view had not drawn
/// zooms the window nvim zoomed: the zoom shows around it, and the second
/// press puts the layout back.
#[test]
fn a_press_racing_a_window_switch_zooms_the_window_nvim_zoomed() {
    let mut m = press_racing_a_window_switch();
    assert!(
        matches!(
            m.surfaces.zooms.as_slice(),
            [record] if record.stage == crate::native::placement::Zoom::Shown
                && record.win.0 == 1001
        ),
        "the zoom nvim made is not held: {:?}",
        m.surfaces.zooms
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, .. })]
        ),
        "nvim holds a zoom around 1001, and the second press must restore it: {effects:?}"
    );
}

/// The same race, and then the person's own `<C-w>=`: the zoom nvim made
/// ends, and the tree goes back to its share with the layout the zoom
/// saved, which is kept for that call.
#[test]
fn an_equalize_after_a_press_racing_a_window_switch_puts_the_tree_back() {
    let mut m = press_racing_a_window_switch();
    let effects = reported(
        &mut m,
        with_cursor_in(tree_and_two_buffers_placed(1, 38, 39), 3),
        1001,
        None,
    );
    assert!(
        resets_the_tree(&effects),
        "the tree the zoom squeezed was left squeezed: {effects:?}"
    );
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::ForgetZoom { .. }))),
        "the layout the zoom saved was dropped before the tree went back: {effects:?}"
    );
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// `tree | a | (b over c)` at the given columns, `b` 11 rows above `c` at
/// 12, with the cursor in `cursor`.
fn tree_beside_a_column_placed(tree: u64, a: u64, column: u64, cursor: u64) -> Msg {
    rects_placed(
        &[
            (TREE_GRID, TREE_WIN.0, 0, 0, tree, 24),
            (2, 1000, 0, tree + 1, a, 24),
            (3, 1001, 0, tree + a + 2, column, 11),
            (4, 1002, 12, tree + a + 2, column, 12),
        ],
        cursor,
    )
}

/// nvim 0.12's answer to the verb's zoom of `a` in `tree | a | (b over c)`,
/// then to `<C-w>l` into `b`, which widens `b` and `c` to `winwidth`, and
/// then to `<C-w>|` there: the zoom stands through the visit, and the
/// person's zoom of `b`'s column, which leaves `c` its rows, is left
/// standing with the tree squeezed under it, as the same key is in a flat
/// layout.
#[test]
fn widening_a_split_in_a_nested_column_by_hand_is_left_alone() {
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, tree_beside_a_column_placed(24, 27, 26, 2));
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "a zooms: {effects:?}"
    );
    let _ = reported(&mut m, tree_beside_a_column_placed(1, 76, 1, 2), 1000, None);
    let effects = reported(
        &mut m,
        tree_beside_a_column_placed(1, 57, 20, 3),
        1000,
        None,
    );
    assert!(
        !forgets_the_zoom(&effects) && !resizes(&effects),
        "entering b, which widens c beside it, ended the zoom: {effects:?}"
    );
    assert_eq!(m.surfaces.zooms.len(), 1, "the zoom no longer stands");
    let effects = reported(&mut m, tree_beside_a_column_placed(1, 1, 76, 3), 1000, None);
    assert!(
        !resizes(&effects),
        "the person's own zoom of b's column was fought: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
    assert!(m.surfaces.zooms.is_empty(), "the ended zoom is still held");
}

/// `tree | (a over b)`: the verb zooms `a`, and the person's own `<C-w>=`
/// evens `a` and `b` out while the pinned tree keeps its one column. The
/// tree spans every row, so it takes no rows from anything, and the zoom
/// reads as ended: the tree goes back to its share.
#[test]
fn an_equalize_of_a_stacked_zoom_puts_the_tree_back() {
    let lay = |tree: u64, a: (u64, u64), b: (u64, u64)| {
        rects_placed(
            &[
                (TREE_GRID, TREE_WIN.0, 0, 0, tree, 22),
                (2, 1000, a.0, tree + 1, 79 - tree, a.1),
                (3, 1001, b.0, tree + 1, 79 - tree, b.1),
            ],
            2,
        )
    };
    let mut m = focused_windowed_tree();
    let _ = update(&mut m, lay(24, (0, 10), (11, 11)));
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "a zooms: {effects:?}"
    );
    let _ = reported(&mut m, lay(1, (0, 20), (21, 1)), 1000, None);
    let effects = reported(&mut m, lay(1, (0, 10), (11, 11)), 1000, None);
    assert!(
        resets_the_tree(&effects),
        "the tree the zoom squeezed was left squeezed: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
}

/// The redraw of the person's own `<C-w>=` arrives ahead of nvim's report
/// of it, which is the order while the command line is open: the flush
/// takes no size as the tree's share, and the report then sets the tree
/// back to it.
#[test]
fn an_equalize_drawn_before_its_report_puts_the_tree_back() {
    let tree = crate::native::geometry::NativeSurface::Tree;
    let mut m = verb_zoomed_beside_tree();
    let equalized = tree_and_two_buffers_placed(1, 38, 39);
    let report = layout_report(&m, &equalized, 1000, None);
    let mut effects = update(&mut m, equalized);
    assert_eq!(
        m.surfaces.layout(tree).size,
        30,
        "the squeezed width was kept as the share"
    );
    effects.extend(update(&mut m, Msg::LayoutReported(report)));
    assert!(
        resets_the_tree(&effects),
        "the tree the zoom squeezed was left squeezed: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
    assert_eq!(m.surfaces.layout(tree).size, 30, "the share moved");
}

/// The zoomed buffer closed, its neighbour taking the columns it gave up:
/// the zoom ends with its window gone, and the tree goes back to its
/// share.
#[test]
fn closing_the_zoomed_window_puts_the_tree_back() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: 2 },
            UiEvent::GridDestroy { grid: 2 },
            UiEvent::GridResize {
                grid: 3,
                width: 78,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 3,
                win: crate::events::WinHandle(1001),
                startrow: 0,
                startcol: 2,
                width: 78,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: 3,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
        1000,
        None,
    );
    assert!(
        resets_the_tree(&effects),
        "the tree the zoom squeezed was left squeezed: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
}

/// Closing the windows beside the zoomed one one at a time: the zoom
/// stands while the squeezed tree is still beside it, and ends with
/// nothing resized once the zoomed window is alone.
#[test]
fn closing_the_other_windows_one_at_a_time_ends_the_zoom_at_the_last() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: 3 },
            UiEvent::GridDestroy { grid: 3 },
            UiEvent::GridResize {
                grid: 2,
                width: 78,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 2,
                width: 78,
                height: 24,
            },
            UiEvent::Flush,
        ]),
        1000,
        None,
    );
    assert_eq!(
        m.surfaces.zoomed_windows(),
        vec![1000],
        "closing the other buffer ended the zoom: {effects:?}"
    );
    assert!(!resizes(&effects), "{effects:?}");
    let effects = reported(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: TREE_GRID },
            UiEvent::GridDestroy { grid: TREE_GRID },
            UiEvent::GridResize {
                grid: 2,
                width: 80,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 24,
            },
            UiEvent::Flush,
        ]),
        1000,
        None,
    );
    assert!(m.surfaces.zooms.is_empty(), "{:?}", m.surfaces.zooms);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::ForgetZoom { win: 1000 }))),
        "{effects:?}"
    );
    assert!(!resizes(&effects), "{effects:?}");
}

/// `:only` in the zoomed window closes the tree and the other buffer and
/// leaves that window alone at the whole screen, as nvim's `:only` does
/// with no zoom standing. Nothing is left beside it to put back, so the
/// zoom ends there: view's record goes, nvim drops the layout it saved,
/// and no window is resized.
#[test]
fn only_in_the_zoomed_window_ends_the_zoom_with_nothing_to_put_back() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: TREE_GRID },
            UiEvent::GridDestroy { grid: TREE_GRID },
            UiEvent::WinClose { grid: 3 },
            UiEvent::GridDestroy { grid: 3 },
            UiEvent::GridResize {
                grid: 2,
                width: 80,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
        1000,
        None,
    );
    assert!(
        m.surfaces.zooms.is_empty(),
        "the zoom stands over the lone window: {:?}",
        m.surfaces.zooms
    );
    assert!(
        m.surfaces.zoomed_windows().is_empty(),
        "view still reports the window zoomed"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::ForgetZoom { win: 1000 }))),
        "nvim keeps the layout the zoom saved: {effects:?}"
    );
    assert!(
        !resizes(&effects),
        "the lone window was resized: {effects:?}"
    );
}

/// The same report with the other buffer still beside the zoomed window,
/// squeezed where the zoom left it: the tree alone closed, so the zoom
/// stands.
#[test]
fn a_zoom_with_a_squeezed_window_still_beside_it_stands() {
    let mut m = verb_zoomed_beside_tree();
    let effects = reported(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinClose { grid: TREE_GRID },
            UiEvent::GridDestroy { grid: TREE_GRID },
            UiEvent::GridResize {
                grid: 2,
                width: 78,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 0,
                width: 78,
                height: 24,
            },
            UiEvent::WinPos {
                grid: 3,
                win: crate::events::WinHandle(1001),
                startrow: 0,
                startcol: 79,
                width: 1,
                height: 24,
            },
            UiEvent::Flush,
        ]),
        1000,
        None,
    );
    assert_eq!(
        m.surfaces.zoomed_windows(),
        vec![1000],
        "the zoom ended with a squeezed window beside it: {effects:?}"
    );
}

/// `tree | (a over b)`, `a` zoomed by the verb: `b` squeezed to one row
/// and the tree to one column.
fn verb_zoomed_over_a_stack() -> Model {
    let mut m = focused_windowed_tree();
    let _ = update(
        &mut m,
        rects_placed(
            &[
                (TREE_GRID, TREE_WIN.0, 0, 0, 24, 24),
                (2, 1000, 0, 25, 55, 12),
                (3, 1001, 13, 25, 55, 11),
            ],
            2,
        ),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "a zooms: {effects:?}"
    );
    let _ = reported(
        &mut m,
        rects_placed(
            &[
                (TREE_GRID, TREE_WIN.0, 0, 0, 1, 24),
                (2, 1000, 0, 2, 78, 22),
                (3, 1001, 23, 2, 78, 1),
            ],
            2,
        ),
        1000,
        None,
    );
    assert_eq!(m.surfaces.zoomed_windows(), vec![1000]);
    m
}

/// The tree closed while the zoom stands: its columns widen the stack the
/// zoomed window is in, and `b` is still at its one row. The zoom stands,
/// since nothing it squeezed came back.
#[test]
fn a_zoom_stands_through_the_tree_closing_beside_it() {
    let mut m = verb_zoomed_over_a_stack();
    let Msg::Redraw(mut closed) =
        rects_placed(&[(2, 1000, 0, 0, 80, 22), (3, 1001, 23, 0, 80, 1)], 2)
    else {
        panic!("a placement is a redraw");
    };
    closed.insert(0, UiEvent::GridDestroy { grid: TREE_GRID });
    closed.insert(0, UiEvent::WinClose { grid: TREE_GRID });
    let effects = reported(&mut m, Msg::Redraw(closed), 1000, None);
    assert_eq!(
        m.surfaces.zoomed_windows(),
        vec![1000],
        "the tree's columns ended the zoom: {effects:?}"
    );
    assert!(!forgets_the_zoom(&effects), "{effects:?}");
    assert!(!resizes(&effects), "{effects:?}");
}

/// The tree opened again while the zoom stands, in a window nvim reports
/// before view has placed it: the zoom ends as the second press ends it,
/// putting back the layout the zoom saved, and the new window is listed
/// at the tree's share so nvim reads it as the tree's window that went.
#[test]
fn the_tree_reopened_while_zoomed_puts_the_layout_back() {
    let mut m = verb_zoomed_over_a_stack();
    let Msg::Redraw(mut closed) =
        rects_placed(&[(2, 1000, 0, 0, 80, 22), (3, 1001, 23, 0, 80, 1)], 2)
    else {
        panic!("a placement is a redraw");
    };
    closed.insert(0, UiEvent::GridDestroy { grid: TREE_GRID });
    closed.insert(0, UiEvent::WinClose { grid: TREE_GRID });
    let _ = reported(&mut m, Msg::Redraw(closed), 1000, None);
    let tree = crate::native::geometry::NativeSurface::Tree;
    let _ = m.surfaces.next_generation(tree);
    let share = crate::native::geometry::share(80, m.surfaces.layout(tree).size);
    let effects = reported(
        &mut m,
        rects_placed(
            &[
                (8, 1005, 0, 0, 24, 24),
                (2, 1000, 0, 25, 55, 22),
                (3, 1001, 23, 25, 55, 1),
            ],
            8,
        ),
        1000,
        None,
    );
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::ZoomWindow { restore: true, sizes, .. })
                if sizes.as_slice() == [(1005, Some(share), None)]
        )),
        "the reopened tree did not put the layout back: {effects:?}"
    );
    assert!(!forgets_the_zoom(&effects), "{effects:?}");
    assert!(
        matches!(
            m.surfaces.zooms.as_slice(),
            [record] if record.stage == crate::native::placement::Zoom::Restoring
        ),
        "{:?}",
        m.surfaces.zooms
    );
}

/// `tree | a | b | agent`, `a` zoomed, both surfaces closed and opened
/// again, nvim reporting both new windows before view placed either: the
/// zoom stands through both closes, and the reopen puts the layout back
/// with both new windows listed.
#[test]
fn two_surfaces_opened_again_in_one_report_put_the_layout_back() {
    use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
    let mut m = focused_windowed_tree();
    m.ai_trusted = true;
    m.surfaces.set_layout(
        NativeSurface::Agent,
        SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 30),
    );
    let effects = update(&mut m, agent_toggle());
    let generation = opened_generation(&effects);
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: NativeSurface::Agent,
            win: AGENT_WIN,
        },
    );
    let _ = update(
        &mut m,
        rects_placed(
            &[
                (TREE_GRID, TREE_WIN.0, 0, 0, 24, 24),
                (2, 1000, 0, 25, 15, 24),
                (3, 1001, 0, 41, 14, 24),
                (AGENT_GRID, AGENT_WIN.0, 0, 56, 24, 24),
            ],
            2,
        ),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "a zooms: {effects:?}"
    );
    let _ = reported(
        &mut m,
        rects_placed(
            &[
                (TREE_GRID, TREE_WIN.0, 0, 0, 1, 24),
                (2, 1000, 0, 2, 74, 24),
                (3, 1001, 0, 77, 1, 24),
                (AGENT_GRID, AGENT_WIN.0, 0, 79, 1, 24),
            ],
            2,
        ),
        1000,
        None,
    );
    let Msg::Redraw(mut closed) =
        rects_placed(&[(2, 1000, 0, 0, 78, 24), (3, 1001, 0, 79, 1, 24)], 2)
    else {
        panic!("a placement is a redraw");
    };
    for grid in [TREE_GRID, AGENT_GRID] {
        closed.insert(0, UiEvent::GridDestroy { grid });
        closed.insert(0, UiEvent::WinClose { grid });
    }
    let effects = reported(&mut m, Msg::Redraw(closed), 1000, None);
    assert_eq!(m.surfaces.zoomed_windows(), vec![1000], "{effects:?}");
    assert!(!forgets_the_zoom(&effects), "{effects:?}");
    let _ = m.surfaces.next_generation(NativeSurface::Tree);
    let _ = m.surfaces.next_generation(NativeSurface::Agent);
    let effects = reported(
        &mut m,
        rects_placed(
            &[
                (9, 1005, 0, 0, 24, 24),
                (2, 1000, 0, 25, 28, 24),
                (3, 1001, 0, 54, 1, 24),
                (10, 1006, 0, 56, 24, 24),
            ],
            2,
        ),
        1000,
        None,
    );
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::ZoomWindow { restore: true, sizes, .. })
                if sizes.as_slice() == [(1005, None, None), (1006, None, None)]
        )),
        "the reopened surfaces did not put the layout back: {effects:?}"
    );
    assert!(!forgets_the_zoom(&effects), "{effects:?}");
}

/// `tree | a | b`, the tree closed with no zoom standing, then opened again
/// with the press in the same burst: nvim zooms the tree's new window
/// before view places it. The zoom waits for that placement and is shown
/// around it, so the second press puts the layout back.
#[test]
fn a_zoom_around_a_surface_window_not_yet_placed_is_shown_once_it_is() {
    let mut m = focused_windowed_tree();
    let _ = update(
        &mut m,
        rects_placed(
            &[
                (TREE_GRID, TREE_WIN.0, 0, 0, 24, 24),
                (2, 1000, 0, 25, 27, 24),
                (3, 1001, 0, 53, 27, 24),
            ],
            2,
        ),
    );
    let Msg::Redraw(mut closed) =
        rects_placed(&[(2, 1000, 0, 0, 40, 24), (3, 1001, 0, 41, 39, 24)], 2)
    else {
        panic!("a placement is a redraw");
    };
    closed.insert(0, UiEvent::GridDestroy { grid: TREE_GRID });
    closed.insert(0, UiEvent::WinClose { grid: TREE_GRID });
    let _ = reported(&mut m, Msg::Redraw(closed), 0, None);
    let _ = m
        .surfaces
        .next_generation(crate::native::geometry::NativeSurface::Tree);
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "a zooms: {effects:?}"
    );
    let zoomed = rects_placed(
        &[
            (9, 1005, 0, 0, 76, 24),
            (2, 1000, 0, 77, 1, 24),
            (3, 1001, 0, 79, 1, 24),
        ],
        9,
    );
    let report = layout_report(&m, &zoomed, 1005, None);
    let effects = update(&mut m, Msg::LayoutReported(report));
    assert!(!forgets_the_zoom(&effects), "{effects:?}");
    assert_eq!(m.surfaces.zooms.len(), 1, "the zoom was dropped");
    let effects = update(&mut m, zoomed);
    assert!(!forgets_the_zoom(&effects), "{effects:?}");
    assert_eq!(m.surfaces.zoomed_windows(), vec![1005]);
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: true, .. })]
        ),
        "the second press did not put the layout back: {effects:?}"
    );
}

/// `tree | a | b`, `a` zoomed and `b` squeezed to a column: closing the
/// tree hands `b` one of its two columns, as nvim's close does under
/// `equalalways`. The zoom stands, since `b` grew by no more than the
/// tree's column and its separator. A `b` grown past that ends it.
#[test]
fn a_zoom_stands_through_the_cells_a_closed_tree_hands_a_squeezed_window() {
    for (b, stands) in [(2, true), (5, false)] {
        let mut m = focused_windowed_tree();
        let _ = update(
            &mut m,
            rects_placed(
                &[
                    (TREE_GRID, TREE_WIN.0, 0, 0, 24, 24),
                    (2, 1000, 0, 25, 27, 24),
                    (3, 1001, 0, 53, 27, 24),
                ],
                2,
            ),
        );
        let _ = update(&mut m, window_invoke("zoom"));
        let _ = reported(
            &mut m,
            rects_placed(
                &[
                    (TREE_GRID, TREE_WIN.0, 0, 0, 1, 24),
                    (2, 1000, 0, 2, 76, 24),
                    (3, 1001, 0, 79, 1, 24),
                ],
                2,
            ),
            1000,
            None,
        );
        assert_eq!(m.surfaces.zoomed_windows(), vec![1000]);
        let a = 79 - b;
        let Msg::Redraw(mut closed) =
            rects_placed(&[(2, 1000, 0, 0, a, 24), (3, 1001, 0, a + 1, b, 24)], 2)
        else {
            panic!("a placement is a redraw");
        };
        closed.insert(0, UiEvent::GridDestroy { grid: TREE_GRID });
        closed.insert(0, UiEvent::WinClose { grid: TREE_GRID });
        let effects = reported(&mut m, Msg::Redraw(closed), 1000, Some(&[]));
        assert_eq!(
            m.surfaces.zoomed_windows() == vec![1000],
            stands,
            "b at {b}: {effects:?}"
        );
    }
}

/// `tree | (a over b)`, `a` zoomed and `b` squeezed to a row. The tree
/// closes and in the same report `b` takes nine more rows, as a config's
/// `WinClosed` handler running `wincmd =` gives them. A tree standing in a
/// row hands its columns and no rows, so the zoom ends, as the same rows
/// end it with no close.
#[test]
fn a_zoom_ends_on_rows_a_tree_closed_in_a_row_never_hands() {
    for close in [false, true] {
        let mut m = focused_windowed_tree();
        let _ = update(
            &mut m,
            rects_placed(
                &[
                    (TREE_GRID, TREE_WIN.0, 0, 0, 24, 24),
                    (2, 1000, 0, 25, 55, 12),
                    (3, 1001, 13, 25, 55, 11),
                ],
                2,
            ),
        );
        let _ = update(&mut m, window_invoke("zoom"));
        let _ = reported(
            &mut m,
            rects_placed(
                &[
                    (TREE_GRID, TREE_WIN.0, 0, 0, 1, 24),
                    (2, 1000, 0, 2, 78, 22),
                    (3, 1001, 23, 2, 78, 1),
                ],
                2,
            ),
            1000,
            None,
        );
        assert_eq!(m.surfaces.zoomed_windows(), vec![1000]);
        let effects = if close {
            let Msg::Redraw(mut closed) =
                rects_placed(&[(2, 1000, 0, 0, 80, 13), (3, 1001, 14, 0, 80, 10)], 2)
            else {
                panic!("a placement is a redraw");
            };
            closed.insert(0, UiEvent::GridDestroy { grid: TREE_GRID });
            closed.insert(0, UiEvent::WinClose { grid: TREE_GRID });
            reported(&mut m, Msg::Redraw(closed), 1000, Some(&[]))
        } else {
            reported(
                &mut m,
                rects_placed(
                    &[
                        (TREE_GRID, TREE_WIN.0, 0, 0, 1, 24),
                        (2, 1000, 0, 2, 78, 13),
                        (3, 1001, 14, 2, 78, 10),
                    ],
                    2,
                ),
                1000,
                Some(&[]),
            )
        };
        assert!(
            m.surfaces.zoomed_windows().is_empty(),
            "close={close}: the zoom stood through rows no close in a row hands: {effects:?}"
        );
    }
}

/// `(tree | a) over (x | b)`, the columns lined up, `a` zoomed and `x`
/// and `b` squeezed to a row. The tree closes, and in the same report `x`
/// and `b` take ten rows from `a`. nvim's report names the row the tree
/// stands in, so its close hands columns alone and the zoom ends, as it
/// does on the same rows with no close.
#[test]
fn a_zoom_ends_on_rows_a_tree_closed_in_a_lined_up_row_never_hands() {
    let framed = |m: &mut Model, redraw: Msg| {
        let mut report = layout_report(m, &redraw, 1000, Some(&[]));
        for window in &mut report.windows {
            window.frame = Some(crate::native::placement::Frame::Row);
        }
        let mut effects = update(m, Msg::LayoutReported(report));
        effects.extend(update(m, redraw));
        effects
    };
    for close in [false, true] {
        let mut m = focused_windowed_tree();
        let _ = update(
            &mut m,
            rects_placed(
                &[
                    (TREE_GRID, TREE_WIN.0, 0, 0, 24, 12),
                    (2, 1000, 0, 25, 55, 12),
                    (3, 1001, 13, 0, 24, 11),
                    (4, 1002, 13, 25, 55, 11),
                ],
                2,
            ),
        );
        let _ = update(&mut m, window_invoke("zoom"));
        let _ = framed(
            &mut m,
            rects_placed(
                &[
                    (TREE_GRID, TREE_WIN.0, 0, 0, 1, 22),
                    (2, 1000, 0, 2, 78, 22),
                    (3, 1001, 23, 0, 1, 1),
                    (4, 1002, 23, 2, 78, 1),
                ],
                2,
            ),
        );
        assert_eq!(m.surfaces.zoomed_windows(), vec![1000]);
        let effects = if close {
            let Msg::Redraw(mut closed) = rects_placed(
                &[
                    (2, 1000, 0, 0, 80, 12),
                    (3, 1001, 13, 0, 1, 11),
                    (4, 1002, 13, 2, 78, 11),
                ],
                2,
            ) else {
                panic!("a placement is a redraw");
            };
            closed.insert(0, UiEvent::GridDestroy { grid: TREE_GRID });
            closed.insert(0, UiEvent::WinClose { grid: TREE_GRID });
            framed(&mut m, Msg::Redraw(closed))
        } else {
            framed(
                &mut m,
                rects_placed(
                    &[
                        (TREE_GRID, TREE_WIN.0, 0, 0, 1, 12),
                        (2, 1000, 0, 2, 78, 12),
                        (3, 1001, 13, 0, 1, 11),
                        (4, 1002, 13, 2, 78, 11),
                    ],
                    2,
                ),
            )
        };
        assert!(
            m.surfaces.zoomed_windows().is_empty(),
            "close={close}: the zoom stood through rows the tree's close never hands: {effects:?}"
        );
    }
}

/// `winheight=999`, `tree | (a over b over c)`: the verb zooms `a`, and
/// `:close` there moves the cursor into `b`, which takes `a`'s rows inside
/// the room `winheight` gives a window the cursor enters. Every window
/// left is where the zoom left it, and the zoom ends all the same, since
/// its window is gone: the tree goes back to its share.
#[test]
fn closing_the_zoomed_window_under_a_tall_winheight_puts_the_tree_back() {
    let column = |tree: u64, width: u64, rows: [(u64, u64, u64, u64); 3], cursor: u64| {
        let mut rects = vec![(TREE_GRID, TREE_WIN.0, 0, 0, tree, 24)];
        for (grid, win, row, height) in rows {
            rects.push((grid, win, row, tree + 1, width, height));
        }
        rects_placed(&rects, cursor)
    };
    let mut m = focused_windowed_tree();
    let _ = update(
        &mut m,
        column(
            24,
            55,
            [(2, 1000, 0, 18), (3, 1001, 19, 2), (4, 1002, 22, 2)],
            2,
        ),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, .. })]
        ),
        "a zooms: {effects:?}"
    );
    let _ = reported(
        &mut m,
        column(
            1,
            78,
            [(2, 1000, 0, 20), (3, 1001, 21, 1), (4, 1002, 23, 1)],
            2,
        ),
        1000,
        None,
    );
    let Msg::Redraw(mut closed) = column(
        1,
        78,
        [(2, 1000, 0, 20), (3, 1001, 0, 22), (4, 1002, 23, 1)],
        3,
    ) else {
        panic!("a placement is a redraw");
    };
    closed.retain(|event| {
        !matches!(
            event,
            UiEvent::WinPos { grid: 2, .. } | UiEvent::GridResize { grid: 2, .. }
        )
    });
    closed.insert(0, UiEvent::GridDestroy { grid: 2 });
    closed.insert(0, UiEvent::WinClose { grid: 2 });
    let closed = Msg::Redraw(closed);
    let mut report = layout_report(&m, &closed, 1000, None);
    report.focus = (20, 999);
    let mut effects = update(&mut m, Msg::LayoutReported(report));
    effects.extend(update(&mut m, closed));
    assert!(
        resets_the_tree(&effects),
        "the tree the zoom squeezed was left squeezed: {effects:?}"
    );
    assert!(forgets_the_zoom(&effects), "{effects:?}");
    assert!(m.surfaces.zooms.is_empty(), "the closed zoom is still held");
}

/// A windowed surface on a tabpage not shown is left out of the sizes a
/// press carries: nvim would resize it there, and no placement of it comes
/// until that tabpage is shown again.
#[test]
fn the_second_press_leaves_a_surface_on_another_tabpage_alone() {
    let tree = crate::native::geometry::NativeSurface::Tree;
    let mut m = focused_windowed_tree();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinHide { grid: TREE_GRID },
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let effects = update(&mut m, window_invoke("zoom"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ZoomWindow { restore: false, sizes, .. })] if sizes.is_empty()
        ),
        "the hidden sidebar was listed: {effects:?}"
    );
    assert!(
        !m.surfaces.awaits_size(tree),
        "a size was asked for a window nvim will not place"
    );
}

/// The inset a `FitWindow` carries.
fn fit_inset(effects: &[Effect]) -> Option<u16> {
    match effects {
        [Effect::Rpc(RpcCall::FitWindow { inset_cols })] => Some(*inset_cols),
        _ => None,
    }
}

/// `window fit` hands nvim the frame's columns under the look the session
/// is in: one a side for gapped tiles, none for gapless tiles or nvim's
/// own separators.
#[test]
fn fit_sends_the_looks_inset_for_the_focused_tile() {
    use crate::model::{Look, Panes};

    let mut m = vsplit_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![UiEvent::GridCursorGoto {
            grid: 6,
            row: 0,
            col: 0,
        }]),
    );
    assert_eq!(fit_inset(&update(&mut m, window_invoke("fit"))), Some(0));

    let _ = super::look::set_look(&mut m, Look::new(Panes::Tiles, true));
    assert_eq!(fit_inset(&update(&mut m, window_invoke("fit"))), Some(1));

    let _ = super::look::set_look(&mut m, Look::new(Panes::Tiles, false));
    assert_eq!(fit_inset(&update(&mut m, window_invoke("fit"))), Some(0));
}

/// `window fit` from view's own sidebar has no tile to size and says so.
#[test]
fn fit_from_a_windowed_sidebar_notices_and_sends_nothing() {
    let mut m = focused_windowed_tree();
    let effects = update(&mut m, window_invoke("fit"));
    assert_eq!(fit_inset(&effects), None, "{effects:?}");
    assert!(
        visible_texts(&m)
            .iter()
            .any(|line| line.contains("window fit")),
        "the cursor sits in the sidebar: {:?}",
        visible_texts(&m)
    );
}

/// Every `SetFitActive` in `effects`, as `(on, inset_cols)`.
fn fit_active_calls(effects: &[Effect]) -> Vec<(bool, u16)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::SetFitActive { on, inset_cols }) => Some((*on, *inset_cols)),
            _ => None,
        })
        .collect()
}

/// `[ui] fit_active` reaches nvim at every `VimEnter`, since a restarted
/// engine starts with no hook, and again on a look change, which moves the
/// inset the hook fits to. A session with it off sends nothing at either.
#[test]
fn fit_active_is_sent_at_vim_enter_and_again_when_the_look_moves_the_inset() {
    use crate::model::{Look, Panes};

    fn vim_enter(model: &mut Model) -> Vec<Effect> {
        update(
            model,
            Msg::EngineRequest(crate::msg::EngineRequest::VimEnter {
                token: ReplyToken { msgid: 7 },
                leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
            }),
        )
    }

    let mut off = vsplit_model();
    assert!(fit_active_calls(&vim_enter(&mut off)).is_empty());
    let flip = super::look::set_look(&mut off, Look::new(Panes::Tiles, true));
    assert!(fit_active_calls(&flip).is_empty(), "{flip:?}");

    let mut on = vsplit_model();
    on.fit_active = true;
    assert_eq!(fit_active_calls(&vim_enter(&mut on)), vec![(true, 0)]);
    let gapped = super::look::set_look(&mut on, Look::new(Panes::Tiles, true));
    assert_eq!(fit_active_calls(&gapped), vec![(true, 1)]);
    let gapless = update(
        &mut on,
        Msg::FeatureInvoke {
            generation: None,
            feature: "ui".to_string(),
            verb: "gaps".to_string(),
        },
    );
    assert_eq!(fit_active_calls(&gapless), vec![(true, 0)]);
}

/// `window float` with no view surface under the cursor moves nothing and
/// says so.
#[test]
fn float_with_no_surface_focused_notices_and_moves_nothing() {
    let mut m = vsplit_model();
    let effects = update(&mut m, window_invoke("float"));
    assert!(
        visible_texts(&m)
            .iter()
            .any(|line| line.contains("window float")),
        "no focused surface must raise a notice: {effects:?} {:?}",
        visible_texts(&m)
    );
}

/// `window float` flips whichever of view's own surfaces the cursor sits
/// in between windowed and overlay.
#[test]
fn float_moves_the_focused_surface_between_placements() {
    use crate::native::geometry::NativeSurface;

    let mut m = focused_windowed_tree();
    assert!(
        m.surfaces.windowed(NativeSurface::Tree),
        "the fixture must start the tree windowed"
    );
    let effects = update(&mut m, window_invoke("float"));
    assert!(
        !m.surfaces.windowed(NativeSurface::Tree),
        "the toggle must move the tree off windowed"
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Rpc(RpcCall::CloseNativeWindow { .. }))),
        "moving off windowed must close its window: {effects:?}"
    );
}

/// `window to_tabpage_<N>` hands the focused window's own handle and the
/// destination straight to the engine; the choreography that keeps its
/// buffer, cursor and view runs there (see
/// `view_engine::nvim_api::native_window::MOVE_WINDOW_TO_TABPAGE_CHUNK`).
#[test]
fn to_tabpage_asks_the_engine_for_the_focused_window_and_the_destination() {
    let mut m = wide_single_window_model();
    let effects = update(&mut m, window_invoke("to_tabpage_3"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::MoveWindowToTabpage { win, destination })]
                if *win == 2000 && *destination == TabpageDestination::Tabpage(3)
        ),
        "to_tabpage_3 must move the focused window's handle to tabpage 3: {effects:?}"
    );
}

/// `window to_tabpage_<N>` typed behind the `<Esc>` that leaves a
/// windowed tree moves the window that `<Esc>` puts the cursor back in,
/// though nvim's redraw of the move has not arrived.
#[test]
fn to_tabpage_behind_leaving_the_tree_moves_the_window_the_cursor_returns_to() {
    let mut m = windowed_tree_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let generation = opened_generation(&update(&mut m, tree_toggle()));
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    let _ = update(&mut m, tree_window_placed());
    let _ = update(&mut m, key("<Esc>"));
    let effects = update(&mut m, window_invoke("to_tabpage_2"));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::MoveWindowToTabpage { win, destination })]
                if *win == 1000 && *destination == TabpageDestination::Tabpage(2)
        ),
        "the move took a window other than the one <Esc> returns to: {effects:?}"
    );
}

/// nvim keeps the previous window per tabpage, so a window the cursor
/// passed through on another tabpage is not where `<Esc>` from the tree
/// returns: `to_tabpage` and `zoom` behind the leave ignore it and answer as
/// they do with no previous window recorded.
#[test]
fn a_previous_window_on_another_tabpage_is_not_where_leaving_the_tree_returns() {
    const OTHER_TAB_GRID: u64 = 3;
    let mut m = windowed_tree_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let generation = opened_generation(&update(&mut m, tree_toggle()));
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    let _ = update(&mut m, tree_window_placed());
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinHide { grid: 2 },
            UiEvent::WinHide { grid: TREE_GRID },
            UiEvent::GridResize {
                grid: OTHER_TAB_GRID,
                width: 80,
                height: 24,
            },
            UiEvent::WinPos {
                grid: OTHER_TAB_GRID,
                win: crate::events::WinHandle(1002),
                startrow: 0,
                startcol: 0,
                width: 80,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: OTHER_TAB_GRID,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinHide {
                grid: OTHER_TAB_GRID,
            },
            UiEvent::WinPos {
                grid: 2,
                win: crate::events::WinHandle(1000),
                startrow: 0,
                startcol: 24,
                width: 56,
                height: 24,
            },
            UiEvent::WinPos {
                grid: TREE_GRID,
                win: TREE_WIN,
                startrow: 0,
                startcol: 0,
                width: 24,
                height: 24,
            },
            UiEvent::GridCursorGoto {
                grid: TREE_GRID,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let _ = update(&mut m, key("<Esc>"));
    for verb in ["to_tabpage_2", "zoom"] {
        let effects = update(&mut m, window_invoke(verb));
        assert!(
            effects.iter().all(|effect| !matches!(
                effect,
                Effect::Rpc(RpcCall::MoveWindowToTabpage { .. } | RpcCall::Input { .. })
            )),
            "window {verb} acted on the window recorded on the other tabpage: {effects:?}"
        );
    }
}

/// A float hidden on the current tabpage is no target either: when the
/// window left before the tree is one nvim has since made a float and
/// hidden, `zoom` and `to_tabpage` show the no-target notice and send
/// nothing.
#[test]
fn a_hidden_float_left_before_the_tree_is_no_target() {
    const FLOAT_GRID: u64 = 9;
    let mut m = windowed_tree_model();
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: FLOAT_GRID,
                width: 20,
                height: 5,
            },
            UiEvent::WinPos {
                grid: FLOAT_GRID,
                win: crate::events::WinHandle(1005),
                startrow: 0,
                startcol: 40,
                width: 20,
                height: 5,
            },
            UiEvent::GridCursorGoto {
                grid: FLOAT_GRID,
                row: 0,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
    let generation = opened_generation(&update(&mut m, tree_toggle()));
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation,
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    let _ = update(&mut m, tree_window_placed());
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            UiEvent::WinFloatPos {
                grid: FLOAT_GRID,
                win: crate::events::WinHandle(1005),
                anchor: crate::events::FloatAnchor::NorthWest,
                anchor_grid: 1,
                zindex: 50,
                compindex: 0,
                screen_row: 2,
                screen_col: 40,
            },
            UiEvent::WinHide { grid: FLOAT_GRID },
            UiEvent::Flush,
        ]),
    );
    let _ = update(&mut m, key("<Esc>"));
    for verb in ["to_tabpage_2", "zoom"] {
        let effects = update(&mut m, window_invoke(verb));
        assert!(
            effects.iter().all(|effect| !matches!(
                effect,
                Effect::Rpc(RpcCall::MoveWindowToTabpage { .. } | RpcCall::Input { .. })
            )),
            "window {verb} acted on the hidden float: {effects:?}"
        );
        assert!(
            visible_texts(&m)
                .iter()
                .any(|line| line.contains(&format!("window {}", verb.trim_end_matches("_2")))),
            "window {verb} raised no notice"
        );
    }
}

/// `window to_tabpage_<N>` with no focused window moves nothing and says
/// so, on every other `window` verb's own terms.
#[test]
fn to_tabpage_with_no_focused_window_notices() {
    let mut m = model();
    let effects = update(&mut m, window_invoke("to_tabpage_1"));
    assert!(
        visible_texts(&m)
            .iter()
            .any(|line| line.contains("window to_tabpage")),
        "no focused window must raise a notice: {effects:?}"
    );
}

/// `notifications dismiss` takes down the newest entry on the stack,
/// whatever its class, and nothing older.
#[test]
fn dismiss_takes_down_the_newest_toast_and_nothing_else() {
    let mut m = model();
    let _ = m
        .engine
        .record_native_notice("first entry".to_string(), false);
    let _ = m
        .engine
        .record_native_notice("second entry".to_string(), false);
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "notifications".to_string(),
            verb: "dismiss".to_string(),
        },
    );
    let _ = effects;
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("first entry")),
        "{texts:?}"
    );
    assert!(
        !texts.iter().any(|line| line.contains("second entry")),
        "{texts:?}"
    );
}

/// `notifications dismiss` leaves a standing condition alone: it states
/// something that is still true, on [`Messages::dismiss_sticky`]'s own
/// terms.
#[test]
fn dismiss_leaves_a_standing_condition_alone() {
    let mut m = model();
    let _ = m.engine.messages.set_native_condition(Some("gaps are off"));
    let effects = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "notifications".to_string(),
            verb: "dismiss".to_string(),
        },
    );
    let _ = effects;
    let texts = visible_texts(&m);
    assert!(
        texts.iter().any(|line| line.contains("gaps are off")),
        "a standing condition must survive a dismiss: {texts:?}"
    );
}

/// Every [`crate::native::chords::DESKTOP_CHORDS`] row that reaches a verb
/// (`Rhs::Invoke`, so a press sends [`Msg::FeatureInvoke`]) has to
/// actually be pressable: its `twin` -- the key bound under
/// both profiles -- is either a [`crate::native::mappings::default_maps`]
/// row naming the same `(feature, verb)`, or one of the two `[keys]`
/// single-notation actions (`toggle_gaps`, `cycle_surfaces`) a `view.toml`
/// override reaches through `view-native`'s own registration path. Every
/// row ships as a `DEFAULT_MAPS` entry today, so `KEYS_ACTION_TWINS` is
/// empty; it exists so a chord added later that deliberately reaches its
/// twin through that other path fails by name here, where it would
/// otherwise fall through to a `Cow`-empty row nothing registers.
#[test]
fn every_twin_that_reaches_a_verb_is_a_default_map_row_or_a_keys_action() {
    use crate::native::chords::desktop_chords;
    use crate::native::mappings::{default_maps, Rhs};

    const KEYS_ACTION_TWINS: &[(&str, &str, &str)] = &[];

    for chord in desktop_chords() {
        if !matches!(chord.rhs, Rhs::Invoke) {
            continue;
        }
        let carried_by_default_maps = default_maps().iter().any(|spec| {
            spec.feature == chord.feature
                && spec.verb == chord.verb
                && spec.lhs.as_ref() == chord.twin
        });
        let carried_by_keys_action = KEYS_ACTION_TWINS.iter().any(|(feature, verb, twin)| {
            *feature == chord.feature && *verb == chord.verb && *twin == chord.twin
        });
        assert!(
            carried_by_default_maps || carried_by_keys_action,
            "{}'s twin {} reaches ({}, {}) but is neither a default_maps row nor a \
             declared keys action",
            chord.id,
            chord.twin,
            chord.feature,
            chord.verb
        );
    }
}

/// A bare `:View keys profile` (no argument) asks what is live, so it must
/// set the report flag `view/src/native.rs` watches through
/// `Stage::ProfileFlip` and move nothing else -- naming a profile still
/// flips `key_profile_override` and leaves the flag alone.
#[test]
fn a_bare_keys_profile_invoke_requests_a_report_and_flips_nothing() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "keys".to_string(),
            verb: "profile".to_string(),
        },
    );
    assert!(
        m.key_profile_report_requested,
        "a bare profile invoke must request the report"
    );
    assert_eq!(
        m.key_profile_override, None,
        "a bare profile invoke must not move the override"
    );

    let mut m = model();
    let _ = update(
        &mut m,
        Msg::FeatureInvoke {
            generation: None,
            feature: "keys".to_string(),
            verb: "profile desktop".to_string(),
        },
    );
    assert!(
        !m.key_profile_report_requested,
        "naming a profile must not request the report"
    );
}

fn text_line(grid: u64, row: u64, col_start: u64, text: &str) -> UiEvent {
    UiEvent::GridLine {
        grid,
        row,
        col_start,
        cells: text
            .chars()
            .map(|c| crate::events::GridCell {
                text: c.to_string(),
                hl_id: 0,
                repeat: 1,
            })
            .collect(),
    }
}

fn win_pos(grid: u64, win: u64, startcol: u64, width: u64, height: u64) -> UiEvent {
    UiEvent::WinPos {
        grid,
        win: crate::events::WinHandle(win),
        startrow: 0,
        startcol,
        width,
        height,
    }
}

fn grid_resize(grid: u64, width: u64, height: u64) -> UiEvent {
    UiEvent::GridResize {
        grid,
        width,
        height,
    }
}

/// The op sequence `VIEW_REDRAW_LOG` recorded for a tiled NvimTree, look.rs
/// and README.md layout shrunk from 220x50 to 150x38 under a login config.
/// nvim answers the shrink with the new slots and every window grid at its
/// standing request, which leaves README's grid 91 columns wide in a 23
/// column slot, and only view's own request brings it down to 21x34.
///
/// Each flush holds every grid at the size its last `grid_resize` named,
/// README's grid keeps the top-left corner nvim's own copy keeps, and the
/// requests view sends are the inner sizes nvim then announced.
///
/// Disconfirm: `Grid::resize` keeping the old width fails the flush
/// assertion at the first flush after the shrink.
#[test]
fn a_recorded_tile_shrink_leaves_every_grid_at_the_size_nvim_last_announced() {
    let mut m = model();
    let _ = super::look::set_look(
        &mut m,
        crate::model::Look::new(crate::model::Panes::Tiles, true),
    );
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 220,
            height: 50,
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            grid_resize(1, 218, 49),
            UiEvent::GridClear { grid: 1 },
            win_pos(5, 1003, 31, 93, 48),
            win_pos(2, 1000, 125, 93, 48),
            grid_resize(7, 28, 46),
            grid_resize(5, 91, 46),
            grid_resize(2, 91, 46),
            win_pos(7, 1004, 0, 30, 48),
            text_line(2, 1, 0, "    2 <img src=\"assets/view-logo.svg\""),
            UiEvent::Flush,
        ]),
    );

    let _ = update(
        &mut m,
        Msg::Resized {
            width: 150,
            height: 38,
        },
    );
    let effects = update(
        &mut m,
        Msg::Redraw(vec![
            grid_resize(1, 148, 37),
            UiEvent::GridClear { grid: 1 },
            win_pos(7, 1004, 0, 30, 36),
            win_pos(5, 1003, 31, 93, 36),
            win_pos(2, 1000, 125, 23, 36),
            grid_resize(7, 28, 46),
            grid_resize(5, 91, 46),
            grid_resize(2, 91, 46),
            UiEvent::Flush,
        ]),
    );
    let mut requests: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::TryResizeGrid {
                grid,
                width,
                height,
            }) => Some((grid.0, *width, *height)),
            _ => None,
        })
        .collect();
    requests.sort_unstable();
    assert_eq!(
        requests,
        vec![(2, 21, 34), (5, 91, 34), (7, 28, 34)],
        "the shrunk slots owe the inner sizes nvim announced next: {effects:?}"
    );

    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            grid_resize(7, 28, 34),
            grid_resize(5, 91, 34),
            grid_resize(2, 21, 34),
            text_line(2, 1, 6, "ter\">"),
            UiEvent::Flush,
        ]),
    );
    let grids = m.engine.grids();
    assert_eq!(grids.unannounced_size(), None);
    for (grid, size) in [(1, (148, 37)), (7, (28, 34)), (5, (91, 34)), (2, (21, 34))] {
        assert_eq!(
            grids.grid(GridId(grid)).map(crate::grid::Grid::size),
            Some(size),
            "grid {grid}"
        );
    }
    assert_eq!(
        grids.grid(GridId(2)).map(|g| g.row_text(1)).as_deref(),
        Some("    2 ter\">src=\"asset"),
        "the copied corner keeps what nvim's own copy keeps, under the cells it rewrote"
    );
}

/// The replacement engine reuses the dead one's grid ids, and a flush that
/// places one of them before sizing it holds that grid at no size either
/// engine announced for it.
///
/// Disconfirm: `forget_grids` keeping every announced size fails the flush
/// assertion at the replacement's first flush.
#[test]
fn a_restart_forgets_the_sizes_the_dead_engine_announced() {
    let mut m = model();
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = update(
        &mut m,
        Msg::Redraw(vec![
            grid_resize(1, 80, 23),
            grid_resize(2, 80, 22),
            win_pos(2, 1000, 0, 80, 22),
            UiEvent::Flush,
        ]),
    );
    let _ = restart(&mut m);

    let _ = update(
        &mut m,
        Msg::Redraw(vec![win_pos(2, 1000, 0, 40, 22), UiEvent::Flush]),
    );
    assert_eq!(m.engine.grids().unannounced_size(), None);
    let _ = update(
        &mut m,
        Msg::Redraw(vec![grid_resize(2, 40, 22), UiEvent::Flush]),
    );
    let grids = m.engine.grids();
    assert_eq!(grids.unannounced_size(), None);
    assert_eq!(
        grids.grid(GridId(2)).map(crate::grid::Grid::size),
        Some((40, 22))
    );
}

fn feature_invoke(feature: &str, verb: &str) -> Msg {
    Msg::FeatureInvoke {
        generation: None,
        feature: feature.to_string(),
        verb: verb.to_string(),
    }
}

/// The picker's three defaults as registration reports them, each carrying
/// the verb it runs.
fn claim_picker_verbs(m: &mut Model) {
    let claimed = [
        ("<Space>ff", "files"),
        ("<Space>fb", "buffers"),
        ("<Space>fg", "grep"),
    ]
    .into_iter()
    .map(|(keys, verb)| {
        crate::native::mappings::MappingClaim::new("picker", keys, false)
            .with_keys(Some(keys.to_string()))
            .with_verb(verb)
    })
    .collect();
    let _ = update(
        m,
        Msg::MappingsClaimed {
            claimed,
            colon_mapped: false,
            generation: 0,
        },
    );
}

fn newest_fired(m: &Model) -> crate::native::key_log::Fired {
    m.key_log()
        .get(0)
        .map(|entry| entry.fired.clone())
        .expect("a row was logged")
}

fn key_log_rows(m: &Model) -> Option<Vec<String>> {
    m.overlays().iter().find_map(|overlay| match &overlay.kind {
        OverlayKind::KeyLog(view) => {
            Some(view.view().rows.into_iter().map(|row| row.label).collect())
        }
        _ => None,
    })
}

/// A key that fires one of a feature's several defaults is logged as the
/// row of the verb it ran, with the key that ran it.
#[test]
fn a_picker_default_logs_the_row_of_the_verb_that_fired() {
    use crate::native::key_log::Fired;
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_picker_verbs(&mut m);
    let _ = typed(&mut m, &[" ", "f", "g"]);
    let _ = update(&mut m, feature_invoke("picker", "grep"));
    let Fired::View {
        feature, verb, lhs, ..
    } = newest_fired(&m)
    else {
        panic!("a view row");
    };
    assert_eq!(
        (feature.as_str(), verb.as_str(), lhs.as_deref()),
        ("picker", "grep", Some("<Space>fg"))
    );
}

/// A `:View` typed by hand runs no key, so its row names none.
#[test]
fn a_typed_view_command_logs_no_key() {
    use crate::native::key_log::Fired;
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_picker_verbs(&mut m);
    let line = [
        ":", "V", "i", "e", "w", " ", "p", "i", "c", "k", "e", "r", " ", "g", "r", "e", "p", "<CR>",
    ];
    let _ = typed(&mut m, &line);
    let _ = update(&mut m, feature_invoke("picker", "grep"));
    let Fired::View { verb, lhs, .. } = newest_fired(&m) else {
        panic!("a view row");
    };
    assert_eq!((verb.as_str(), lhs), ("grep", None));
}

/// A user's own mapping handed on to nvim from a surface of view's own is
/// logged with its key and whose it is.
#[test]
fn a_users_mapping_from_a_surface_is_logged_with_its_owner() {
    use crate::native::key_log::Fired;
    use crate::native::mappings::MappingOwner;
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let _ = update(
        &mut m,
        Msg::UserMappingsRead {
            keys: vec!["<Space>fg".to_string()],
            timeoutlen: Some(Duration::from_millis(1000)),
            cmdline: Vec::new(),
        },
    );
    let _ = update(
        &mut m,
        Msg::UserMappingOwners {
            owners: vec![(
                "<Space>fg".to_string(),
                MappingOwner::new("Live grep", Some("keys.vim".to_string())),
            )],
        },
    );
    let _ = typed(&mut m, &[" ", "f", "g"]);
    let Fired::User { lhs, owner } = newest_fired(&m) else {
        panic!("a user row");
    };
    assert_eq!(lhs, "<Space>fg");
    assert_eq!(
        owner.map(|owner| owner.describe()).as_deref(),
        Some("Live grep (keys.vim)")
    );
}

fn user_rows(m: &Model) -> Vec<String> {
    m.key_log()
        .entries()
        .filter_map(|entry| match &entry.fired {
            crate::native::key_log::Fired::User { lhs, .. } => Some(lhs.clone()),
            crate::native::key_log::Fired::View { .. } => None,
        })
        .collect()
}

/// A user's own mapping typed in a buffer in normal mode is logged once, on
/// its last key, and every key reaches nvim as typed and in order. The
/// prefix logs nothing.
#[test]
fn a_users_mapping_typed_in_a_buffer_is_logged_once_it_completes() {
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(
        &mut m,
        &["<Space>fg", "gd"],
        Some(Duration::from_millis(1000)),
    );
    let keys = ["x", " ", "f"];
    let effects = typed(&mut m, &keys);
    assert_eq!(meta_inputs(&effects), keys, "{effects:?}");
    assert!(user_rows(&m).is_empty(), "{:?}", user_rows(&m));
    let effects = typed(&mut m, &["g"]);
    assert_eq!(meta_inputs(&effects), ["g"], "{effects:?}");
    assert_eq!(user_rows(&m), ["<Space>fg"]);
    answered(&mut m);
    let _ = typed(&mut m, &["g", "d"]);
    assert_eq!(user_rows(&m), ["gd", "<Space>fg"]);
}

/// The same keys in insert mode are text, and log nothing.
#[test]
fn a_users_mapping_typed_in_insert_mode_logs_nothing() {
    let mut m = started_model();
    m.engine.mode.current = "insert".to_string();
    user_mappings(&mut m, &["<Space>fg"], Some(Duration::from_millis(1000)));
    let keys = [" ", "f", "g"];
    let effects = typed(&mut m, &keys);
    assert_eq!(meta_inputs(&effects), keys, "{effects:?}");
    assert!(m.key_log().is_empty());
}

/// The open log shows a mapping that fires after it opened, and the same
/// toggle closes it.
#[test]
fn the_open_key_log_shows_new_rows_and_its_toggle_closes_it() {
    let mut m = started_model();
    let _ = update(&mut m, feature_invoke("keys", "log"));
    let before = key_log_rows(&m).expect("the toggle opens the log").len();
    m.dirty = false;
    let _ = update(&mut m, feature_invoke("tree", "toggle"));
    let rows = key_log_rows(&m).expect("still open");
    assert_eq!(rows.len(), before + 1, "{rows:?}");
    assert!(rows[0].contains("view    tree toggle"), "{rows:?}");
    assert!(m.dirty);

    let _ = update(&mut m, feature_invoke("keys", "log"));
    assert_eq!(key_log_rows(&m), None);
}

/// Opening and closing the log asks nvim nothing, and while it stands open
/// and unentered every key still reaches nvim.
#[test]
fn the_unentered_key_log_leaves_every_key_to_nvim() {
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    let opened = update(&mut m, feature_invoke("keys", "log"));
    assert!(
        !opened.iter().any(|effect| matches!(effect, Effect::Rpc(_))),
        "{opened:?}"
    );
    assert_eq!(m.focus(), Focus::Engine);
    for notation in ["i", "j", "k", "y", "G", "<Esc>"] {
        let effects = press(&mut m, notation);
        assert_eq!(meta_inputs(&effects), [notation], "{effects:?}");
    }
    assert!(key_log_rows(&m).is_some());
    let closed = update(&mut m, feature_invoke("keys", "log"));
    assert!(
        !closed.iter().any(|effect| matches!(effect, Effect::Rpc(_))),
        "{closed:?}"
    );
}

/// The walk behind `KEY_LOG_KEYS`: every key it documents, pressed as the
/// key events the input layer builds, changes something in the entered log.
#[test]
fn every_documented_key_log_key_answers_a_real_keystroke() {
    for (key, what) in crate::update::key_log::KEY_LOG_KEYS {
        let mut m = Model::with_term_size(80, 24);
        for i in 0..40 {
            m.key_log.log.push(crate::native::key_log::Fired::User {
                lhs: format!("#{i}"),
                owner: None,
            });
        }
        let _ = update(&mut m, feature_invoke("keys", "focus"));
        // from the middle, so a key moving either way has somewhere to go
        let _ = press(&mut m, "<C-d>");
        let selected = |m: &Model| {
            m.overlays().iter().find_map(|overlay| match &overlay.kind {
                OverlayKind::KeyLog(view) => view.view().selected,
                _ => None,
            })
        };
        let before = selected(&m);
        m.dirty = false;
        let mut effects = Vec::new();
        for notation in real_key_events(key) {
            effects = press(&mut m, notation);
        }
        assert!(
            before != selected(&m) || !effects.is_empty() || m.dirty,
            "`{key}` ({what}) is documented but does nothing when pressed"
        );
    }
}

/// A mapping of the user's that one of view's keys extends is one nvim
/// waits on: the keys that complete view's run view's alone, and the user's
/// mapping is logged only once a key parts from view's.
#[test]
fn a_users_mapping_a_view_key_extends_is_logged_only_when_it_ran() {
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(&mut m, &["<Space>w"], Some(Duration::from_millis(1000)));
    let _ = typed(&mut m, &[" ", "w", "z"]);
    assert!(user_rows(&m).is_empty(), "{:?}", user_rows(&m));
    let _ = update(&mut m, feature_invoke("window", "zoom"));
    let _ = typed(&mut m, &[" ", "w", "x"]);
    assert_eq!(user_rows(&m), ["<Space>w"]);
}

/// A desktop chord and the leader key it mirrors run the same verb, and
/// the row names the chord that was pressed, with nothing displaced.
#[test]
fn a_desktop_chord_logs_its_own_key_and_never_its_leader_twins() {
    use crate::native::key_log::Fired;
    use crate::native::mappings::{MappingClaim, MappingOwner};
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    let claimed = vec![
        MappingClaim::new("window", "<leader>wz", true)
            .with_keys(Some("<Space>wz".to_string()))
            .with_verb("zoom")
            .with_displaced(Some(MappingOwner::new("Mine", None))),
        MappingClaim::new("window", "<D-z>", false)
            .with_keys(Some("<D-z>".to_string()))
            .with_verb("zoom"),
    ];
    let _ = update(
        &mut m,
        Msg::MappingsClaimed {
            claimed,
            colon_mapped: false,
            generation: 0,
        },
    );
    let _ = typed(&mut m, &["<D-z>"]);
    let _ = update(&mut m, feature_invoke("window", "zoom"));
    let Fired::View { lhs, displaced, .. } = newest_fired(&m) else {
        panic!("a view row");
    };
    assert_eq!((lhs.as_deref(), displaced), (Some("<D-z>"), None));
}

/// The press that asked for trust is logged once; answering the prompt
/// runs the invocation again and logs nothing more.
#[test]
fn an_invocation_run_again_after_trust_logs_one_row() {
    let mut m = started_model();
    m.ai_enabled = true;
    m.ai_trusted = false;
    let _ = update(&mut m, feature_invoke("ai", "toggle"));
    assert_eq!(m.key_log().len(), 1);
    let _ = update(
        &mut m,
        Msg::AiTrustResolved {
            trusted: true,
            verb: "toggle".to_string(),
        },
    );
    assert_eq!(m.key_log().len(), 1, "one press, one row");
    let _ = update(&mut m, feature_invoke("ai", "toggle"));
    assert_eq!(m.key_log().len(), 2, "the next press logs again");
}

/// A click over the unentered log never panics, and the key after it still
/// reaches nvim.
#[test]
fn a_click_over_the_unentered_key_log_keeps_the_next_key_for_nvim() {
    let mut m = full_screen_model();
    m.engine.mode.current = "normal".to_string();
    let _ = update(&mut m, feature_invoke("keys", "log"));
    let rect = m
        .overlays()
        .iter()
        .find(|overlay| matches!(overlay.kind, OverlayKind::KeyLog(_)))
        .map(|overlay| m.overlay_rect(overlay))
        .expect("the log is open");
    let _ = update(&mut m, click(rect.row + 1, rect.col + 1));
    let _ = update(&mut m, mouse("release", rect.row + 1, rect.col + 1));
    let effects = press(&mut m, "j");
    assert_eq!(meta_inputs(&effects), ["j"], "{effects:?}");
    assert!(key_log_rows(&m).is_some(), "the click left the log open");
}

/// Moves nvim's cursor to `row` of a global grid as large as `m`'s
/// terminal.
fn cursor_at(m: &mut Model, row: u64) {
    let (width, height) = (u64::from(m.term_width), u64::from(m.term_height));
    let _ = update(
        m,
        Msg::Redraw(vec![
            UiEvent::GridResize {
                grid: 1,
                width,
                height,
            },
            UiEvent::GridCursorGoto {
                grid: 1,
                row,
                col: 0,
            },
            UiEvent::Flush,
        ]),
    );
}

fn key_log_rect(m: &Model) -> crate::native::geometry::OverlayRect {
    let overlay = m
        .overlays()
        .iter()
        .find(|overlay| matches!(overlay.kind, OverlayKind::KeyLog(_)))
        .expect("the log is open");
    assert_eq!(m.joined_anchor(overlay), None, "the log docks nowhere");
    m.overlay_rect(overlay)
}

/// The log sits inside the screen, clear of the top and bottom rows the
/// frames draw their borders on, at most 120 columns wide, and as wide as
/// an 80-column screen. It takes no width from the tiles under it. It sits
/// at the bottom, and moves to the top while the cursor's row is under it,
/// so the line being edited stays in sight.
#[test]
fn the_key_log_fits_inside_the_frames_and_stays_clear_of_the_cursor() {
    for (width, want) in [(160, 120), (80, 80)] {
        let mut m = Model::with_term_size(width, 40)
            .with_look(crate::model::Look::new(crate::model::Panes::Tiles, false));
        cursor_at(&mut m, 3);
        let _ = update(&mut m, feature_invoke("keys", "log"));
        let rect = key_log_rect(&m);
        let (top, status) = (m.chrome_rows(), 40 - m.cmdline_rows() - 1);
        assert_eq!(rect.width, want, "{width} columns: {rect:?}");
        assert!(rect.col + rect.width <= width, "{rect:?}");
        assert!(rect.row > top, "clear of the top border: {rect:?}");
        assert!(
            rect.row + rect.height <= status,
            "clear of the status row: {rect:?}"
        );
        assert!(
            rect.row > 20,
            "a cursor near the top: at the bottom {rect:?}"
        );
        assert!(!(rect.row..rect.row + rect.height).contains(&3), "{rect:?}");

        cursor_at(&mut m, 36);
        let rect = key_log_rect(&m);
        assert!(
            rect.row < 20,
            "a cursor near the bottom: at the top {rect:?}"
        );
        assert!(rect.row > top, "clear of the top border: {rect:?}");
        assert!(
            !(rect.row..rect.row + rect.height).contains(&36),
            "{rect:?}"
        );
    }
}

/// The log is as tall as its rows and its frame, three rows at the least
/// and 40 percent of the screen at the most.
#[test]
fn the_key_log_grows_with_its_rows() {
    let mut m = Model::with_term_size(160, 40)
        .with_look(crate::model::Look::new(crate::model::Panes::Tiles, false));
    let _ = update(&mut m, feature_invoke("keys", "log"));
    assert_eq!(key_log_rect(&m).height, 3, "the row opening the log");
    let log = |m: &mut Model, n: usize| {
        for i in 0..n {
            m.key_log.log.push(crate::native::key_log::Fired::User {
                lhs: format!("#{i}"),
                owner: None,
            });
        }
        let _ = update(m, Msg::Redraw(vec![UiEvent::Flush]));
    };
    log(&mut m, 4);
    let rect = key_log_rect(&m);
    assert_eq!(rect.height, 7, "five rows and the frame: {rect:?}");
    assert!(rect.row + rect.height < 40, "{rect:?}");
    log(&mut m, 100);
    let rect = key_log_rect(&m);
    assert!(rect.height <= 16 && rect.height > 10, "{rect:?}");
}

/// Logs the user's mappings `keys` with `'timeoutlen'` at `wait`, and
/// types `(key, ms)`, each at that many milliseconds into the session.
fn typed_at(m: &mut Model, keys: &[&str], wait: Option<Duration>, typed: &[(&str, u64)]) {
    m.engine.mode.current = "normal".to_string();
    user_mappings(m, keys, wait);
    for (key, ms) in typed {
        m.set_now(std::time::SystemTime::UNIX_EPOCH + Duration::from_millis(*ms));
        let _ = update(m, self::key(key));
    }
}

/// A pause past `'timeoutlen'` inside a run is where nvim gave up on the
/// longer mapping: a key after it completes no mapping with the keys
/// before the pause, and a whole mapping held there is the one nvim ran,
/// stamped with its own last key. With `'timeout'` off nvim waits for good.
#[test]
fn a_pause_past_timeoutlen_ends_the_run_where_nvim_ended_it() {
    let wait = Some(Duration::from_millis(300));
    let typed = [(" ", 0), ("f", 100), ("g", 2000)];
    let mut m = started_model();
    typed_at(&mut m, &["<Space>fg"], wait, &typed);
    assert!(user_rows(&m).is_empty(), "{:?}", user_rows(&m));

    let mut m = started_model();
    typed_at(&mut m, &["<Space>f", "<Space>fg"], wait, &typed);
    assert_eq!(user_rows(&m), ["<Space>f"]);
    let at = m.key_log().get(0).expect("a row").at;
    assert_eq!(
        at,
        std::time::SystemTime::UNIX_EPOCH + Duration::from_millis(100)
    );

    let mut m = started_model();
    typed_at(&mut m, &["<Space>fg"], None, &typed);
    assert_eq!(user_rows(&m), ["<Space>fg"], "'notimeout' waits for good");
}

/// A fired user mapping's own keys leave no mode behind them, so after
/// nvim answers, the keys after it are matched, view's own included. Until
/// then its rhs may have left normal mode, so nothing after it logs, and a
/// view key nvim does run is logged with its key, never as a typed
/// `:View`. The hold reads the user's keys as theirs and arms behind them.
#[test]
fn keys_after_a_users_mapping_are_matched_once_nvim_answers_it() {
    use crate::native::key_log::Fired;
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(
        &mut m,
        &["<Space>c", "s"],
        Some(Duration::from_millis(1000)),
    );
    let _ = typed(&mut m, &[" ", "c"]);
    answered(&mut m);
    let _ = typed(&mut m, &["s"]);
    assert_eq!(user_rows(&m), ["s", "<Space>c"]);
    answered(&mut m);
    let _ = typed(&mut m, &[" ", "c"]);
    answered(&mut m);
    let _ = typed(&mut m, &[" ", "e"]);
    assert!(m.submit_hold.is_holding(), "view's key arms the hold");

    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(
        &mut m,
        &["<Space>c", "s"],
        Some(Duration::from_millis(1000)),
    );
    let _ = typed(&mut m, &[" ", "c", "s"]);
    assert_eq!(user_rows(&m), ["<Space>c"], "s may have been typed text");
    let _ = typed(&mut m, &[" ", "e"]);
    assert!(
        m.submit_hold.is_holding(),
        "the user's s leaves no mode by itself"
    );
    let _ = update(&mut m, feature_invoke("tree", "toggle"));
    let Fired::View { lhs, .. } = newest_fired(&m) else {
        panic!("a view row");
    };
    assert_eq!(lhs.as_deref(), Some("<Space>e"), "never a typed :View");
}

/// A mapping whose rhs draws nothing gets no answer, and a key pressed a
/// round trip after it with no mode reported is read in normal mode.
#[test]
fn a_key_a_round_trip_after_a_quiet_mapping_is_matched() {
    let wait = Some(Duration::from_millis(1000));
    for (late, want) in [(100, vec!["<Space>c"]), (500, vec!["s", "<Space>c"])] {
        let mut m = started_model();
        typed_at(
            &mut m,
            &["<Space>c", "s"],
            wait,
            &[(" ", 0), ("c", 10), ("s", 10 + late)],
        );
        assert_eq!(user_rows(&m), want, "s {late} ms after the mapping");
    }
}

/// A mapping nvim ran when `'timeoutlen'` ran out was answered a round
/// trip after that, so a key pressed later than both is matched.
#[test]
fn a_key_long_after_a_timed_out_mapping_is_matched() {
    let wait = Some(Duration::from_millis(300));
    for (late, want) in [(400, vec!["<Space>c"]), (2000, vec!["s", "<Space>c"])] {
        let mut m = started_model();
        typed_at(
            &mut m,
            &["<Space>c", "<Space>cx", "s"],
            wait,
            &[(" ", 0), ("c", 10), ("s", 10 + late)],
        );
        assert_eq!(user_rows(&m), want, "s {late} ms after the mapping");
    }
}

/// A user's mapping nvim has not answered yet leaves view's hold armed,
/// the `c` of `<Space>c` counting as the mapping's and no change of mode:
/// the keys typed at once after view's sequence wait for its invocation,
/// and none of them reaches nvim as a command or logs a row.
#[test]
fn a_users_mapping_never_lets_typed_ahead_keys_through() {
    // `a` also takes an argument where nvim reads it as a command
    for (lhs, last) in [("<Space>c", "c"), ("<Space>a", "a")] {
        let mut m = started_model();
        m.engine.mode.current = "normal".to_string();
        claim_invocations(&mut m, &LEADER_CLAIMS);
        user_mappings(&mut m, &[lhs, "m"], Some(Duration::from_millis(1000)));
        let _ = typed(&mut m, &[" ", last, " ", "u", "f"]);
        assert!(
            m.submit_hold.is_holding(),
            "{lhs}: view's key arms the hold"
        );
        let sent: Vec<_> = typed(&mut m, &["m", "a", "i", "n"])
            .into_iter()
            .filter(|effect| matches!(effect, Effect::Rpc(RpcCall::Input { .. })))
            .collect();
        assert!(sent.is_empty(), "{lhs}: {sent:?}");
        assert_eq!(user_rows(&m), [lhs], "no row for m");
    }
}

/// Seeds the key round trips view has read with two readings.
fn round_trips(m: &mut Model, low_ms: u64, high_ms: u64) {
    m.engine.key_round_trips[0] = Some(Duration::from_millis(low_ms));
    m.engine.key_round_trips[1] = Some(Duration::from_millis(high_ms));
}

/// `<Space>f`, a pause at `'timeoutlen'` 300 with the round trips 36 ms
/// apart, then `fmain` at speed: the hold arms on the second `f` and no
/// key of `main` reaches nvim, whether nvim waited the pause out or gave
/// up on it.
#[test]
fn a_pause_inside_view_keys_never_lets_the_rest_through() {
    for pause in [280, 299, 350] {
        let mut m = started_model();
        claim_invocations(&mut m, &[("picker", "<Space>ff")]);
        round_trips(&mut m, 4, 40);
        typed_at(
            &mut m,
            &["<Space>c"],
            Some(Duration::from_millis(300)),
            &[(" ", 0), ("f", 10), ("f", 10 + pause)],
        );
        assert!(m.submit_hold.is_holding(), "{pause} ms: the hold arms");
        let mut sent = Vec::new();
        for (key, after) in [("m", 10), ("a", 20), ("i", 30), ("n", 40)] {
            let at = Duration::from_millis(10 + pause + after);
            m.set_now(std::time::SystemTime::UNIX_EPOCH + at);
            let effects = update(&mut m, self::key(key));
            sent.extend(meta_inputs(&effects).into_iter().map(str::to_string));
        }
        assert!(sent.is_empty(), "{pause} ms: {sent:?}");
    }
}

/// A gap inside the spread of the recent round trips may have read past
/// `'timeoutlen'` on nvim's clock, so the mapping it ends logs no row.
#[test]
fn a_gap_inside_the_round_trip_spread_logs_no_row() {
    for (high, want) in [(4, vec!["<Space>fg"]), (40, vec![])] {
        let mut m = started_model();
        round_trips(&mut m, 4, high);
        typed_at(
            &mut m,
            &["<Space>fg"],
            Some(Duration::from_millis(300)),
            &[(" ", 0), ("f", 10), ("g", 290)],
        );
        assert_eq!(user_rows(&m), want, "round trips 4 and {high} ms");
    }
}

/// A whole mapping held at a gap close to `'timeoutlen'` ran on either
/// clock before the key behind it, so an `i` there entered insert mode and
/// the keys after it are typed text even once nvim answers.
#[test]
fn a_mode_key_behind_a_mapping_held_at_a_close_gap_starts_no_row() {
    let mut m = started_model();
    round_trips(&mut m, 4, 40);
    typed_at(
        &mut m,
        &["<Space>f", "<Space>fio", "x"],
        Some(Duration::from_millis(300)),
        &[(" ", 0), ("f", 10), ("i", 20), ("x", 300)],
    );
    answered(&mut m);
    m.set_now(std::time::SystemTime::UNIX_EPOCH + Duration::from_millis(310));
    let _ = update(&mut m, self::key("x"));
    assert!(user_rows(&m).is_empty(), "{:?}", user_rows(&m));
}

/// A mapping nvim ran when `'timeoutlen'` ran out, behind it a key that
/// leaves normal mode and that nvim swallowed: a key pressed a round trip
/// after nvim ran the mapping is read in normal mode.
#[test]
fn a_key_a_round_trip_after_a_timed_out_mapping_is_matched() {
    let mut m = started_model();
    typed_at(
        &mut m,
        &["<Space>c", "<Space>coy", "s"],
        Some(Duration::from_millis(300)),
        &[(" ", 0), ("c", 10), ("o", 20), ("s", 620)],
    );
    assert_eq!(user_rows(&m), ["s", "<Space>c"]);
}

/// One thing that happens in a sequence the hold is graded on.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// A key pressed this many milliseconds after the one before it.
    Key(&'static str, u64),
    /// nvim answers with a cursor move and no change of mode.
    Answer,
    /// nvim answers a key sent before the latest one with a cursor move,
    /// arriving after the latest key went out and sooner than a round trip
    /// after it.
    Late,
    /// nvim answers with its echo of the pending command alone, the way it
    /// answers a key that waits for its argument.
    Echo,
    /// nvim answers with an error message alone.
    Error,
    /// nvim reports this mode.
    Mode(&'static str),
    /// A click on the buffer.
    Click,
    /// A paste into the buffer.
    Paste,
}

/// A key pressed 10 ms after the one before it.
const fn k(key: &'static str) -> Step {
    Step::Key(key, 10)
}

/// `f <Space> f f m` typed over a local link: nvim echoes each `f` waiting
/// for its argument, moves the cursor for each jump, and `m` waits for its
/// mark as the last key.
const ANSWERED_JUMP: [Step; 9] = [
    k("f"),
    Step::Echo,
    k(" "),
    Step::Answer,
    k("f"),
    Step::Echo,
    k("f"),
    Step::Answer,
    k("m"),
];

/// `events` as a batch nvim sent in answer to the latest key, arriving `at`
/// milliseconds into the session, and the effects of applying it.
fn engine_batch_at(m: &mut Model, events: Vec<UiEvent>, at: u64) -> Vec<Effect> {
    let stamp = SpecStamp::new(Duration::from_millis(at));
    let _ = crate::native::speculate::fold_redraw(m, &events, stamp);
    update(m, Msg::Redraw(events))
}

/// `events` as a batch nvim sent in answer to the latest key, and the
/// effects of applying it.
fn engine_batch(m: &mut Model, events: Vec<UiEvent>) -> Vec<Effect> {
    engine_batch_at(m, events, 0)
}

/// Applies `step` to `m` at `at` milliseconds into the session, and the
/// effects it had. A batch from nvim arrives at `at`.
fn apply_step(m: &mut Model, step: Step, at: u64) -> Vec<Effect> {
    let grid = m.engine.grids().cursor_local().0 .0;
    match step {
        Step::Key(key, _) => {
            m.set_now(std::time::SystemTime::UNIX_EPOCH + Duration::from_millis(at));
            update(m, self::key(key))
        }
        Step::Answer | Step::Late => engine_batch_at(
            m,
            vec![
                UiEvent::GridCursorGoto {
                    grid,
                    row: 0,
                    col: 0,
                },
                UiEvent::Flush,
            ],
            at,
        ),
        Step::Echo => engine_batch_at(
            m,
            vec![
                UiEvent::MsgShowcmd {
                    content: Vec::new(),
                },
                UiEvent::Flush,
            ],
            at,
        ),
        Step::Error => engine_batch_at(
            m,
            vec![
                UiEvent::MsgShow {
                    kind: "emsg".to_string(),
                    content: vec![(0, "E21: Cannot make changes".to_string())],
                    replace_last: false,
                },
                UiEvent::Flush,
            ],
            at,
        ),
        Step::Mode(mode) => engine_batch_at(
            m,
            vec![
                UiEvent::ModeChange {
                    mode: mode.to_string(),
                    mode_idx: 0,
                },
                UiEvent::Flush,
            ],
            at,
        ),
        Step::Click | Step::Paste => {
            let msg = match step {
                Step::Paste => Msg::Paste("xyz".to_string()),
                _ => click(1, 1),
            };
            let effects = update(m, msg);
            for effect in &effects {
                if let Effect::Rpc(call) = effect {
                    crate::native::speculate::fold_engine_call(
                        m,
                        call,
                        SpecStamp::new(Duration::ZERO),
                    );
                }
            }
            effects
        }
    }
}

/// The bound a hold `effects` armed, or `armed` where they armed none.
fn bound_armed(effects: &[Effect], armed: Option<u64>) -> Option<u64> {
    effects
        .iter()
        .rev()
        .find_map(|effect| match effect {
            Effect::ScheduleSubmitHold { generation, .. } => Some(*generation),
            _ => None,
        })
        .or(armed)
}

/// Whether input was held after each step and which keys reached nvim.
type Trace = Vec<(bool, Vec<String>)>;

/// The [`Trace`] of `steps`, then the same for each bound running out
/// while a hold stands. Each key goes to nvim at its own time, as
/// [`apply_stamped`] sends it, and every batch arrives 5 ms after the
/// latest key, past the round trips [`hold_model`] reads and before the
/// next key, apart from [`Step::Late`], which arrives 3 ms after it. nvim
/// answers each key with no mode change where `answer` is
/// set, and the key log forgets everything it read after each step where
/// `forget` is.
fn hold_trace(m: &mut Model, steps: &[Step], answer: bool, forget: bool) -> Trace {
    let mut armed = None;
    let mut at = 0;
    let mut trace = Vec::new();
    for step in steps {
        let mut effects = match step {
            Step::Key(_, gap) => {
                at += gap;
                apply_stamped(m, *step, at)
            }
            Step::Answer | Step::Echo | Step::Error | Step::Mode(_) => apply_step(m, *step, at + 5),
            Step::Late => apply_step(m, *step, at + 3),
            Step::Click | Step::Paste => apply_step(m, *step, at),
        };
        if answer && matches!(step, Step::Key(..)) {
            effects.extend(apply_step(m, Step::Answer, at + 5));
        }
        if forget {
            m.submit_hold.forget_log();
        }
        armed = bound_armed(&effects, armed);
        let sent = meta_inputs(&effects).into_iter().map(str::to_string);
        trace.push((m.submit_hold.is_holding(), sent.collect()));
    }
    while let Some(generation) = armed.filter(|_| m.submit_hold.is_holding()) {
        let effects = update(m, Msg::SubmitHoldExpired { generation });
        armed = bound_armed(&effects, None);
        let sent = meta_inputs(&effects).into_iter().map(str::to_string);
        trace.push((m.submit_hold.is_holding(), sent.collect()));
    }
    trace
}

/// A model with `<Space>ff` and `<Space>e` claimed, the user's mappings
/// read where `user` is set and the key log open where `log` is.
fn hold_model(user: bool, log: bool) -> Model {
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &[("picker", "<Space>ff"), ("tree", "<Space>e")]);
    round_trips(&mut m, 4, 5);
    if user {
        user_mappings(
            &mut m,
            &[
                "<Space>c",
                "<Space>coy",
                "<Space>f",
                "<Space>fg",
                "gd",
                "grn",
                "s",
            ],
            Some(Duration::from_millis(300)),
        );
    }
    if log {
        let _ = update(&mut m, feature_invoke("keys", "log"));
    }
    m
}

/// The hold decides alone. With the same mappings read, every sequence of
/// [`hold_population`], answered or not, holds, releases and forwards the
/// same keys with the key log open and reading as with the log closed and
/// forgetting all it read after every step.
#[test]
fn the_hold_decides_the_same_with_or_without_the_key_log() {
    let leave = |step: &Step| matches!(step, Step::Key("i" | "o" | "c" | "v" | ":", _));
    let mut held_after_leave = 0;
    for steps in &hold_population() {
        for answer in [false, true] {
            let with = hold_trace(&mut hold_model(true, true), steps, answer, false);
            let without = hold_trace(&mut hold_model(true, false), steps, answer, true);
            assert_eq!(with, without, "answer {answer}: {steps:?}");
            let first_leave = steps.iter().position(leave);
            held_after_leave += usize::from(
                first_leave.is_some_and(|at| with.iter().skip(at).any(|(held, _)| *held)),
            );
        }
    }
    assert!(held_after_leave > 0, "no sequence with a leave key holds");
}

/// The user's own mappings only ever add a hold. Across
/// [`hold_population`], answered or not, every step held with no mappings
/// read is held with them, and the same keys reach nvim in the same order.
/// `g r`, echoed by nvim, then view's key adds one: with the user's `grn`
/// read, `r` may begin that mapping and the key after it may be a command.
#[test]
fn the_users_mappings_only_ever_add_a_hold() {
    let mut added = 0;
    let mut population = hold_population();
    population.push(vec![k("g"), k("r"), Step::Echo, k(" "), k("f"), k("f")]);
    for steps in &population {
        for answer in [false, true] {
            let with = hold_trace(&mut hold_model(true, false), steps, answer, false);
            let without = hold_trace(&mut hold_model(false, false), steps, answer, false);
            for (at, (mapped, bare)) in with.iter().zip(&without).take(steps.len()).enumerate() {
                assert!(mapped.0 || !bare.0, "step {at}, answer {answer}: {steps:?}");
                added += usize::from(mapped.0 && !bare.0);
            }
            let sent = |trace: &[(bool, Vec<String>)]| {
                trace.iter().flat_map(|t| t.1.clone()).collect::<Vec<_>>()
            };
            assert_eq!(sent(&with), sent(&without), "answer {answer}: {steps:?}");
        }
    }
    assert!(added > 0, "no key a user mapping may begin added a hold");
}

/// Silence from nvim never removes a hold: across [`hold_population`],
/// with the user's mappings read or not and errors included, every step
/// held where nvim answers each key is held where it answers none, and the
/// same keys reach it in the same order.
#[test]
fn silence_from_nvim_never_removes_a_hold() {
    let flat =
        |trace: &[(bool, Vec<String>)]| trace.iter().flat_map(|t| t.1.clone()).collect::<Vec<_>>();
    for steps in &hold_population() {
        for user in [false, true] {
            let answered = hold_trace(&mut hold_model(user, false), steps, true, false);
            let silent = hold_trace(&mut hold_model(user, false), steps, false, false);
            let case = format!("user {user}: {steps:?}");
            let pairs = answered.iter().zip(&silent).take(steps.len());
            for (at, (answered, silent)) in pairs.enumerate() {
                assert!(silent.0 || !answered.0, "step {at}, {case}");
            }
            assert_eq!(flat(&answered), flat(&silent), "{case}");
        }
    }
}

/// An answer arriving behind a later key, sooner than a round trip after
/// it, never removes a hold: across every sequence of [`hold_population`]
/// carrying a [`Step::Late`], answered or not and with the user's mappings
/// read or not, every step held without that answer is held with it, and
/// the same keys reach nvim in the same order.
#[test]
fn a_late_answer_never_removes_a_hold() {
    let flat =
        |trace: &[(bool, Vec<String>)]| trace.iter().flat_map(|t| t.1.clone()).collect::<Vec<_>>();
    let mut checked = 0;
    for steps in hold_population() {
        if !steps.iter().any(|step| matches!(step, Step::Late)) {
            continue;
        }
        let kept: Vec<Step> = steps
            .iter()
            .copied()
            .filter(|step| !matches!(step, Step::Late))
            .collect();
        for (answer, user) in [(false, false), (false, true), (true, false), (true, true)] {
            let late = hold_trace(&mut hold_model(user, false), &steps, answer, false);
            let without = hold_trace(&mut hold_model(user, false), &kept, answer, false);
            let case = format!("answer {answer}, user {user}: {steps:?}");
            let late_held = late
                .iter()
                .zip(&steps)
                .filter(|(_, step)| !matches!(step, Step::Late))
                .map(|(t, _)| t.0);
            for (at, (late, without)) in late_held.zip(&without).enumerate() {
                assert!(late || !without.0, "step {at}, {case}");
            }
            assert_eq!(flat(&late), flat(&without), "{case}");
            checked += 1;
        }
    }
    assert!(checked > 0, "no sequence carries a late answer");
}

/// An error from nvim only ever adds a hold: across [`hold_population`],
/// answered or not, with an error inserted at any position, every step held
/// without it is held with it, no key reaches nvim sooner, and the same
/// keys reach it in the same order.
#[test]
fn an_error_from_nvim_never_removes_a_hold() {
    let sent_by = |trace: &[(bool, Vec<String>)], at: usize| -> usize {
        trace.iter().take(at).map(|t| t.1.len()).sum()
    };
    let flat =
        |trace: &[(bool, Vec<String>)]| trace.iter().flat_map(|t| t.1.clone()).collect::<Vec<_>>();
    for steps in &hold_population() {
        for answer in [false, true] {
            let without = hold_trace(&mut hold_model(true, false), steps, answer, false);
            for error_at in 0..=steps.len() {
                let mut erred = steps.clone();
                erred.insert(error_at, Step::Error);
                let with = hold_trace(&mut hold_model(true, false), &erred, answer, false);
                let case = format!("error at {error_at}, answer {answer}: {steps:?}");
                for at in 0..steps.len() {
                    let shifted = at + usize::from(at >= error_at);
                    assert!(with[shifted].0 || !without[at].0, "step {at}, {case}");
                    assert!(
                        sent_by(&with, shifted + 1) <= sent_by(&without, at + 1),
                        "step {at}, {case}"
                    );
                }
                assert_eq!(flat(&with), flat(&without), "{case}");
            }
        }
    }
}

/// Whether input was held after each step of every sequence of
/// [`hold_population`], with each of nvim answering every key or not and
/// the user's mappings read or not: one line of `0` and `1` per trace, in
/// population order.
fn hold_population_held() -> String {
    let mut lines = String::new();
    for steps in hold_population() {
        for (answer, user) in [(false, false), (false, true), (true, false), (true, true)] {
            let trace = hold_trace(&mut hold_model(user, false), &steps, answer, false);
            let typed: Vec<&str> = steps
                .iter()
                .filter_map(|step| match step {
                    Step::Key(key, _) => Some(*key),
                    _ => None,
                })
                .collect();
            let sent: Vec<&str> = trace
                .iter()
                .flat_map(|t| &t.1)
                .map(String::as_str)
                .collect();
            assert_eq!(sent, typed, "answer {answer}, user {user}: {steps:?}");
            lines.extend(
                trace
                    .iter()
                    .take(steps.len())
                    .map(|t| if t.0 { '1' } else { '0' }),
            );
            lines.push('\n');
        }
    }
    lines
}

/// How many steps `hold_population_held.txt` records as held.
const RECORDED_HELD: usize = 178_204;

/// The hold only ever holds more than it was recorded holding: every step
/// of [`hold_population`] held in `hold_population_held.txt` is held now,
/// and every key typed reaches nvim once, in the order it was typed.
/// `VIEW_RECORD_HOLD` names a file the current decisions are written to,
/// and the test then fails, so a re-record is never a pass. A re-record
/// holding less than the one before shows as a smaller [`RECORDED_HELD`].
#[test]
fn the_hold_only_ever_holds_more_than_recorded() {
    let now = hold_population_held();
    if let Some(path) = std::env::var_os("VIEW_RECORD_HOLD") {
        std::fs::write(&path, &now).unwrap();
        let held = now.matches('1').count();
        panic!("recorded {held} held steps to {path:?}: set RECORDED_HELD to it");
    }
    let recorded = include_str!("hold_population_held.txt");
    assert_eq!(recorded.matches('1').count(), RECORDED_HELD);
    assert!(now.matches('1').count() >= RECORDED_HELD);
    let population = hold_population();
    let traces = population
        .iter()
        .flat_map(|steps| std::iter::repeat_n(steps, 4));
    let lines = recorded.lines().zip(now.lines()).zip(traces).enumerate();
    let mut checked = 0;
    for (at, ((was, is), steps)) in lines {
        let (answer, user) = (at % 4 >= 2, at % 2 == 1);
        assert_eq!(
            was.len(),
            is.len(),
            "answer {answer}, user {user}: {steps:?}"
        );
        for (step, (w, i)) in was.chars().zip(is.chars()).enumerate() {
            assert!(
                w == '0' || i == '1',
                "step {step}, answer {answer}, user {user}: {steps:?}"
            );
        }
        checked += 1;
    }
    assert_eq!(checked, recorded.lines().count());
    assert_eq!(checked, now.lines().count());
}

/// An error answering a key sent before `f` leaves `f` waiting for its
/// argument, so the `i` after it is that argument and view's key after
/// it arms the hold on the query typed ahead.
#[test]
fn an_error_for_an_earlier_key_keeps_a_literal_keys_argument() {
    let steps = [
        k("n"),
        k("f"),
        Step::Error,
        k("i"),
        k(" "),
        k("f"),
        k("f"),
        k("m"),
        k("a"),
        k("i"),
        k("n"),
    ];
    let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
    assert!(trace[6].0, "the hold arms on view's key: {trace:?}");
    let early: Vec<_> = trace[7..steps.len()].iter().flat_map(|t| &t.1).collect();
    assert!(
        early.is_empty(),
        "keys of the query reached nvim: {trace:?}"
    );
}

/// An error answering a key sent before `di` leaves the `i` waiting for
/// the text object it names, so the `"` is that object and view's key
/// after it arms the hold on the query typed ahead.
#[test]
fn an_error_for_an_earlier_key_keeps_a_text_objects_argument() {
    let steps = [
        k("d"),
        k("i"),
        Step::Error,
        k("\""),
        k(" "),
        k("f"),
        k("f"),
        k("m"),
        k("a"),
        k("i"),
        k("n"),
    ];
    let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
    assert!(trace[6].0, "the hold arms on view's key: {trace:?}");
    let early: Vec<_> = trace[7..steps.len()].iter().flat_map(|t| &t.1).collect();
    assert!(
        early.is_empty(),
        "keys of the query reached nvim: {trace:?}"
    );
}

/// An `i` or `a` typed behind a key that enters insert mode is a command
/// of its own. The error refusing both waits for no argument, so view's
/// key after it arms the hold on the query typed ahead.
#[test]
fn an_error_after_a_refused_insert_key_leaves_no_argument_owed() {
    for (insert, then) in [("o", "i"), ("A", "i"), ("o", "a")] {
        let steps = [
            k(insert),
            k(then),
            Step::Error,
            k(" "),
            k("f"),
            k("f"),
            k("m"),
            k("a"),
            k("i"),
            k("n"),
        ];
        let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
        assert!(trace[5].0, "{insert}{then}: the hold arms: {trace:?}");
        let early: Vec<_> = trace[6..steps.len()].iter().flat_map(|t| &t.1).collect();
        assert!(early.is_empty(), "{insert}{then}: query sent: {trace:?}");
    }
}

/// An `i` typed behind an operator nvim has answered, a count after it
/// included, still names a text object, so an error answering no key
/// leaves the `"` its argument and view's key after it arms the hold.
#[test]
fn an_error_after_an_answered_operator_keeps_the_text_object() {
    for operator in [&[k("d")][..], &[k("y"), k("2")]] {
        let mut steps = operator.to_vec();
        steps.extend([
            Step::Answer,
            k("i"),
            Step::Error,
            k("\""),
            k(" "),
            k("f"),
            k("f"),
            k("m"),
            k("a"),
            k("i"),
            k("n"),
        ]);
        let armed = steps.len() - 5;
        let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
        assert!(trace[armed].0, "{operator:?}: the hold arms: {trace:?}");
        let early: Vec<_> = trace[armed + 1..steps.len()]
            .iter()
            .flat_map(|t| &t.1)
            .collect();
        assert!(early.is_empty(), "{operator:?}: query sent: {trace:?}");
    }
}

/// The user's mappings in [`hold_model`] with operators of their own
/// beside them, the way a surround or comment plugin maps them.
const OPERATOR_MAPPINGS: [&str; 11] = [
    "<Space>c",
    "<Space>coy",
    "<Space>f",
    "<Space>fg",
    "gd",
    "s",
    "ds",
    "cs",
    "ys",
    "gc",
    "gcc",
];

/// The keys before an error nvim answered, and the user's mappings read
/// where the keys need them, each followed by view's key and a query.
/// Two type a jump after the error, every key of it answered. Three close
/// a text object or name a macro after the error, and nvim then reports a
/// mode while the key closing it owes its argument. In the next, the error
/// answers a key before `"`, which still owes its register when the mode
/// report comes. In the last, the reports answer keys sent before the
/// error, and the `i` they leave behind still names a text object. In the
/// two after it, nvim answers while a key still owes its argument: `"`
/// with a paste waiting behind it, and the `r` of `gr` that begins the
/// user's `grn` and falls back to a replace.
fn errored_prefixes() -> [(Vec<Step>, &'static [&'static str]); 17] {
    let answered = |keys: &[&'static str]| {
        let mut steps: Vec<Step> = keys.iter().map(|key| k(key)).collect();
        steps.extend([Step::Answer, k("i"), Step::Error]);
        steps
    };
    let quoted = |keys: &[&'static str]| {
        let mut steps = answered(keys);
        steps.push(k("\""));
        steps
    };
    let jumped = |mut steps: Vec<Step>| {
        steps.extend([k("f"), Step::Answer, k("m"), Step::Answer]);
        steps
    };
    [
        (answered(&["y", "y"]), &[]),
        (answered(&["d", "d"]), &[]),
        (answered(&[">", ">"]), &[]),
        (answered(&["v", "v"]), &[]),
        (vec![k("g"), k("n"), Step::Error, k("i"), Step::Error], &[]),
        (answered(&["g", "h"]), &[]),
        (quoted(&["d"]), &OPERATOR_MAPPINGS),
        (quoted(&["z", "y"]), &[]),
        (jumped(answered(&["y", "y"])), &[]),
        (
            jumped(vec![
                k("d"),
                Step::Answer,
                k("i"),
                Step::Error,
                k("\""),
                Step::Answer,
            ]),
            &OPERATOR_MAPPINGS,
        ),
        (
            vec![
                k("n"),
                k("d"),
                k("i"),
                Step::Error,
                k("\""),
                Step::Mode("normal"),
            ],
            &[],
        ),
        (
            vec![
                k("y"),
                k("2"),
                k("i"),
                Step::Error,
                k("\""),
                Step::Mode("normal"),
            ],
            &[],
        ),
        (
            vec![
                k("n"),
                k("@"),
                Step::Error,
                k("a"),
                Step::Mode("insert"),
                Step::Mode("normal"),
            ],
            &[],
        ),
        (
            vec![k("n"), k("\""), Step::Error, Step::Mode("normal"), k("d")],
            &[],
        ),
        (
            vec![
                k("n"),
                k("v"),
                k("<Esc>"),
                k("d"),
                k("i"),
                Step::Error,
                Step::Mode("visual"),
                Step::Mode("normal"),
                k("\""),
            ],
            &[],
        ),
        (
            vec![
                k("n"),
                Step::Error,
                k("\""),
                Step::Paste,
                Step::Answer,
                k("f"),
            ],
            &[],
        ),
        (
            vec![k("n"), Step::Error, k("g"), k("r"), Step::Answer, k("\"")],
            &[],
        ),
    ]
}

/// A model with `<Space>ff` and `<Space>e` claimed and `mappings` read as
/// the user's, or [`hold_model`]'s own where `mappings` is empty.
fn mapped_hold_model(mappings: &[&str], log: bool) -> Model {
    let mut m = hold_model(true, log);
    if !mappings.is_empty() {
        user_mappings(&mut m, mappings, Some(Duration::from_millis(300)));
    }
    m
}

/// After an error from nvim, view's key typed behind any keys arms the
/// hold, and no key of the query reaches nvim before it releases.
#[test]
fn an_error_from_nvim_arms_the_hold_on_views_key_whatever_came_before() {
    let mut missed = Vec::new();
    for (prefix, mappings) in errored_prefixes() {
        let mut steps = prefix.clone();
        steps.extend([" ", "f", "f", "m", "a", "i", "n"].map(k));
        let armed = steps.len() - 5;
        let trace = hold_trace(
            &mut mapped_hold_model(mappings, false),
            &steps,
            false,
            false,
        );
        let early = trace[armed + 1..steps.len()]
            .iter()
            .any(|t| !t.1.is_empty());
        if !trace[armed].0 || early {
            missed.push(format!("{prefix:?}: {trace:?}"));
        }
    }
    assert!(missed.is_empty(), "{missed:#?}");
}

/// With no error from nvim, a paste waits for the key before it that owes
/// an argument, and the `r` of `gr` that begins the user's `grn` falls back
/// to a replace still owed. View's key typed behind either arms the hold,
/// and no key of the query reaches nvim before it releases.
#[test]
fn a_paste_or_a_mapping_prefix_before_views_key_arms_the_hold() {
    let prefixes = [
        vec![k("\""), Step::Paste, Step::Answer, k("f")],
        vec![k("g"), k("r"), Step::Answer, k("\"")],
    ];
    for prefix in prefixes {
        let mut steps = prefix.clone();
        steps.extend([" ", "f", "f", "m", "a", "i", "n"].map(k));
        let armed = steps.len() - 5;
        let trace = hold_trace(&mut hold_model(true, false), &steps, false, false);
        assert!(trace[armed].0, "{prefix:?}: the hold arms: {trace:?}");
        let early: Vec<_> = trace[armed + 1..steps.len()]
            .iter()
            .flat_map(|t| &t.1)
            .collect();
        assert!(early.is_empty(), "{prefix:?}: query sent: {trace:?}");
    }
}

/// A click reaches nvim as the argument of the key before it that owes
/// one, so the `f` after it waits for view's first key as its target and
/// nvim runs no mapping on it, each key answered over a local link.
#[test]
fn a_click_after_a_key_owing_an_argument_is_that_argument() {
    let mut steps = vec![k("\""), Step::Click, Step::Answer];
    steps.extend(ANSWERED_JUMP);
    let trace = hold_trace(&mut hold_model(true, false), &steps, false, false);
    assert!(trace.iter().all(|t| !t.0), "{trace:?}");
}

/// nvim waits for the rest of a mapping through a paste, so `g r`, a paste
/// and `n` run the user's `grn` and the key log shows it. A click ends the
/// wait, and the same keys around it run nothing.
#[test]
fn a_paste_leaves_a_mapping_prefix_waiting_and_a_click_ends_it() {
    for (between, rows) in [(Step::Paste, &["grn"][..]), (Step::Click, &[][..])] {
        let mut m = hold_model(true, false);
        for (at, step) in [k("g"), k("r"), between, k("n")].into_iter().enumerate() {
            let _ = apply_step(&mut m, step, at as u64 * 10);
        }
        assert_eq!(user_rows(&m), rows, "{between:?}");
    }
}

/// The doubt a key read inside one of the user's mappings raises lives as
/// one an error raises. View's key after `g r`, an answer and `j` arms the
/// hold, which releases when the picker opens and hands it the query with
/// no bound run out. The answer to `j`, which owes nothing, ends the doubt,
/// and view's key typed as `f`'s argument after it over a local link arms
/// nothing.
#[test]
fn a_doubt_a_mapping_prefix_raises_ends_as_one_an_error_raises() {
    let prefix = [k("g"), k("r"), Step::Answer, k("j")];
    let mut m = hold_model(true, false);
    let mut sent = Vec::new();
    for (at, step) in prefix
        .into_iter()
        .chain([" ", "f", "f", "m", "a", "i", "n"].map(k))
        .enumerate()
    {
        let effects = apply_step(&mut m, step, at as u64 * 10);
        sent.extend(meta_inputs(&effects).into_iter().map(str::to_string));
    }
    assert!(m.submit_hold.is_holding(), "{sent:?}");
    assert_eq!(sent, ["g", "r", "j", " ", "f", "f"]);
    let released = update(&mut m, feature_invoke("picker", "files"));
    assert!(!m.submit_hold.is_holding());
    assert!(meta_inputs(&released).is_empty(), "{released:?}");
    let query = m.picker_mut().map(|picker| picker.query().to_string());
    assert_eq!(query.as_deref(), Some("main"));

    let mut steps = prefix.to_vec();
    steps.push(Step::Answer);
    steps.extend(ANSWERED_JUMP);
    let trace = hold_trace(&mut hold_model(true, false), &steps, false, false);
    assert!(trace.iter().all(|t| !t.0), "{trace:?}");
}

/// Applies `step` at `at` milliseconds as the host does: a key arrives at
/// the stamp `at` before it is folded, every call it sends nvim is folded
/// with that stamp, and an answer is a batch stamped `at`, so the hold
/// reads a round trip off the two stamps.
fn apply_stamped(m: &mut Model, step: Step, at: u64) -> Vec<Effect> {
    let stamp = SpecStamp::new(Duration::from_millis(at));
    if let Step::Key(..) = step {
        crate::native::speculate::fold_key_arrival(m, stamp);
    }
    let effects = apply_step(m, step, at);
    if let Step::Key(..) = step {
        for effect in &effects {
            if let Effect::Rpc(call) = effect {
                crate::native::speculate::fold_engine_call(m, call, stamp);
            }
        }
    }
    effects
}

/// The keys `steps` send nvim, each step applied by [`apply_stamped`] at
/// the milliseconds beside it.
fn sent_stamped(m: &mut Model, steps: &[(Step, u64)]) -> Vec<String> {
    let mut sent = Vec::new();
    for (step, at) in steps {
        let effects = apply_stamped(m, *step, *at);
        sent.extend(meta_inputs(&effects).into_iter().map(str::to_string));
    }
    sent
}

/// The doubt a key read inside one of the user's mappings raises is
/// answered only by a batch a round trip after the newest key sent since
/// it was raised, whatever an earlier doubt stamped. After a first doubt
/// from `g r j` ends, a second `g r j` answered sooner than that leaves the
/// doubt standing, and view's key behind `"`, typed 98 ms after `j`, arms
/// the hold, however promptly nvim answers the keys behind it. An answer a
/// round trip after the second `j` ends it, and the same keys arm nothing.
#[test]
fn a_doubt_a_mapping_prefix_raises_is_answered_a_round_trip_after_its_newest_key() {
    for (gap, quote, holds) in [(1, 1100, true), (40, 1043, false)] {
        let mut m = hold_model(true, false);
        round_trips(&mut m, 40, 40);
        let mut steps = vec![
            (k("g"), 0),
            (k("r"), 1),
            (k("j"), 2),
            (Step::Answer, 42),
            (k("g"), 1000),
            (k("r"), 1001),
            (k("j"), 1002),
            (Step::Answer, 1002 + gap),
            (k("\""), quote),
            (Step::Echo, quote + 50),
        ];
        let behind = ["\"", " ", "f", "f", "m", "a", "i", "n"];
        // each key of `<Space> f f` answered 50 ms after it, the rest at
        // speed
        let replies = [Step::Echo, Step::Echo, Step::Answer];
        let answered = behind[1..4].iter().zip(replies).zip((1200..).step_by(60));
        for ((key, reply), at) in answered {
            steps.extend([(k(key), at), (reply, at + 50)]);
        }
        steps.extend(behind[4..].iter().zip(1440..).map(|(key, at)| (k(key), at)));
        let sent = sent_stamped(&mut m, &steps);
        assert_eq!(m.submit_hold.is_holding(), holds, "{gap} ms: {sent:?}");
        let keys = if holds { &behind[..4] } else { &behind[..] };
        assert_eq!(sent[6..], *keys, "{gap} ms");
    }
}

/// A `:` typed behind a key read as the argument of the key before it
/// opens a command line, with no answer to either back yet: `gg`, `ff`,
/// `ma` and `"a` owe nothing once their second key is read. A `:View` line
/// typed next arms the hold on the query behind it.
#[test]
fn a_colon_behind_an_argument_that_is_itself_a_literal_key_opens_a_line() {
    const LINE: [&str; 19] = [
        ":", "V", "i", "e", "w", " ", "p", "i", "c", "k", "e", "r", " ", "f", "i", "l", "e", "s",
        "<CR>",
    ];
    for prefix in [["g", "g"], ["f", "f"], ["m", "a"], ["\"", "a"]] {
        let mut m = hold_model(false, false);
        let keys: Vec<&'static str> = prefix
            .into_iter()
            .chain(LINE)
            .chain(["m", "a", "i", "n"])
            .collect();
        let steps: Vec<(Step, u64)> = keys
            .iter()
            .copied()
            .zip(0..)
            .map(|(key, at)| (k(key), at))
            .collect();
        let sent = sent_stamped(&mut m, &steps);
        assert!(m.submit_hold.is_holding(), "{prefix:?}: {sent:?}");
        assert_eq!(sent, keys[..keys.len() - 4], "{prefix:?}");
    }
}

/// With no user mapping read, every builtin of three keys reads its third
/// key as its argument. `g ' [` jumps to a mark, so view's key typed next
/// arms the hold, and in `g ' <Space> f f`, typed over a local link, the
/// `<Space>` is the mark and nothing arms. The same holds for each of
/// [`OWES_AFTER`].
///
/// [`OWES_AFTER`]: crate::native::submit_hold::OWES_AFTER
#[test]
fn a_three_key_builtin_reads_its_third_key_as_its_argument() {
    for (first, second, _) in crate::native::submit_hold::OWES_AFTER {
        let mut steps: Vec<Step> = [first, second, "[", " ", "f", "f"].map(k).to_vec();
        steps.extend(["m", "a", "i", "n"].map(k));
        let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
        assert!(trace[5].0, "{first}{second}: the hold arms: {trace:?}");
        let early: Vec<_> = trace[6..steps.len()].iter().flat_map(|t| &t.1).collect();
        assert!(early.is_empty(), "{first}{second}: query sent: {trace:?}");

        let steps = [
            k(first),
            Step::Echo,
            k(second),
            Step::Echo,
            k(" "),
            Step::Answer,
            k("f"),
            Step::Echo,
            k("f"),
            Step::Answer,
            k("m"),
        ];
        let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
        assert!(trace.iter().all(|t| !t.0), "{first}{second}: {trace:?}");
    }
}

/// Whether input was held after each of `steps`, applied by
/// [`apply_stamped`] at the milliseconds beside each, in `mode`, with every
/// round trip read at `trip` milliseconds.
fn held_stamped(mode: &str, trip: u64, steps: &[(Step, u64)]) -> Vec<bool> {
    let mut m = hold_model(false, false);
    m.engine.mode.current = mode.to_string();
    round_trips(&mut m, trip, trip);
    steps
        .iter()
        .map(|(step, at)| {
            let _ = apply_stamped(&mut m, *step, *at);
            m.submit_hold.is_holding()
        })
        .collect()
}

/// `keys` pressed `gap` milliseconds apart from `start`.
fn keys_from(keys: &[&'static str], start: u64, gap: u64) -> Vec<(Step, u64)> {
    keys.iter()
        .zip((start..).step_by(usize::try_from(gap).unwrap_or(1)))
        .map(|(key, at)| (k(key), at))
        .collect()
}

/// Over a 140 ms link, view's key typed before the error refusing `i`
/// came back arms the hold.
#[test]
fn a_view_key_sent_before_an_error_came_back_arms() {
    let mut steps = keys_from(&["i", " ", "f", "f"], 0, 10);
    steps.extend([(Step::Error, 140), (k("m"), 150)]);
    let held = held_stamped("normal", 140, &steps);
    assert_eq!(held, [false, false, false, true, true, true]);
}

/// View's key typed right behind an operator's motion, `dw<Space>ff`,
/// arms the hold while nvim has answered nothing.
#[test]
fn a_view_key_behind_an_operator_motion_arms() {
    let held = held_stamped("normal", 140, &keys_from(&["d", "w", " ", "f", "f"], 0, 10));
    assert_eq!(held, [false, false, false, false, true]);
}

/// `:w<CR>` with only the command line reported, then view's key: nvim
/// reads `<Space>ff` in normal mode and the hold arms.
#[test]
fn a_view_key_after_a_submitted_line_arms() {
    let mut steps = keys_from(&[":", "w"], 0, 80);
    steps.push((Step::Mode("cmdline_normal"), 150));
    steps.extend(keys_from(&["<CR>", " ", "f", "f"], 160, 80));
    let held = held_stamped("normal", 140, &steps);
    assert_eq!(held.last(), Some(&true), "{held:?}");
}

/// `<Esc>` typed in insert mode, then view's key before nvim reports
/// normal mode: the hold arms.
#[test]
fn a_view_key_after_leaving_insert_arms() {
    let held = held_stamped("insert", 140, &keys_from(&["<Esc>", " ", "f", "f"], 0, 10));
    assert_eq!(held, [false, false, false, true]);
}

/// `v<Esc>`, then `rx` read apart by nvim and view's key behind it: the
/// replace report arriving after the hold armed ends nothing, since it
/// can answer the keys of the hold's own run.
#[test]
fn a_replace_report_in_flight_ends_no_hold() {
    let mut steps = vec![(k("v"), 0), (k("<Esc>"), 0), (k("r"), 100), (k("x"), 120)];
    steps.extend([(Step::Mode("visual"), 140), (Step::Mode("normal"), 140)]);
    steps.extend(keys_from(&[" ", "f", "f"], 150, 10));
    steps.extend([(Step::Mode("replace"), 240), (k("m"), 250)]);
    let held = held_stamped("normal", 140, &steps);
    assert_eq!(held[8..], [true, true, true], "{held:?}");
}

/// `<Esc>` in insert mode, then `rx` and view's key before nvim reports
/// normal mode: the hold arms.
#[test]
fn a_replace_after_insert_arms() {
    let keys = ["<Esc>", "r", "x", " ", "f", "f"];
    let held = held_stamped("insert", 140, &keys_from(&keys, 0, 10));
    assert_eq!(held.last(), Some(&true), "{held:?}");
}

/// `gn` whose pattern matches nothing draws nothing, so view's key typed
/// any time after it arms the hold. Answered, nvim stays in normal mode
/// and view's key arms on the plain reading.
#[test]
fn a_view_key_after_an_unmatched_gn_arms() {
    for answer in [None, Some((Step::Answer, 160))] {
        let mut steps = keys_from(&["g", "n"], 0, 10);
        steps.extend(answer);
        steps.extend(keys_from(&[" ", "f", "f"], 500, 10));
        let held = held_stamped("normal", 140, &steps);
        assert_eq!(held.last(), Some(&true), "{answer:?}: {held:?}");
    }
}

/// A `gr` the user maps where view has not read the mapping: nvim runs it,
/// and its cursor move a round trip later says no key waits on an
/// argument, so view's key typed next arms the hold.
#[test]
fn a_view_key_after_an_unread_user_mapping_that_moved_the_cursor_arms() {
    let mut steps = keys_from(&["g", "r"], 0, 10);
    steps.push((Step::Answer, 200));
    steps.extend(keys_from(&[" ", "f", "f"], 500, 10));
    let held = held_stamped("normal", 140, &steps);
    assert_eq!(held.last(), Some(&true), "{held:?}");
}

/// Prose typed in insert mode over a slow link, `the end` with `<Space>e`
/// one of view's keys, arms nothing.
#[test]
fn typed_prose_never_arms() {
    let keys = ["t", "h", "e", " ", "e", "n", "d"];
    let held = held_stamped("insert", 140, &keys_from(&keys, 0, 10));
    assert!(held.iter().all(|held| !held), "{held:?}");
}

/// `A<Space>e` typed inside one round trip arms the hold, and the insert
/// report a round trip after the last key ends it.
#[test]
fn a_settled_mode_report_ends_a_false_hold() {
    let mut steps = keys_from(&["A", " ", "e"], 0, 10);
    steps.push((Step::Mode("insert"), 170));
    let held = held_stamped("normal", 140, &steps);
    assert_eq!(held, [false, false, true, false]);
}

/// On a local link `o` is answered before view's key is typed, so
/// `o<Space>e` is text and nothing arms.
#[test]
fn a_local_answered_key_settles() {
    let mut steps = vec![(k("o"), 0), (Step::Mode("insert"), 2)];
    steps.extend(keys_from(&[" ", "e"], 50, 10));
    let held = held_stamped("normal", 1, &steps);
    assert!(held.iter().all(|held| !held), "{held:?}");
}

/// Prose typed 30 ms apart over a 140 ms link, each key answered a round
/// trip after it, leaves the round trip read at 140 ms: every batch then
/// answers a key older than the newest. `<Esc>` and view's key 50 ms behind
/// it arm the hold.
#[test]
fn a_burst_of_typing_on_a_slow_link_keeps_the_round_trip() {
    let prose = ["t", "h", "e", " ", "q", "u", "i", "c", "k", " ", "f", "o"];
    let mut steps = keys_from(&prose, 0, 30);
    steps.extend(
        (140..)
            .step_by(30)
            .take(prose.len())
            .map(|at| (Step::Answer, at)),
    );
    steps.extend([
        (k("<Esc>"), 360),
        (k(" "), 410),
        (k("f"), 420),
        (k("f"), 430),
    ]);
    steps.sort_by_key(|(_, at)| *at);
    let held = held_stamped("insert", 140, &steps);
    assert_eq!(held.last(), Some(&true), "{held:?}");
}

/// Over a slow link, `x` and then `<Esc>` well inside one round trip in
/// insert mode: `x`'s answer lands after `<Esc>` went out, and view's key
/// typed over a round trip after `<Esc>` arms the hold, since no batch has
/// arrived a round trip after `<Esc>`.
#[test]
fn an_answer_to_the_key_before_the_newest_settles_nothing_on_a_later_key() {
    let steps = [
        (k("x"), 0),
        (k("<Esc>"), 30),
        (Step::Answer, 140),
        (k(" "), 175),
        (k("f"), 185),
        (Step::Mode("normal"), 195),
        (k("f"), 195),
    ];
    let held = held_stamped("insert", 140, &steps);
    assert_eq!(held.last(), Some(&true), "{held:?}");
}

/// On a local link, after one save whose answer was slow, `A<Space>e`
/// arms the hold on `<Space>e` and `lse` typed behind it: the hold ends on
/// the first key arriving once `A` is that round trip old, with nvim in
/// insert mode, and every key reaches nvim in the order it was typed.
#[test]
fn text_typed_after_a_slow_answer_on_a_local_link_waits_one_round_trip() {
    let mut m = hold_model(false, false);
    round_trips(&mut m, 300, 300);
    let steps = [
        (k("A"), 0),
        (Step::Mode("insert"), 1),
        (k(" "), 120),
        (k("e"), 200),
        (k("l"), 320),
        (k("s"), 330),
        (k("e"), 340),
    ];
    let mut held = Vec::new();
    let mut sent = Vec::new();
    for (step, at) in steps {
        let effects = apply_stamped(&mut m, step, at);
        sent.extend(meta_inputs(&effects).into_iter().map(str::to_string));
        held.push(m.submit_hold.is_holding());
    }
    assert_eq!(held, [false, false, false, true, false, false, false]);
    assert_eq!(sent, ["A", " ", "e", "l", "s", "e"]);
}

/// On a command line, `noh<CR>`, view's key and a query typed at once,
/// then an answer to a key before `<CR>` that reports no mode: the mode
/// view last read is the command line `<CR>` leaves, so the query waits
/// for view's invocation.
#[test]
fn an_answer_behind_a_key_that_leaves_the_command_line_releases_nothing() {
    let mut m = hold_model(false, false);
    let mut steps = vec![(k(":"), 0), (Step::Mode("cmdline_normal"), 1)];
    steps.extend(["n", "o", "h", "<CR>", " ", "f", "f"].map(|key| (k(key), 100)));
    steps.extend([(Step::Answer, 110), (k("m"), 120)]);
    let mut sent = Vec::new();
    for (step, at) in steps {
        let effects = apply_stamped(&mut m, step, at);
        sent.extend(meta_inputs(&effects).into_iter().map(str::to_string));
    }
    assert!(m.submit_hold.is_holding());
    assert_eq!(sent, [":", "n", "o", "h", "<CR>", " ", "f", "f"]);
}

/// In visual mode, `y` and then view's key arms the hold: nvim reads
/// `<Space>ff` in normal mode once the yank ends visual mode.
#[test]
fn a_view_key_after_visual_yank_arms() {
    let held = held_stamped("visual", 140, &keys_from(&["y", " ", "f", "f"], 0, 10));
    assert_eq!(held.last(), Some(&true), "{held:?}");
}

/// `r` reports replace mode once nvim reads it, and `gr` once the key
/// after it ends the wait for a longer mapping. That report may come after
/// view's key typed behind `rx` or `grx` armed the hold. It ends no hold,
/// and the query reaches the picker when it opens.
#[test]
fn a_replace_report_behind_views_key_ends_no_hold() {
    for prefix in [&["r", "x"][..], &["g", "r", "x"]] {
        let mut m = hold_model(false, false);
        let mut steps: Vec<Step> = prefix.iter().copied().map(k).collect();
        steps.extend([" ", "f", "f"].map(k));
        steps.extend([Step::Mode("replace"), k("m"), k("a")]);
        steps.extend([Step::Mode("normal"), k("i"), k("n")]);
        let mut sent = Vec::new();
        for (step, at) in steps.into_iter().zip(0..) {
            let effects = apply_step(&mut m, step, at * 10);
            sent.extend(meta_inputs(&effects).into_iter().map(str::to_string));
        }
        assert!(m.submit_hold.is_holding(), "{prefix:?}: {sent:?}");
        assert_eq!(sent[prefix.len()..], [" ", "f", "f"], "{prefix:?}");
        let released = update(&mut m, feature_invoke("picker", "files"));
        assert!(meta_inputs(&released).is_empty(), "{released:?}");
        let query = m.picker_mut().map(|picker| picker.query().to_string());
        assert_eq!(query.as_deref(), Some("main"), "{prefix:?}");
    }
}

/// A click ends the mapping nvim waits on, so `<Space>`, a click and
/// `f f` run no mapping, with the user's mappings read or not, and
/// nothing arms.
#[test]
fn a_click_ends_the_mapping_views_first_key_began() {
    let steps = [k(" "), Step::Click, k("f"), k("f"), k("m")];
    for user in [false, true] {
        let trace = hold_trace(&mut hold_model(user, false), &steps, false, false);
        assert!(trace.iter().all(|t| !t.0), "user {user}: {trace:?}");
    }
}

/// The doubt an error raises ends on an answer to a key typed after the
/// error, a mode report included, once no argument is owed. After it,
/// view's key typed as `f`'s argument over a local link arms nothing.
#[test]
fn the_doubt_an_error_raises_ends_on_a_fact_from_nvim() {
    let jump = [" ", "f", "f", "m"].map(k);
    for settled in [&[k("j"), Step::Mode("normal")][..], &[k("j"), Step::Answer]] {
        let mut steps = vec![k("i"), Step::Error];
        steps.extend_from_slice(settled);
        steps.extend(ANSWERED_JUMP);
        let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
        assert!(trace.iter().all(|t| !t.0), "{settled:?}: {trace:?}");
    }
    let steps = [
        k("i"),
        Step::Error,
        k("f"),
        Step::Answer,
        jump[0],
        jump[1],
        jump[2],
    ];
    let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
    assert!(trace[6].0, "f's argument is still owed: {trace:?}");
}

/// A doubt a mode report left standing, `"` owing its register, still
/// ends on a fact from nvim once nothing is owed: the answer to a later
/// plain key or a mode report after it. Until then `j` is the register,
/// and view's key typed as `f`'s argument arms the hold, however promptly
/// nvim answers the keys around it.
#[test]
fn a_doubt_left_owing_ends_once_a_later_key_owes_nothing() {
    let owing = [
        k("n"),
        k("d"),
        k("i"),
        Step::Error,
        k("\""),
        Step::Mode("normal"),
    ];
    let probe = ANSWERED_JUMP;
    for (after, holds) in [
        (&[k("j"), Step::Mode("normal")][..], true),
        (&[k("j"), k("j"), Step::Answer], false),
        (&[k("j"), k("j"), Step::Mode("normal")], false),
    ] {
        let mut steps = owing.to_vec();
        steps.extend_from_slice(after);
        steps.extend(probe);
        let trace = hold_trace(&mut hold_model(false, false), &steps, false, false);
        let held = trace.iter().any(|t| t.0);
        assert_eq!(held, holds, "{after:?}: {trace:?}");
    }
}

/// A mode report and an error in one batch, the report first, leave the
/// doubt standing: the report answered a key before the refused one.
#[test]
fn a_mode_report_ahead_of_an_error_in_one_batch_keeps_the_doubt() {
    let mut m = hold_model(false, false);
    let mut sent = Vec::new();
    for key in ["y", "y", "i"] {
        sent.extend(
            meta_inputs(&update(&mut m, self::key(key)))
                .into_iter()
                .map(str::to_string),
        );
    }
    let _ = engine_batch(
        &mut m,
        vec![
            UiEvent::ModeChange {
                mode: "normal".to_string(),
                mode_idx: 0,
            },
            UiEvent::MsgShow {
                kind: "emsg".to_string(),
                content: vec![(0, "E21: Cannot make changes".to_string())],
                replace_last: false,
            },
            UiEvent::Flush,
        ],
    );
    for key in [" ", "f", "f", "m", "a", "i", "n"] {
        sent.extend(
            meta_inputs(&update(&mut m, self::key(key)))
                .into_iter()
                .map(str::to_string),
        );
    }
    assert!(m.submit_hold.is_holding(), "{sent:?}");
    assert_eq!(sent, ["y", "y", "i", " ", "f", "f"]);
}

/// A mode report with no key sent since the error leaves the doubt
/// standing, in the error's own flush or a later one, and view's key typed
/// as `f`'s argument arms the hold. A mode report after a key sent since
/// the error ends it, and the same key arms nothing. nvim answers every
/// key after the error as it would over a local link.
#[test]
fn a_mode_report_ends_the_doubt_only_after_a_key_sent_since_the_error() {
    let jump_from = |start: u64| -> Vec<(Step, u64)> {
        ANSWERED_JUMP
            .into_iter()
            .zip((start..).step_by(5))
            .collect()
    };
    let error = UiEvent::MsgShow {
        kind: "emsg".to_string(),
        content: vec![(0, "E21: Cannot make changes".to_string())],
        replace_last: false,
    };
    let mode = UiEvent::ModeChange {
        mode: "normal".to_string(),
        mode_idx: 0,
    };
    let own = [vec![error.clone(), mode.clone(), UiEvent::Flush]];
    let later = [
        vec![error.clone(), UiEvent::Flush],
        vec![mode.clone(), UiEvent::Flush],
    ];
    for batches in [&own[..], &later] {
        let mut m = hold_model(false, false);
        let _ = apply_stamped(&mut m, k("i"), 0);
        for batch in batches {
            let _ = engine_batch_at(&mut m, batch.clone(), 5);
        }
        let _ = sent_stamped(&mut m, &jump_from(10));
        assert!(m.submit_hold.is_holding(), "{batches:?}");
    }
    let mut m = hold_model(false, false);
    let _ = apply_stamped(&mut m, k("i"), 0);
    let _ = engine_batch_at(&mut m, vec![error, UiEvent::Flush], 5);
    let _ = apply_stamped(&mut m, k("j"), 10);
    let _ = engine_batch_at(&mut m, vec![mode, UiEvent::Flush], 15);
    let _ = sent_stamped(&mut m, &jump_from(20));
    assert!(!m.submit_hold.is_holding(), "j answered by a mode report");
}

/// The doubt ends only on an answer that can be one to a key typed after
/// the error: a batch arriving sooner after that key than the shortest
/// round trip view has read answers a key in flight before it, and leaves
/// the doubt standing.
#[test]
fn an_answer_to_a_key_sent_before_the_error_keeps_the_doubt() {
    fn send(m: &mut Model, key: &str, at: Duration) {
        let _ = update(m, self::key(key));
        let input = RpcCall::Input {
            notation: key.to_string(),
        };
        crate::native::speculate::fold_engine_call(m, &input, SpecStamp::new(at));
    }
    fn batch(m: &mut Model, events: Vec<UiEvent>, at: Duration) {
        let _ = crate::native::speculate::fold_redraw(m, &events, SpecStamp::new(at));
        let _ = update(m, Msg::Redraw(events));
    }
    let trip = Duration::from_millis(40);
    for (after, holds) in [(trip / 40, true), (trip * 2, false)] {
        let mut m = hold_model(false, false);
        round_trips(&mut m, 40, 40);
        let error = UiEvent::MsgShow {
            kind: "emsg".to_string(),
            content: vec![(0, "E21: Cannot make changes".to_string())],
            replace_last: false,
        };
        send(&mut m, "i", Duration::ZERO);
        batch(&mut m, vec![error, UiEvent::Flush], trip);
        send(&mut m, "j", trip * 2);
        let grid = m.engine.grids().cursor_local().0 .0;
        let answer = UiEvent::GridCursorGoto {
            grid,
            row: 0,
            col: 0,
        };
        let flushed = |event: &UiEvent| vec![event.clone(), UiEvent::Flush];
        batch(&mut m, flushed(&answer), trip * 2 + after);
        // each key answered past the slowest round trip read so far
        let echo = UiEvent::MsgShowcmd {
            content: Vec::new(),
        };
        let tail = [("f", &echo), (" ", &answer), ("f", &echo), ("f", &answer)];
        for ((key, reply), sent) in tail.into_iter().zip((10..).step_by(8)) {
            send(&mut m, key, trip * sent);
            batch(&mut m, flushed(reply), trip * (sent + 4));
        }
        assert_eq!(m.submit_hold.is_holding(), holds, "{after:?} after j");
    }
}

/// The doubt covers every key until nothing is owed, so the keys after an
/// error are never read from a guess at what the error left owed. After
/// `d i`, `f` owes, `m` is its argument and `t` owes again, so view's key
/// is `t`'s argument and arms the hold only because the doubt still
/// stands. Every key is answered.
#[test]
fn keys_after_an_error_stay_in_doubt_until_nothing_is_owed() {
    let mut steps = vec![k("d"), k("i"), Step::Error, k("f"), k("m"), k("t")];
    steps.extend([" ", "f", "f", "m", "a", "i", "n"].map(k));
    let armed = steps.len() - 5;
    let trace = hold_trace(&mut hold_model(false, false), &steps, true, false);
    assert!(trace[armed].0, "the hold arms: {trace:?}");
}

/// A hold armed only because an error put view's reading in doubt, where
/// no picker opens, releases within the bound and hands every held key to
/// nvim in the order it was typed.
#[test]
fn a_hold_armed_in_doubt_releases_within_its_bound_in_order() {
    let mut m = hold_model(false, false);
    let mut armed = None;
    let mut sent = Vec::new();
    let steps = [k("y"), k("y"), Step::Answer, k("i"), Step::Error];
    for (at, step) in steps
        .into_iter()
        .chain([" ", "f", "f", "m", "a", "i", "n"].map(k))
        .enumerate()
    {
        let effects = apply_step(&mut m, step, at as u64 * 10);
        sent.extend(meta_inputs(&effects).into_iter().map(str::to_string));
        armed = armed.or_else(|| {
            effects.iter().find_map(|effect| match effect {
                Effect::ScheduleSubmitHold { after, generation } => Some((*after, *generation)),
                _ => None,
            })
        });
    }
    let (after, generation) = armed.expect("the doubt armed the hold");
    assert!(
        (Duration::from_millis(250)..=Duration::from_secs(1)).contains(&after),
        "{after:?}"
    );
    assert_eq!(sent, ["y", "y", "i", " ", "f", "f"]);
    let effects = update(&mut m, Msg::SubmitHoldExpired { generation });
    assert!(!m.submit_hold.is_holding());
    assert_eq!(meta_inputs(&effects), ["m", "a", "i", "n"]);
}

/// The hold's decisions for a few sequences, written out, with the user's
/// mappings read and the key log open: each entry is whether input was
/// held after the step and the keys that reached nvim, the last entry the
/// bound running out where a hold still stands.
#[test]
fn the_hold_decides_what_it_was_recorded_deciding() {
    fn row(held: bool, sent: &[&str]) -> (bool, Vec<String>) {
        (held, sent.iter().map(|key| (*key).to_string()).collect())
    }
    let typed = |keys: &[&str]| -> Trace { keys.iter().map(|key| row(false, &[key])).collect() };
    let query = ["m", "a", "i", "n"];
    let errored = |before: &[&'static str], after: &[&'static str]| -> (Vec<Step>, Trace) {
        let mut steps: Vec<Step> = before.iter().map(|key| k(key)).collect();
        steps.push(Step::Error);
        steps.extend(after.iter().chain(&["f"]).chain(&query).map(|key| k(key)));
        let mut rows = typed(before);
        rows.push(row(false, &[]));
        rows.extend(typed(after));
        rows.push(row(true, &["f"]));
        rows.extend([
            row(true, &[]),
            row(true, &[]),
            row(true, &[]),
            row(true, &[]),
        ]);
        rows.push(row(false, &query));
        (steps, rows)
    };
    let mut jump = vec![k("i"), Step::Error, k("j"), Step::Answer];
    jump.extend(ANSWERED_JUMP);
    let mut jumped = typed(&["i"]);
    jumped.extend([row(false, &[]), row(false, &["j"]), row(false, &[])]);
    for key in ["f", " ", "f", "f"] {
        jumped.extend([row(false, &[key]), row(false, &[])]);
    }
    jumped.push(row(false, &["m"]));
    // `zy` waits for its motion, which nvim reports, and `<Space>` is that
    // motion
    let after_yank = ["f", "f", "m", "a", "i", "n"];
    let mut yank = vec![k("z"), k("y"), Step::Mode("operator")];
    yank.extend([k(" "), Step::Mode("normal")]);
    yank.extend(after_yank.map(k));
    let mut yanked = typed(&["z", "y"]);
    yanked.extend([row(false, &[]), row(false, &[" "]), row(false, &[])]);
    yanked.extend(typed(&after_yank));
    let traced = [
        errored(&["o", "i"], &["f", "m", " ", "f"]),
        errored(&["d", "i"], &["f", "m", "t", " ", "f"]),
        (jump, jumped),
        (yank, yanked),
    ];
    for (steps, want) in traced {
        let trace = hold_trace(&mut hold_model(true, true), &steps, false, false);
        assert_eq!(trace, want, "{steps:?}");
    }
    let cases: [(&[Step], Trace); 11] = [
        (
            &[k(" "), k("f"), k("f"), k("m")],
            vec![
                row(false, &[" "]),
                row(false, &["f"]),
                row(true, &["f"]),
                row(true, &[]),
                row(false, &["m"]),
            ],
        ),
        (
            &[k("i"), Step::Mode("insert"), k(" "), k("e"), k("m")],
            vec![
                row(false, &["i"]),
                row(false, &[]),
                row(false, &[" "]),
                row(false, &["e"]),
                row(false, &["m"]),
            ],
        ),
        (
            &[k("o"), Step::Answer, k(" "), k("e"), k("m")],
            vec![
                row(false, &["o"]),
                row(false, &[]),
                row(false, &[" "]),
                row(true, &["e"]),
                row(true, &[]),
                row(false, &["m"]),
            ],
        ),
        (
            &[k("i"), Step::Error, k(" "), k("e"), k("m")],
            vec![
                row(false, &["i"]),
                row(false, &[]),
                row(false, &[" "]),
                row(true, &["e"]),
                row(true, &[]),
                row(false, &["m"]),
            ],
        ),
        (
            &[k(" "), k("c"), k(" "), k("e"), k("m")],
            vec![
                row(false, &[" "]),
                row(false, &["c"]),
                row(false, &[" "]),
                row(true, &["e"]),
                row(true, &[]),
                row(false, &["m"]),
            ],
        ),
        (
            &[k(" "), k("c"), k(" "), k("e"), k("m"), Step::Mode("insert")],
            vec![
                row(false, &[" "]),
                row(false, &["c"]),
                row(false, &[" "]),
                row(true, &["e"]),
                row(true, &[]),
                row(false, &["m"]),
            ],
        ),
        (
            &[k("f"), Step::Click, k(" "), k("e"), k("m")],
            vec![
                row(false, &["f"]),
                row(false, &[]),
                row(false, &[" "]),
                row(true, &["e"]),
                row(true, &[]),
                row(false, &["m"]),
            ],
        ),
        (
            &[
                k("n"),
                k("f"),
                Step::Error,
                k("i"),
                k(" "),
                k("f"),
                k("f"),
                k("m"),
                k("a"),
                k("i"),
                k("n"),
            ],
            vec![
                row(false, &["n"]),
                row(false, &["f"]),
                row(false, &[]),
                row(false, &["i"]),
                row(false, &[" "]),
                row(false, &["f"]),
                row(true, &["f"]),
                row(true, &[]),
                row(true, &[]),
                row(true, &[]),
                row(true, &[]),
                row(false, &["m", "a", "i", "n"]),
            ],
        ),
        (
            &[
                k("o"),
                k("i"),
                Step::Error,
                k(" "),
                k("f"),
                k("f"),
                k("m"),
                k("a"),
                k("i"),
                k("n"),
            ],
            vec![
                row(false, &["o"]),
                row(false, &["i"]),
                row(false, &[]),
                row(false, &[" "]),
                row(false, &["f"]),
                row(true, &["f"]),
                row(true, &[]),
                row(true, &[]),
                row(true, &[]),
                row(true, &[]),
                row(false, &["m", "a", "i", "n"]),
            ],
        ),
        (
            &[
                k("d"),
                Step::Answer,
                k("i"),
                Step::Error,
                k("\""),
                k(" "),
                k("f"),
                k("f"),
                k("m"),
                k("a"),
                k("i"),
                k("n"),
            ],
            vec![
                row(false, &["d"]),
                row(false, &[]),
                row(false, &["i"]),
                row(false, &[]),
                row(false, &["\""]),
                row(false, &[" "]),
                row(false, &["f"]),
                row(true, &["f"]),
                row(true, &[]),
                row(true, &[]),
                row(true, &[]),
                row(true, &[]),
                row(false, &["m", "a", "i", "n"]),
            ],
        ),
        (
            &[
                k("d"),
                k("i"),
                Step::Error,
                k("\""),
                k(" "),
                k("f"),
                k("f"),
                k("m"),
                k("a"),
                k("i"),
                k("n"),
            ],
            vec![
                row(false, &["d"]),
                row(false, &["i"]),
                row(false, &[]),
                row(false, &["\""]),
                row(false, &[" "]),
                row(false, &["f"]),
                row(true, &["f"]),
                row(true, &[]),
                row(true, &[]),
                row(true, &[]),
                row(true, &[]),
                row(false, &["m", "a", "i", "n"]),
            ],
        ),
    ];
    for (steps, want) in cases {
        let trace = hold_trace(&mut hold_model(true, true), steps, false, false);
        assert_eq!(trace, want, "{steps:?}");
    }
    // each errored prefix sends its own keys unheld, then view's key arms
    // and the query waits for the bound
    let tail = [
        row(false, &[" "]),
        row(false, &["f"]),
        row(true, &["f"]),
        row(true, &[]),
        row(true, &[]),
        row(true, &[]),
        row(true, &[]),
        row(false, &["m", "a", "i", "n"]),
    ];
    let answered = |keys: &[&str]| -> Trace {
        let mut rows: Trace = keys.iter().map(|key| row(false, &[key])).collect();
        rows.extend([row(false, &[]), row(false, &["i"]), row(false, &[])]);
        rows
    };
    let quoted = |keys: &[&str]| -> Trace {
        let mut rows = answered(keys);
        rows.push(row(false, &["\""]));
        rows
    };
    let jumped = |mut rows: Trace| -> Trace {
        rows.extend([
            row(false, &["f"]),
            row(false, &[]),
            row(false, &["m"]),
            row(false, &[]),
        ]);
        rows
    };
    let prefixes: [Trace; 10] = [
        answered(&["y", "y"]),
        answered(&["d", "d"]),
        answered(&[">", ">"]),
        answered(&["v", "v"]),
        vec![
            row(false, &["g"]),
            row(false, &["n"]),
            row(false, &[]),
            row(false, &["i"]),
            row(false, &[]),
        ],
        answered(&["g", "h"]),
        quoted(&["d"]),
        quoted(&["z", "y"]),
        jumped(answered(&["y", "y"])),
        jumped(vec![
            row(false, &["d"]),
            row(false, &[]),
            row(false, &["i"]),
            row(false, &[]),
            row(false, &["\""]),
            row(false, &[]),
        ]),
    ];
    for ((prefix, mappings), mut want) in errored_prefixes().into_iter().zip(prefixes) {
        let mut steps = prefix.clone();
        steps.extend([" ", "f", "f", "m", "a", "i", "n"].map(k));
        want.extend(tail.clone());
        let trace = hold_trace(&mut mapped_hold_model(mappings, true), &steps, false, false);
        assert_eq!(trace, want, "{prefix:?}");
    }
}

/// Every sequence of a unit, a gap, then one of view's keys with gaps
/// before its later keys, and then `main` typed ahead, and every pair of
/// units before view's key at speed. The units are view's keys and their
/// prefixes, the user's mappings and a prefix of one, operators, keys that
/// leave normal mode, answered or not, keys that take an argument, one of
/// them reported on, a text object named across a mode report, a click, a
/// paste behind a key owing its argument, the `gr` that begins the user's
/// `grn`, nvim's answers and mode reports, and an answer to an earlier key
/// arriving behind `<Esc>` typed inside the round trip; the gaps fall
/// below, at and past `'timeoutlen'`, a millisecond short of it and fifty
/// past it among them.
fn hold_population() -> Vec<Vec<Step>> {
    const UNITS: [&[Step]; 31] = [
        &[k(" "), k("f"), k("f")],
        &[k(" "), k("e")],
        &[k(" ")],
        &[k(" "), k("f")],
        &[k(" "), k("c")],
        &[k(" "), k("f"), k("g")],
        &[k("g"), k("d")],
        &[k("s")],
        &[k(" "), k("c"), k("o")],
        &[k("d")],
        &[k("c")],
        &[k("g"), k("c")],
        &[k("y"), k("2")],
        &[k("i")],
        &[k("o")],
        &[k(":")],
        &[k("v")],
        &[k("f")],
        &[k("j")],
        &[Step::Click],
        &[k("o"), Step::Answer],
        &[k("o"), Step::Error],
        &[k(" "), k("c"), Step::Answer],
        &[
            k("i"),
            Step::Mode("insert"),
            k("<Esc>"),
            Step::Mode("normal"),
        ],
        &[k("v"), Step::Mode("visual")],
        &[Step::Mode("normal")],
        &[k("\""), Step::Mode("normal")],
        &[k("d"), k("i"), Step::Mode("normal"), k("\"")],
        &[k("\""), Step::Paste],
        &[k("g"), k("r")],
        &[
            k("i"),
            Step::Mode("insert"),
            k("x"),
            Step::Key("<Esc>", 1),
            Step::Late,
        ],
    ];
    const VIEW: [&[&str]; 2] = [&[" ", "f", "f"], &[" ", "e"]];
    const GAPS: [u64; 7] = [10, 150, 299, 300, 301, 350, 1000];
    const MID_GAPS: [u64; 4] = [10, 290, 299, 350];
    // the units 10 ms apart key to key, then view's keys `gaps` apart,
    // then `main` at speed
    fn sequence(before: &[&[Step]], view: &[&'static str], gaps: &[u64]) -> Vec<Step> {
        let mut steps: Vec<Step> = before
            .iter()
            .flat_map(|unit| unit.iter().copied())
            .collect();
        steps.extend(view.iter().zip(gaps).map(|(key, gap)| Step::Key(key, *gap)));
        steps.extend(["m", "a", "i", "n"].map(k));
        steps
    }
    let mut sequences = Vec::new();
    for unit in UNITS {
        for gap in GAPS {
            for last in GAPS {
                sequences.push(sequence(&[unit], VIEW[1], &[gap, last]));
                for mid in MID_GAPS {
                    sequences.push(sequence(&[unit], VIEW[0], &[gap, mid, last]));
                }
            }
        }
        for view in VIEW {
            for second in UNITS {
                sequences.push(sequence(&[unit, second], view, &[10, 10, 10]));
            }
        }
    }
    sequences
}

/// A key that leaves normal mode and that nvim refused changes no mode,
/// so nvim reports none and answers it with its error alone. A key pressed
/// a round trip later is read in normal mode, and a mapping is logged. The
/// error answers the refused key, so view's key after it arms the hold.
#[test]
fn a_key_a_round_trip_after_a_swallowed_mode_key_is_matched() {
    let mut m = started_model();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let wait = Some(Duration::from_millis(1000));
    typed_at(&mut m, &["s"], wait, &[("o", 0)]);
    let _ = apply_step(&mut m, Step::Error, 0);
    typed_at(
        &mut m,
        &["s"],
        wait,
        &[("s", 500), (" ", 510), ("u", 520), ("f", 530)],
    );
    assert_eq!(user_rows(&m), ["s"]);
    assert!(m.submit_hold.is_holding(), "nvim's error answered the o");

    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let _ = typed(&mut m, &["o"]);
    answered(&mut m);
    let _ = typed(&mut m, &[" ", "u", "f"]);
    assert!(m.submit_hold.is_holding(), "view's key arms the hold");
}

/// A click or a paste ends the mapping nvim waits on, so the keys after it
/// start a new run.
#[test]
fn a_click_ends_the_run_it_lands_in() {
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    user_mappings(&mut m, &["<Space>fg"], Some(Duration::from_millis(1000)));
    let _ = typed(&mut m, &[" ", "f"]);
    m.submit_hold.forget_argument();
    let _ = typed(&mut m, &["g"]);
    assert!(user_rows(&m).is_empty(), "{:?}", user_rows(&m));
}

/// The keys of a view invocation nvim never ran are dropped with the hold
/// they armed, and keys no claim of the invoked feature names are logged
/// as no key. A buffer's own mapping on view's keys is the user's.
#[test]
fn a_view_row_names_only_the_keys_that_ran_it() {
    use crate::native::key_log::Fired;
    let lhs = |m: &Model| match newest_fired(m) {
        Fired::View { lhs, .. } => lhs,
        Fired::User { lhs, .. } => panic!("a view row, not {lhs}"),
    };
    let mut m = started_model();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    let armed = typed(&mut m, &[" ", "e"]);
    let generation = armed
        .iter()
        .find_map(|effect| match effect {
            Effect::ScheduleSubmitHold { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("the keys armed a bound");
    let _ = update(&mut m, Msg::SubmitHoldExpired { generation });
    let _ = update(&mut m, feature_invoke("tree", "toggle"));
    assert_eq!(lhs(&m), None, "the expired hold took its keys with it");

    let _ = typed(&mut m, &[" ", "e"]);
    let _ = update(&mut m, feature_invoke("window", "zoom"));
    assert_eq!(lhs(&m), None, "<Space>e names no claim of window");

    user_mappings(&mut m, &["<Space>e"], Some(Duration::from_millis(1000)));
    let _ = typed(&mut m, &[" ", "e"]);
    assert_eq!(user_rows(&m), ["<Space>e"], "the buffer's own <Space>e ran");
}

/// A reading of the user's keys landing while the windowed tree holds
/// the start of a sequence keeps it held, and the next keys complete it.
#[test]
fn a_reading_of_the_users_keys_keeps_the_keys_a_surface_holds() {
    let mut m = focused_windowed_tree();
    m.engine.mode.current = "normal".to_string();
    claim_invocations(&mut m, &LEADER_CLAIMS);
    user_mappings(&mut m, &["<Space>fg"], Some(Duration::from_millis(1000)));
    let mut effects = typed(&mut m, &[" "]);
    user_mappings(
        &mut m,
        &["<Space>fg", "gd"],
        Some(Duration::from_millis(1000)),
    );
    effects.extend(typed(&mut m, &["f", "g"]));
    assert_eq!(meta_inputs(&effects), [" ", "f", "g"], "{effects:?}");
}

fn recorded_keys(m: &Model) -> Vec<String> {
    m.dvr
        .inputs()
        .map(|input| String::from_utf8_lossy(input.body).into_owned())
        .collect()
}

/// Keys held behind a submitted `:View` are recorded when they are
/// released, so a replay folds them in the order the session did.
#[test]
fn held_keys_are_recorded_in_the_order_they_fold() {
    let mut m = model();
    m.engine.mode.current = "normal".to_string();
    m.dvr.enable(64 * 1024);
    let line = [":", "V", "i", "e", "w", "<CR>"];
    let armed = typed(&mut m, &line);
    let _ = typed(&mut m, &["j", "k"]);
    assert!(m.submit_hold.is_holding());
    assert_eq!(recorded_keys(&m), line, "a held key is not folded yet");
    let generation = armed
        .iter()
        .find_map(|effect| match effect {
            Effect::ScheduleSubmitHold { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("the submit armed no bound");
    let released = update(&mut m, Msg::SubmitHoldExpired { generation });
    assert_eq!(inputs(&released), ["j", "k"]);
    assert_eq!(
        recorded_keys(&m),
        [":", "V", "i", "e", "w", "<CR>", "j", "k"]
    );
}

/// A file is baselined the first time a buffer shows it, once.
#[test]
fn a_new_buffer_path_queues_one_baseline() {
    let mut m = model();
    m.dvr.enable(64 * 1024);
    let listed = |buf: u64, modified: bool| {
        let mut entry = crate::model::BufferEntry::new(buf, "a.rs".to_string(), modified, true);
        entry.path = "/w/a.rs".to_string();
        entry
    };
    let _ = update(
        &mut m,
        Msg::BufferList {
            buffers: vec![listed(3, false)],
        },
    );
    let _ = update(
        &mut m,
        Msg::BufferList {
            buffers: vec![listed(3, true)],
        },
    );
    let mut requests = Vec::new();
    while let Some(request) = m.dvr.take_request() {
        requests.push(format!("{request:?}"));
    }
    assert_eq!(requests, [r#"Baseline("/w/a.rs")"#]);
}
