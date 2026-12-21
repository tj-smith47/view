//! The fold from one decoded UI event to the model it changes.
//!
//! Its own file because it is the widest match in the crate -- every grid,
//! message, cmdline, popupmenu and tabline event nvim can send -- and it
//! changes for reasons the message fold beside it never shares.

use crate::events::{clamp_dim, saturate_u16, saturate_u32, UiEvent, WinHandle};
use crate::grid::registry::{GridEvent, GridId};
use crate::grid::GridOp;
use crate::hl::HlAttr;
use crate::model::{CmdlineState, Model, OverlayKind, PopupmenuState, TablineState};
use crate::msg::{Effect, RpcCall, TerminalLoan};
use crate::native::geometry::NativeSurface;
use crate::native::prompt::{Held, PromptState};
use crate::native::statusline::SegmentUpdate;

/// Applies one decoded redraw sub-event to `model`, returning any effects
/// it produces. A tabline change that brings the top row in or takes it
/// away is resized for at the tail of `update()`, which compares the
/// chrome row count across every message.
pub(super) fn apply_ui_event(model: &mut Model, ev: UiEvent) -> Vec<Effect> {
    match ev {
        UiEvent::GridResize {
            grid,
            width,
            height,
        } => {
            let before = model.engine.grids().global().size();
            super::tile_settle::note_grid_resize(model, GridId(grid));
            // clamp untrusted wire dimensions: a desynced or malformed
            // grid_resize must not allocate unboundedly, and a plain `as
            // u16` cast would silently truncate 65536 to 0
            let mut effects = cells(
                model,
                grid,
                GridOp::Resize {
                    width: clamp_dim(width),
                    height: clamp_dim(height),
                },
            );
            if GridId(grid) == crate::grid::registry::GLOBAL_GRID {
                let reshared = super::resize::reshare_windowed_sidebars(model, before);
                let after = model.engine.grids().global().size();
                // the first size nvim lays out follows no resize the
                // bridge noted, and a sidebar on a hidden tabpage spreads
                // from the note its own tabpage takes when it is entered
                let resized = before.0 > 0 && before.1 > 0 && after != before;
                // a sidebar whose open is unanswered spreads from the note
                // once view knows its window
                if resized
                    && !super::resize::spreads(&reshared)
                    && !super::resize::awaits_open(model)
                {
                    effects.push(Effect::Rpc(RpcCall::ForgetResize {
                        width: after.0,
                        height: after.1,
                    }));
                }
                effects.extend(reshared);
            }
            effects
        }
        UiEvent::GridLine {
            grid,
            row,
            col_start,
            cells: run,
        } => cells(
            model,
            grid,
            GridOp::PutLine {
                row: saturate_u16(row),
                col_start: saturate_u16(col_start),
                cells: run
                    .into_iter()
                    .map(|c| (c.text, c.hl_id, c.repeat))
                    .collect(),
            },
        ),
        UiEvent::GridCursorGoto { grid, row, col } => cells(
            model,
            grid,
            GridOp::CursorGoto {
                row: saturate_u16(row),
                col: saturate_u16(col),
            },
        ),
        UiEvent::GridScroll {
            grid,
            top,
            bot,
            left,
            right,
            rows,
        } => cells(
            model,
            grid,
            GridOp::Scroll {
                top: saturate_u16(top),
                bot: saturate_u16(bot),
                left: saturate_u16(left),
                right: saturate_u16(right),
                rows: i32::try_from(rows).unwrap_or(if rows > 0 { i32::MAX } else { i32::MIN }),
            },
        ),
        UiEvent::GridClear { grid } => cells(model, grid, GridOp::Clear),
        UiEvent::GridDestroy { grid } => {
            let grid = GridId(grid);
            model.cmdline_floats.closed(grid);
            model.surface_conflicts.forget_float(grid);
            forget_window_status(model, grid);
            let native = native_pane_at(model, grid);
            let mut effects = place(model, GridEvent::Destroy { grid });
            effects.extend(closed_native_pane(model, native));
            effects
        }
        UiEvent::WinPos {
            grid,
            win,
            startrow,
            startcol,
            width,
            height,
        } => {
            let grid = GridId(grid);
            place(
                model,
                GridEvent::Window {
                    grid,
                    win,
                    startrow: saturate_u16(startrow),
                    startcol: saturate_u16(startcol),
                    width: saturate_u16(width),
                    height: saturate_u16(height),
                },
            );
            // `native_window_opened` clears `pending_open` the moment the
            // open call's reply lands, but `native_window()` (what the
            // CmdlineShow guard actually reads) stays `None` until this
            // `win_pos` places the claimed handle -- a redraw event of its
            // own, arriving separately from that reply. A keystroke landing
            // in that gap read both signals as "go" and opened the palette
            // a second time; clearing pending here, at the placement that
            // is what the guard is actually waiting for, closes it.
            let opened = model
                .engine
                .grids()
                .native_surface(grid)
                .filter(|&surface| model.surfaces.pending_open(surface));
            if let Some(surface) = opened {
                model.surfaces.clear_pending(surface);
            }
            super::resize::note_sidebar_placed(model, grid);
            let mut effects = opened
                .map(|surface| super::resize::reshare_opened(model, surface))
                .unwrap_or_default();
            effects.extend(super::look::request_for(model, grid));
            effects
        }
        UiEvent::WinFloatPos {
            grid,
            win,
            anchor,
            anchor_grid,
            zindex,
            compindex,
            screen_row,
            screen_col,
        } => {
            let screen_row = saturate_u16(screen_row);
            let screen_col = saturate_u16(screen_col);
            let mut effects = place(
                model,
                GridEvent::Float {
                    grid: GridId(grid),
                    anchor_grid: GridId(anchor_grid),
                    screen_row,
                    screen_col,
                    zindex: saturate_u32(zindex),
                    compindex: saturate_u32(compindex),
                },
            );
            // classified where the geometry lands rather than one float
            // scan later, which is a round trip after the plugin's own
            // first frame would already be on the terminal
            effects.extend(super::surface_conflict::on_float_placed(
                model,
                GridId(grid),
                win.0,
                i64::from(screen_row),
                i64::from(screen_col),
                (saturate_u32(zindex), anchor),
            ));
            effects
        }
        UiEvent::WinExternalPos { grid, .. } => {
            place(model, GridEvent::External { grid: GridId(grid) })
        }
        UiEvent::WinHide { grid } => {
            let grid = GridId(grid);
            if model.cmdline_floats.forget(grid) {
                model.dirty |= model.engine.withhold_float(grid, false);
            }
            place(model, GridEvent::Hide { grid })
        }
        UiEvent::WinClose { grid } => {
            let grid = GridId(grid);
            model.cmdline_floats.closed(grid);
            model.surface_conflicts.forget_float(grid);
            forget_window_status(model, grid);
            let native = native_pane_at(model, grid);
            let mut effects = place(model, GridEvent::Close { grid });
            effects.extend(closed_native_pane(model, native));
            effects
        }
        UiEvent::MsgSetPos {
            grid,
            row,
            zindex,
            compindex,
            ..
        } => place(
            model,
            GridEvent::Message {
                grid: GridId(grid),
                row: saturate_u16(row),
                zindex: saturate_u32(zindex),
                compindex: saturate_u32(compindex),
            },
        ),
        UiEvent::HlAttrDefine {
            id,
            fg,
            bg,
            bold,
            italic,
            underline,
            reverse,
        } => {
            model.engine.define_hl_attr(
                id,
                HlAttr {
                    fg,
                    bg,
                    bold,
                    italic,
                    underline,
                    reverse,
                },
            );
            Vec::new()
        }
        UiEvent::DefaultColorsSet { fg, bg, .. } => {
            // the generation comes back from the write that opened it, so
            // the emitted probe carries the exact generation these colors
            // own; a stale reply for an older generation is dropped by the
            // Msg::HlProbeReply arm above, and Theme::from_hl falls back to
            // the (possibly still wire-ambiguous) raw values until a
            // matching reply lands
            let generation = model.engine.set_hl_default_colors(fg, bg);
            // the accent's two groups and the diagnostic levels are read on
            // the same generation: a colorscheme moves them exactly when it
            // moves `Normal`, and nvim broadcasts none of them
            vec![
                Effect::Rpc(RpcCall::GetDefaultHl { generation }),
                Effect::Rpc(RpcCall::GetAccentHl { generation }),
            ]
        }
        UiEvent::SchemeRead(reading) => {
            let generation = model.engine.confirm_scheme(reading);
            vec![
                Effect::Rpc(RpcCall::GetDefaultHl { generation }),
                Effect::Rpc(RpcCall::GetAccentHl { generation }),
            ]
        }
        UiEvent::HlGroupSet { name, hl_id } => {
            model.engine.set_hl_group(name, hl_id);
            Vec::new()
        }
        UiEvent::Flush => {
            #[cfg(debug_assertions)]
            {
                let unannounced = model.engine.grids().unannounced_size();
                debug_assert!(
                    unannounced.is_none(),
                    "a grid at flush holds a size nvim never announced: {unannounced:?}"
                );
            }
            model.dirty = true;
            let mut effects = super::window_verbs::follow_zooms(model);
            model.dvr.note_engine_flush();
            // idempotent past the first Flush: view attaches after the
            // config has been sourced, so this one carries the settled
            // screen (see Model::takes_attach), and Model::chrome_painted
            // documents why it never resets
            model.chrome_painted = true;
            // a line nvim showed open and now shows closed ended in a way
            // the tracker does not model, a mapping that submits or the
            // command-line window
            if model.engine.cmdline.is_none() && model.submit_hold.line_opened() {
                model.submit_hold.forget_line();
            }
            effects.extend(model.settle_held(true));
            super::tile_settle::note_flush(model);
            model.submit_hold.leave_unflushed = false;
            model.submit_hold.note_flush();
            effects
        }
        UiEvent::ModeInfoSet {
            cursor_style_enabled,
            modes,
        } => {
            model.engine.mode.cursor_style_enabled = cursor_style_enabled;
            model.engine.mode.modes = modes;
            Vec::new()
        }
        UiEvent::ModeChange { mode, mode_idx } => {
            // a speculated palette is waiting to be told the `:` reached a
            // command line, and a mode that is neither one nor the one the
            // guess was made in says it did not -- `:` spent on an operator,
            // typed into insert, replace or a terminal, or replacing a
            // Select-mode selection. A re-announced `normal` or `visual` is
            // not a departure and leaves the palette standing.
            if !crate::native::speculate::is_cmdline_mode(&mode)
                && !crate::native::speculate::CMDLINE_GATE_MODES.contains(&mode.as_str())
            {
                crate::native::speculate::withdraw_cmdline_speculation(model);
            }
            model.submit_hold.note_mode_reported(&mode);
            model.engine.mode.current = mode;
            model.engine.mode.current_idx = mode_idx;
            Vec::new()
        }
        UiEvent::CmdlineShow {
            content,
            pos,
            firstc,
            prompt,
            indent,
            level,
        } => {
            let cmdline = CmdlineState {
                content,
                pos,
                firstc,
                prompt,
                indent,
                level,
            };
            // covers both the prompt's first arrival and every re-arm after
            // an unmatched key: the two are wire-identical, so re-learning
            // unconditionally on every CmdlineShow is simpler than trying
            // to tell them apart
            let mut effects = Vec::new();
            let mut refused_paste = false;
            if let Some(ov) = model.focused_overlay_mut() {
                if let OverlayKind::Prompt(p) = &mut ov.kind {
                    p.learn_cmdline(&cmdline);
                    // the choices arrive here, one event after the question
                    // the box was first sized to, and a confirm() whose
                    // widest label beats its question needs the extra cells
                    ov.geometry = p.overlay_box();
                    for held in p.take_held() {
                        if p.answered() {
                            break;
                        }
                        match held {
                            Held::Key(notation) if p.accepts(&notation) => {
                                p.note_answer(&notation);
                                effects.push(Effect::Rpc(RpcCall::Input { notation }));
                            }
                            Held::Text(notation) if p.takes_typed_text() => {
                                effects.push(Effect::Rpc(RpcCall::Input { notation }));
                            }
                            Held::Text(_) => refused_paste = true,
                            Held::Key(_) => {}
                        }
                    }
                }
            }
            if refused_paste {
                model.dirty = true;
                effects.extend(
                    model.engine.record_native_notice(
                        super::paste::NO_TEXT_INPUT_NOTICE.to_string(),
                        false,
                    ),
                );
            }
            model.submit_hold.note_line_shown(&cmdline);
            if !model.cmdline_floats.is_open() {
                let before = model.engine.grids().grid_ids();
                for grid in model.cmdline_floats.open(level, before) {
                    model.dirty |= model.engine.withhold_float(grid, false);
                }
            }
            model.engine.cmdline = Some(cmdline);
            // the guess the palette was already drawing, answered: the
            // speculated state and this one render the same layer in the
            // same rect (`CmdlineState::bare_colon`), so the frame that
            // installs the real line moves nothing on screen
            crate::native::speculate::withdraw_cmdline_speculation(model);
            // A windowed palette carries no window of nvim's own: a split
            // opened from cmdline mode never gets its `win_pos`, so a
            // mechanism that opened one could never place it.
            // `view_surface::render` reads `model.engine.cmdline` and
            // `palette_windowed_active()` straight off this model on the
            // very next paint, so nvim's cmdline arriving is still the
            // palette's whole open signal and costs no `OpenNativeWindow`,
            // no `pending`, and no generation to say so.
            effects
        }
        UiEvent::CmdlinePos { pos, level } => {
            if let Some(cmdline) = &mut model.engine.cmdline {
                cmdline.pos = pos;
                cmdline.level = level;
            }
            Vec::new()
        }
        UiEvent::CmdlineHide { level } => {
            model
                .submit_hold
                .note_line_hidden(level, model.engine.cmdline.as_ref());
            model.engine.cmdline = None;
            for grid in model.cmdline_floats.close(level) {
                model.dirty |= model.engine.withhold_float(grid, false);
            }
            crate::native::speculate::withdraw_cmdline_speculation(model);
            // the answer landing, so the box goes with it: nvim sends no
            // msg_clear when a confirm-class prompt resolves, and the only
            // other `cmdline_hide` a prompt overlay can see is the re-arm
            // an unmatched key produces -- which `note_answer` has already
            // told apart by the key that was forwarded. Retiring here
            // rather than on some later keystroke is what keeps a cancelled
            // question off the screen the moment it is cancelled.
            if model
                .focused_overlay_mut()
                .map(|ov| &ov.kind)
                .is_some_and(|kind| matches!(kind, OverlayKind::Prompt(p) if p.answered()))
            {
                super::dismiss_top_prompt(model);
                model.dirty = true;
            }
            // The windowed palette's own close costs no
            // `CloseNativeWindow` -- it is a paint target for
            // `model.engine.cmdline`, just cleared above, and carries no
            // window of nvim's own to release (see `CmdlineShow`'s own
            // doc).
            Vec::new()
        }
        UiEvent::MsgShow {
            kind,
            content,
            replace_last,
        } => {
            // classification, push, history, and expiry-scheduling all
            // happen inside record_message -- the wire event owns no copy
            // of that sequence, only the three fields the choke point needs
            let effects = model.engine.record_message(kind, content, replace_last);
            // a confirm-class msg_show while a Prompt overlay is already
            // open replaces its state wholesale rather than being skipped:
            // a genuine re-arm of the SAME question (an unmatched key)
            // never sends a second msg_show at all (see
            // docs/prompt-overlay-wire-capture.md, section 1), so every
            // msg_show this branch ever sees while a Prompt overlay is open
            // names a distinct new question -- routine when nvim's own Lua
            // resolves one confirm and immediately raises another with no
            // intervening keystroke, as plugin bootstraps do. Replacing
            // both the message and the (still-Pending) answer together
            // keeps them from a prior question's leftovers, so the paired
            // CmdlineShow that follows learns choices for the same
            // question this state's message now names.
            let prompt_state = model
                .engine
                .messages
                .entries
                .last()
                .and_then(PromptState::from_entry);
            if let Some(state) = prompt_state {
                match model.focused_overlay_mut() {
                    // the geometry travels with the state: a box sized to
                    // the question it replaced would leave the new one
                    // truncated or floating in empty cells
                    Some(ov) if matches!(ov.kind, OverlayKind::Prompt(_)) => {
                        ov.geometry = state.overlay_box();
                        ov.kind = OverlayKind::Prompt(state);
                    }
                    _ => {
                        model.push_overlay(state.overlay_box(), OverlayKind::Prompt(state));
                    }
                }
            }
            effects
        }
        UiEvent::MsgClear => {
            model.engine.messages.clear();
            Vec::new()
        }
        UiEvent::MsgShowmode { content } => {
            let text: String = content.iter().map(|(_, t)| t.as_str()).collect();
            model.engine.statusline.apply(SegmentUpdate::Mode(text));
            model.dirty = true;
            Vec::new()
        }
        UiEvent::MsgShowcmd { content } => {
            let text: String = content.iter().map(|(_, t)| t.as_str()).collect();
            model.engine.statusline.apply(SegmentUpdate::Showcmd(text));
            model.dirty = true;
            Vec::new()
        }
        UiEvent::MsgRuler { content } => {
            let text: String = content.iter().map(|(_, t)| t.as_str()).collect();
            model.engine.statusline.apply(SegmentUpdate::Ruler(text));
            model.dirty = true;
            Vec::new()
        }
        UiEvent::TablineUpdate { current, tabs } => {
            // a row this moves is resized for in `update()`'s tail
            model.engine.tabline = Some(TablineState { current, tabs });
            Vec::new()
        }
        UiEvent::PopupmenuShow {
            items,
            selected,
            row,
            col,
            grid,
        } => {
            model.engine.popupmenu = Some(PopupmenuState {
                items,
                selected,
                row,
                col,
                grid,
            });
            Vec::new()
        }
        UiEvent::PopupmenuSelect { selected } => {
            if let Some(pm) = &mut model.engine.popupmenu {
                pm.selected = selected;
            }
            Vec::new()
        }
        UiEvent::PopupmenuHide => {
            model.engine.popupmenu = None;
            Vec::new()
        }
        UiEvent::MouseOn => {
            model.engine.mouse_on = true;
            Vec::new()
        }
        UiEvent::MouseOff => {
            model.engine.mouse_on = false;
            Vec::new()
        }
        UiEvent::UiSend { content } => forward_ui_send(&content),
        UiEvent::Suspend => vec![Effect::LendTerminal(TerminalLoan::Shell)],
        // the margin is what nvim adds on top of any inner height view
        // asks for, so the registry keeps it and spends it in the request
        UiEvent::WinViewportMargins {
            grid,
            top,
            bottom,
            left,
            right,
            ..
        } => {
            let grid = GridId(grid);
            model
                .cmdline_floats
                .set_margins(grid, [top, bottom, left, right].map(saturate_u16));
            place(
                model,
                GridEvent::Margins {
                    grid,
                    top: saturate_u16(top),
                },
            );
            super::look::request_for(model, grid)
        }
        UiEvent::WinViewport {
            win,
            curline,
            curcol,
            line_count,
            ..
        } => {
            super::bridge::on_window_cursor(model, win, curline, curcol, line_count);
            Vec::new()
        }
        UiEvent::Unknown { .. } => Vec::new(),
    }
}

