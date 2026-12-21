//! What the engine owes when the window layout changes.
//!
//! Four unrelated events reach the same question -- a window placement, a
//! winbar margin, a look flip and a terminal resize -- and none of their
//! arms is the place to answer it, so the answer lives here once.
//!
//! The accent the active frame carries belongs to the look as well, and
//! the reply to its colour probe is taken here.

use crate::grid::registry::GridId;
use crate::model::{Look, Model, Panes};
use crate::msg::{Effect, RpcCall};

/// The inner size `grid`'s window owes nvim, or nothing when its slot, the
/// look and its top margin are all where the last request left them.
pub(crate) fn request_for(model: &mut Model, grid: GridId) -> Vec<Effect> {
    let look = model.look;
    let size = model.engine.grids_mut().pending_inner_request(grid, look);
    resize_grid(grid, size)
}

/// What `grid`'s window owes once nvim has refused the request asking it
/// for `size`: the same request once more while it is shown, and nothing
/// after a second refusal in a row, which the next placement event answers.
pub(crate) fn request_refused(model: &mut Model, grid: GridId, size: (u16, u16)) -> Vec<Effect> {
    let look = model.look;
    let again = model
        .engine
        .grids_mut()
        .refused_inner_request(grid, look, size);
    resize_grid(grid, again)
}

fn resize_grid(grid: GridId, size: Option<(u16, u16)>) -> Vec<Effect> {
    size.into_iter()
        .map(|(width, height)| {
            Effect::Rpc(RpcCall::TryResizeGrid {
                grid,
                width,
                height,
            })
        })
        .collect()
}

/// The accent probe's reply, ignored once a newer probe has gone out: the
/// engine keeps one slot for the answer.
pub(crate) fn accent_reply(
    model: &mut Model,
    generation: u64,
    function_fg: Option<u32>,
    statement_fg: Option<u32>,
    levels: crate::hl::LevelColors,
    syntax: crate::hl::SyntaxColors,
) -> Vec<Effect> {
    if generation == model.engine.hl().probe_generation() {
        model
            .engine
            .confirm_probe(function_fg, statement_fg, levels);
        model.engine.confirm_syntax(syntax);
        model.dirty = true;
    }
    Vec::new()
}

/// What every window grid owes, in ascending grid order.
pub(crate) fn request_all(model: &mut Model) -> Vec<Effect> {
    let grids = model.engine.grids().window_grids();
    let mut effects = Vec::new();
    for grid in grids {
        effects.append(&mut request_for(model, grid));
    }
    effects
}

/// Switches the look and returns everything the change owes: the outer
/// grid's own size, which the ring comes out of, then each window's inner
/// size inside the slot nvim gives it.
pub(crate) fn set_look(model: &mut Model, look: Look) -> Vec<Effect> {
    if model.look == look {
        return Vec::new();
    }
    let before = model.look;
    model.engine.grids_mut().set_look(look);
    model.look = look;
    // the docks follow the look, and a window they close asks once
    model.follow_the_docks();
    model.dirty = true;
    // ahead of the size: the tab line is a row the outer grid does not
    // get, so the surface moves first and one resize carries the new
    // height
    let mut effects = follow_the_look_with_the_tabline(model);
    let (width, height) = model.grid_target();
    effects.push(Effect::Rpc(RpcCall::TryResize { width, height }));
    effects.append(&mut look_keyed_holds(model, before));
    effects.append(&mut request_all(model));
    // the hook fits to the inset it was handed, and gaps move the inset
    effects.extend(model.fit_active_call().map(Effect::Rpc));
    effects
}

/// The tab line surface the new look derives, taken or handed back on the
/// running UI.
///
/// `[native] tabline` has no fixed default: tiles draws the pill, nvim mode
/// leaves the row to whatever the user's own config puts there. A flip that
/// left the surface where the session started it would give a session
/// flipped to tiles no pill, and one flipped to nvim mode a pill over the
/// tab row the user's own config draws. `ext_tabline_toggle.rs` is the live
/// proof the engine honours the change after the attach.
///
/// Nothing at all when the user spelled the key: that value is theirs under
/// both looks.
fn follow_the_look_with_the_tabline(model: &mut Model) -> Vec<Effect> {
    use crate::native::ext::Ext;
    if !model.tabline_follows_look {
        return Vec::new();
    }
    let on = model.look.panes == Panes::Tiles;
    if model.owns(Ext::Tabline) == on {
        return Vec::new();
    }
    let mut surfaces = model.attached_surfaces().to_vec();
    surfaces.retain(|held| *held != Ext::Tabline);
    if on {
        surfaces.push(Ext::Tabline);
    }
    model.attach_surfaces(surfaces);
    vec![Effect::Rpc(RpcCall::SetUiExt {
        surface: Ext::Tabline,
        on,
    })]
}