/// Applies one cell operation to the grid the wire named, producing no
/// effects. A grid id view has never seen is not an error: nvim names a new
/// grid before it sizes it, and the registry records it either way.
fn cells(model: &mut Model, grid: u64, op: GridOp) -> Vec<Effect> {
    model.engine.apply_grid_to(GridId(grid), op);
    Vec::new()
}

/// Drops the status the bridge reported for the window `grid` was showing,
/// and the cursor its viewport carried, before the event that takes the
/// grid away makes the handle unreadable.
fn forget_window_status(model: &mut Model, grid: GridId) {
    if let Some(win) = model.engine.grids().window_handle(grid) {
        model.window_status.remove(&win);
        model.window_cursor.remove(&win);
    }
}

/// Applies one window-placement operation, producing no effects.
fn place(model: &mut Model, ev: GridEvent) -> Vec<Effect> {
    model.engine.apply_grid_event(ev);
    Vec::new()
}

/// The surface and window handle of the pane `grid` holds, read before the
/// event that unplaces it, since that is the last moment either is known.
fn native_pane_at(model: &Model, grid: GridId) -> Option<(NativeSurface, WinHandle)> {
    let grids = model.engine.grids();
    Some((grids.native_surface(grid)?, grids.window_handle(grid)?))
}

/// `win_close` is followed by `grid_destroy` for the same grid, and a grid
/// can be destroyed without either. The first of the two to arrive unplaces
/// the pane, so the second reads no surface here and the close runs once.
pub(super) fn closed_native_pane(
    model: &mut Model,
    native: Option<(NativeSurface, WinHandle)>,
) -> Vec<Effect> {
    match native {
        Some((surface, win)) => super::surfaces::native_window_closed(model, surface, win),
        None => Vec::new(),
    }
}

/// The forwarding policy for one `nvim_ui_send` payload.
///
/// A whitelist, and narrow on purpose: view is not a terminal host. It writes
/// to the terminal but reads its stdin through crossterm's key decoder, so
/// any sequence the terminal answers would come back as keystrokes typed into
/// the buffer. Exactly two OSC 52 shapes are recognized, and neither of them
/// ever reaches the terminal as a question:
///
/// - a clipboard **write** goes out verbatim ([`Effect::TermWrite`]) -- it is
///   how nvim's own provider performs a `"+y`, and it provokes no reply --
///   and is mirrored into view's own clipboard state
///   ([`Effect::ClipboardStore`]) so a later paste has it;
/// - a clipboard **read query** is answered locally
///   ([`Effect::ClipboardQuery`]) and never written out, which is what lets
///   a `"+p` through a user-supplied provider return in milliseconds instead
///   of stalling in the ten seconds of `vim.wait` an unanswered query costs.
///
/// Everything else is dropped. nvim's own startup queries never reach here at
/// all: view claims the tty only after nvim's `nvim.tty` defaults have
/// stopped looking for one (see [`RpcCall::ClaimStdoutTty`]). What a *plugin*
/// sends is what this drops -- a DA1, an XTGETTCAP request, a cursor-shape
/// query -- and it stays dropped, because view still has no reader that
/// recognizes a terminal's DA1/OSC/DCS/APC reply on stdin. The OSC 52 query
/// is answerable without one only because view already knows the answer.
fn forward_ui_send(content: &str) -> Vec<Effect> {
    let mut effects = Vec::new();
    for (start, _) in content.match_indices(OSC52_PREFIX) {
        match osc52_at(content, start) {
            Some(Osc52Sequence::Write {
                escape,
                register,
                text,
            }) => {
                effects.push(Effect::TermWrite {
                    bytes: escape.as_bytes().to_vec(),
                });
                effects.push(Effect::ClipboardStore { register, text });
            }
            Some(Osc52Sequence::Query { register }) => {
                effects.push(Effect::ClipboardQuery { register });
            }
            None => {}
        }
    }
    effects
}