/// The holds the new look owes, re-issued.
///
/// An option whose held value is keyed by look (`laststatus`, today's only
/// one) was set by the takeover for the look the session started in, and
/// nothing else would move it: the flip has to re-issue it or nvim keeps
/// drawing a status row the frame no longer paints over, or drops the one
/// it does.
///
/// Read off the channel table, so the option a look decides is named once,
/// and gated on `view_draws`, since view sets no option for a surface the
/// user handed back. The one exception is the hold the tiles look keeps whatever
/// the switch says ([`ChannelValue::held_by_look`]). That one is released
/// when the look leaves tiles, which puts the user's own value back.
///
/// [`ChannelValue::held_by_look`]: crate::native::channels::ChannelValue::held_by_look
fn look_keyed_holds(model: &Model, before: Look) -> Vec<Effect> {
    use crate::native::channels::{Channel, ChannelValue, Scope, CHANNELS};
    let mut effects = Vec::new();
    for entry in CHANNELS {
        let drawn = crate::native::surfaces::view_draws(entry.surface, model);
        for channel in entry.channels {
            let Channel::Hold {
                option,
                scope,
                value: value @ ChannelValue::ByLook { .. },
            } = *channel
            else {
                continue;
            };
            let name = option.to_string();
            if !drawn && !value.held_by_look(model.look) {
                // `every_look_keyed_hold_is_global` keeps the release to
                // the one scope it can put back
                if value.held_by_look(before) && scope == Scope::Global {
                    effects.push(Effect::Rpc(RpcCall::ReleaseOption { name }));
                }
                continue;
            }
            let value = value.wire(model.look);
            effects.push(Effect::Rpc(match scope {
                Scope::Global => RpcCall::HoldOption { name, value },
                Scope::Window => RpcCall::HoldWindowOption { name, value },
            }));
        }
    }
    effects
}

/// `:View ui panes [tiles|nvim|auto]`: the report with no argument, the
/// switch with one.
pub(crate) fn invoke(model: &mut Model, verb: &str) -> Vec<Effect> {
    let mut words = verb.split_whitespace();
    if words.next() != Some("panes") {
        return super::invoke::usage(model, "ui");
    }
    let Some(word) = words.next() else {
        let notice = report(model);
        model.dirty = true;
        return model.engine.record_native_notice(notice, false);
    };
    let panes = match word {
        "tiles" => Some(Panes::Tiles),
        "nvim" => Some(Panes::Nvim),
        "auto" => model.detected_look.panes,
        _ => return super::invoke::usage(model, "ui"),
    };
    let Some(panes) = panes else {
        return super::invoke::usage(model, "ui");
    };
    let mut effects = set_look(model, Look::new(panes, model.look.gaps));
    let notice = report(model);
    effects.append(&mut model.engine.record_native_notice(notice, false));
    effects
}

/// The line `:View ui panes` prints: the mode, and the environment marker
/// behind it where the session detected one.
fn report(model: &Model) -> String {
    let mode = match model.look.panes {
        Panes::Tiles => "tiles",
        _ => "nvim",
    };
    // the row is the half of the flip a person sees before anything else
    // moves, and under an explicit `[native] tabline` it does not move at
    // all, so the line says where it went
    let row = if !model.owns(crate::native::ext::Ext::Tabline) {
        "the top row is the editor's"
    } else if crate::native::pill::shows(model) {
        "the top row is this session's"
    } else {
        "the top row is this session's, hidden until it has something to name"
    };
    match model.detected_look.marker {
        Some(marker) => format!("The panes follow [ui] panes = \"{mode}\" ({marker}), and {row}."),
        None => format!("The panes follow [ui] panes = \"{mode}\", and {row}."),
    }
}