const OSC52_PREFIX: &str = "\x1b]52;";

/// One recognized OSC 52 sequence out of an `nvim_ui_send` payload.
enum Osc52Sequence<'a> {
    /// A clipboard set. `escape` is the whole sequence as nvim formed it,
    /// forwarded byte for byte, and `text` is the same payload decoded --
    /// lossily if it is not UTF-8, so the two never describe different
    /// copies (see [`osc52_at`]).
    Write {
        escape: &'a str,
        register: char,
        text: String,
    },
    /// A clipboard read: `OSC 52 ; {selection} ; ?`, which nvim's provider
    /// sends and then waits on.
    Query { register: char },
}

/// The OSC 52 sequence beginning at `start`, or `None` when what begins
/// there is anything else.
///
/// The caller scans `content` as a whole rather than testing its prefix,
/// because one `nvim_ui_send` payload may hold several concatenated sequences
/// (nvim's own startup probe writes `OSC 11` and a DSR in one call): a write
/// that is merely not first still has to be found, and a second write behind
/// the first still has to be forwarded.
///
/// Both fields are charset-checked, and that check is the trust boundary
/// [`forward_ui_send`] describes rather than a tidiness pass. A frame is only
/// as inert as its contents: `OSC 52 ; c ; aGk=<ESC>[5n BEL` is a well-formed
/// write by its delimiters alone, but a terminal abandons the OSC string at
/// the bare `ESC` and executes the `DSR` hiding behind it, answering onto a
/// stdin that view reads as typed keys. Rejecting anything outside base64
/// (and outside the selection alphabet) leaves no room to hide a query behind
/// a write. The read query is recognized only as a payload of exactly `?`,
/// nothing longer and nothing else: `? ` and `?\x1b[5n` are neither a query
/// nor a write, and must stay dropped whole.
fn osc52_at(content: &str, start: usize) -> Option<Osc52Sequence<'_>> {
    // `ST` per nvim's own provider; `BEL` is the other terminator OSC
    // sequences are written with, and costs one more `find` to accept
    const TERMINATORS: [&str; 2] = ["\x1b\\", "\x07"];
    const SELECTION_ALPHABET: &[u8] = b"cpqs01234567*+";
    let body = &content[start + OSC52_PREFIX.len()..];
    let (end, terminator) = TERMINATORS
        .iter()
        .filter_map(|t| body.find(t).map(|at| (at, *t)))
        .min()?;
    let (selection, payload) = body[..end].split_once(';')?;
    if !selection.bytes().all(|b| SELECTION_ALPHABET.contains(&b)) {
        return None;
    }
    let register = crate::osc52::register_for_selection(selection);
    if payload == "?" {
        return Some(Osc52Sequence::Query { register });
    }
    if !payload
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return None;
    }
    // a payload that does not decode is not a clipboard write: forwarding
    // it would put an escape on the terminal that no terminal can act on,
    // and -- worse -- would leave view's own register describing the copy
    // before it, which the next paste would answer with
    let bytes = crate::osc52::base64_decode(payload)?;
    Some(Osc52Sequence::Write {
        escape: &content[start..start + OSC52_PREFIX.len() + end + terminator.len()],
        register,
        // lossy rather than dropping the store on non-UTF-8: the register
        // has to stay in step with what the terminal was just told, and a
        // visibly approximate paste is better than silently pasting the
        // yank before last. nvim buffers hold arbitrary bytes, so a yank
        // out of a latin-1 or binary file lands here
        text: String::from_utf8_lossy(&bytes).into_owned(),
    })
}
