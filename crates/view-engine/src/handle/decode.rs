//! Turning the notifications and replies a connection carries back into
//! the `view-core` types the runtime loop routes, and the values view
//! answers nvim's own requests with into the wire's.
//!
//! Split out of `handle.rs` rather than living beside the reader thread
//! that calls them: driving the connection is one concern, and decoding
//! what comes back off it is another. Nothing here touches the connection,
//! blocks, or issues a request -- every function is total over what the
//! wire can carry, degrading to the safe answer its own doc names rather
//! than raising, on the same two conventions `nvim_api::decode` states.

use rmpv::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;
use view_core::events::{UiEvent, WinHandle};
use view_core::model::{BufferEntry, TileKind, WindowStatus};
use view_core::msg::{
    DeleteConfirmOutcome, EngineRequest, Msg, RegisterType, ReplyToken, ReplyValue,
};
use view_core::native::mappings::{MappingClaim, MappingOwner};
use view_core::native::submit_hold::CmdlineMap;
use view_core::native::surfaces::{FloatAnchor, FloatSighting};

use super::AttachedBuf;

// `ReplyValue` is `#[non_exhaustive]` from view-core (rmpv-free by design,
// per the crate dependency direction `scripts/audit-deps.sh` enforces), so
// the wildcard arm is required for a future variant to compile against, not
// reachable with today's variants.
pub(super) fn reply_value_to_wire(value: &ReplyValue) -> Value {
    match value {
        ReplyValue::Nil => Value::Nil,
        // The `[lines, regtype]` pair form, not a bare list: the wire
        // capture (`docs/clipboard-provider-wire-capture.md`) confirmed
        // nvim's `paste` closure accepts this shape and it is the only one
        // that lets a linewise `"+p` restore the register type a bare list
        // would silently collapse to charwise.
        ReplyValue::ClipboardLines { lines, regtype } => Value::Array(vec![
            Value::Array(lines.iter().map(|l| Value::from(l.as_str())).collect()),
            Value::from(regtype.as_nvim_str()),
        ]),
        #[allow(unreachable_patterns)]
        other => {
            // A future `ReplyValue` variant view-core adds compiles
            // against this wildcard (see the arm's own doc comment above)
            // without anything forcing this function to be updated for
            // it -- fail loud where that omission is cheap to catch, and
            // fall back to the already-safe `Nil` reply in release rather
            // than crash a running engine over an encoding gap.
            debug_assert!(
                false,
                "reply_value_to_wire has no wire encoding for {other:?}; add one"
            );
            Value::Nil
        }
    }
}

/// Saturates a wire `u64` count into `u32`, clamping to `u32::MAX` instead
/// of truncating, matching `view_core::events::saturate_u16`'s convention
/// for every other untrusted wire integer this crate decodes.
///
/// `pub(crate)`, not private: `nvim_api.rs`'s own reply decoders (cursor,
/// diagnostics, quickfix) share this same untrusted-wire-integer conversion
/// rather than duplicating it.
pub(crate) fn saturate_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Decodes a `view_invoke` notification's `(feature, verb)` positional
/// params, which the pump routes as a [`Msg::FeatureInvoke`] tagged with its
/// connection, or `None` when the notification does not carry that pair.
///
/// The pair is not validated here: nvim is where a user types `:View`
/// followed by any two words, so deciding an unknown pair is not actionable
/// belongs to the one arm that knows what this build can act on.
pub(super) fn decode_feature_invoke(params: &[Value]) -> Option<(String, String)> {
    let [feature, verb, ..] = params else {
        return None;
    };
    Some((feature.as_str()?.to_owned(), verb.as_str()?.to_owned()))
}

/// The leader `view_vim_enter`'s one positional param carries: the config's
/// `g:mapleader`, or nvim's own fallback where that is unset, empty or not
/// a string.
pub(super) fn decode_leader(params: &[Value]) -> String {
    params
        .first()
        .and_then(Value::as_str)
        .filter(|leader| !leader.is_empty())
        .unwrap_or(view_core::msg::DEFAULT_MAPLEADER)
        .to_owned()
}

/// Decodes a `"+p`/`"*p` paste's `(register)` positional param into the
/// message the loop routes to `update()`. `register` must decode to exactly
/// one `char` (`'+'` or `'*'`); anything else falls through to the reader
/// thread's generic "method not supported" response rather than guessing a
/// register, which would silently answer a paste from the wrong clipboard.
pub(super) fn decode_clipboard_get(token: ReplyToken, params: &[Value]) -> Option<Msg> {
    let [register, ..] = params else {
        return None;
    };
    let register = register.as_str()?.chars().next()?;
    Some(Msg::EngineRequest(EngineRequest::ClipboardGet {
        token,
        register,
    }))
}

/// Decodes a `"+yy`/`"*yy` copy's `(register, lines, regtype)` positional
/// params -- `regtype` is the injected `copy` closure's second argument,
/// forwarded by `REGISTER_CLIPBOARD_CHUNK` alongside `lines`. `lines`
/// must decode to an array of strings in full -- one undecodable line
/// drops the whole request rather than silently copying a truncated
/// selection. `regtype` must be present and a string, or the request drops
/// the same way, but an unrecognized string (a blockwise regtype this
/// provider does not keep, see [`RegisterType`]) degrades to
/// [`RegisterType::Charwise`] rather than dropping the request: the copy
/// itself is never in question, only which trailing-newline convention
/// its text gets.
pub(super) fn decode_clipboard_set(token: ReplyToken, params: &[Value]) -> Option<Msg> {
    let [register, lines, regtype, ..] = params else {
        return None;
    };
    let register = register.as_str()?.chars().next()?;
    let lines = lines
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<String>>>()?;
    let regtype = RegisterType::from_nvim(regtype.as_str()?);
    Some(Msg::EngineRequest(EngineRequest::ClipboardSet {
        token,
        register,
        lines,
        regtype,
    }))
}

/// Decodes a `layout` report: the tabpage, the generation, the window
/// `t:view_zoom` holds (0 for none), the current window, `winwidth` and
/// `winheight`, and one `{ win, columns, rows, row, col, frame, narrowest,
/// shortest }` per tiled window, `frame` being `row`, `col` or empty.
/// Sizes past u16 are clamped and still accepted, since a window that wide
/// is still the size nvim gave it.
fn decode_layout(params: &[Value]) -> Option<Msg> {
    let [_, tab, generation, zoom, current, focus_width, focus_height, windows] = params else {
        return None;
    };
    let cells = |value: &Value| value.as_u64().map(|n| u16::try_from(n).unwrap_or(u16::MAX));
    let windows = windows
        .as_array()?
        .iter()
        .map(|entry| match entry.as_array()?.as_slice() {
            [win, width, height, row, col, frame, narrowest, shortest] => {
                use view_core::native::placement::Frame;
                Some(view_core::native::placement::WindowReport {
                    win: win.as_u64()?,
                    width: cells(width)?,
                    height: cells(height)?,
                    row: cells(row)?,
                    col: cells(col)?,
                    narrowest: narrowest.as_bool()?,
                    shortest: shortest.as_bool()?,
                    frame: match frame.as_str()? {
                        "row" => Some(Frame::Row),
                        "col" => Some(Frame::Column),
                        _ => None,
                    },
                })
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Msg::LayoutReported(
        view_core::native::placement::LayoutReport {
            tab: tab.as_u64()?,
            generation: generation.as_u64()?,
            zoom: zoom.as_u64()?,
            current: current.as_u64()?,
            focus: (cells(focus_width)?, cells(focus_height)?),
            windows,
        },
    ))
}

/// Decodes a `view_bridge` notification's `(event, ...payload)` positional
/// params into the message its consumer reads, or `None` when this build
/// has no consumer for the event. Each event names its own payload shape
/// (see [`crate::nvim_api::REGISTER_BRIDGE_CHUNK`]'s doc): `colorscheme`
/// carries the scheme's name and the reading [`decode_scheme_reading`]
/// takes, `launch_scheme` the same and no message of its own,
/// `colorscheme_failed` the scheme's name alone, `diagnostics` an
/// `(errors, warnings)` count pair, `git` the branch name alone, `buffer` a `(name, modified)`
/// pair, `ttimeout` the effective escape wait in milliseconds as a string,
/// `showtabline` nvim's own option value as a number, `layout` the
/// tabpage's tiled windows as [`decode_layout`] reads them,
/// `handed_back` the module names a late hand-back pass turned off, `open`
/// the full path of a picture or a video nvim was asked to edit,
/// `open_settled` that path once the window it was edited in shows its
/// buffer again, read for its arrival alone, `native_window_closed` the
/// window a close of view's ran on, `native_window_gone` a window of view's
/// nvim closed,
/// `open_pattern_skipped` the `(event, pattern, group)` of an autocmd the
/// hand-off could not match, and `float` the twelve positional fields
/// [`decode_float_observed`] names.
///
/// The bridge deliberately carries more triggers than there are consumers
/// today: the group is registered once, and adding a consumer must not mean
/// re-registering autocommands on a running engine. An event with no
/// consumer costs one dropped notification here.
pub(super) fn decode_bridge_event(params: &[Value]) -> Option<Msg> {
    // ahead of the split below, which requires an argument: the sweep marker
    // carries none, because what it says is "that was the whole walk"
    if params.first()?.as_str()? == "float_sweep" {
        return Some(Msg::FloatSweep);
    }
    let [event, first, rest @ ..] = params else {
        return None;
    };
    match event.as_str()? {
        "colorscheme" => Some(Msg::ColorSchemeChanged {
            name: first.as_str().unwrap_or_default().to_owned(),
        }),
        // not an autocmd's event at all: the one chunk that applies a
        // colorscheme on view's behalf reports its own failure here, rather
        // than through a second method that would need its own registration
        // to survive a restart
        "colorscheme_failed" => Some(Msg::ColorSchemeMissing {
            name: first.as_str().unwrap_or_default().to_owned(),
        }),
        "diagnostics" => {
            let errors = saturate_u32(first.as_u64()?);
            let warnings = saturate_u32(rest.first()?.as_u64()?);
            Some(Msg::DiagnosticsChanged { errors, warnings })
        }
        "replay_flushed" => Some(Msg::ReplayFlushed {
            generation: first.as_u64()?,
        }),
        "replay_ran" => Some(Msg::ReplayRan {
            generation: first.as_u64()?,
        }),
        "settle_started" => Some(Msg::SettleStarted {
            generation: first.as_u64()?,
        }),
        "startup_prompt" => Some(Msg::StartupPrompt {
            generation: first.as_u64()?,
            kind: rest.first()?.as_str()?.to_owned(),
        }),
        "settled" => Some(Msg::EngineSettled {
            after: std::time::Duration::from_millis(first.as_u64()?),
            capped: rest.first().and_then(Value::as_bool).unwrap_or(false),
            prompted: rest.get(1).and_then(Value::as_str).map(str::to_owned),
        }),
        "open" => Some(Msg::OpenHandedOver {
            generation: None,
            path: std::path::PathBuf::from(first.as_str()?),
        }),
        "open_settled" => Some(Msg::OpenSettled { generation: None }),
        "open_pattern_skipped" => Some(Msg::OpenPatternSkipped {
            event: first.as_str()?.to_owned(),
            pattern: rest.first()?.as_str()?.to_owned(),
            group: rest.get(1).and_then(Value::as_str).unwrap_or("").to_owned(),
        }),
        "git" => Some(Msg::GitBranchChanged {
            branch: first.as_str().unwrap_or_default().to_owned(),
        }),
        "buffer" => {
            let name = first.as_str()?.to_owned();
            let modified = rest.first()?.as_bool()?;
            Some(Msg::BufferChanged {
                name,
                modified,
                filetype: rest.get(1).and_then(Value::as_str).unwrap_or("").to_owned(),
            })
        }
        "window" => decode_window_status(params),
        "far_tree" => crate::nvim_api::far_tree::decode_far_tree(first, rest),
        "far_git" => crate::nvim_api::far_tree::decode_far_git(first, rest),
        "far_files" => crate::nvim_api::far_picker::decode_far_files(first, rest),
        "far_grep" => crate::nvim_api::far_picker::decode_far_grep(first, rest),
        "far_preview" => crate::nvim_api::far_picker::decode_far_preview(first, rest),
        "far_create" => Some(Msg::TreeCreateFileResult {
            generation: first.as_u64()?,
            ok: rest.first()?.as_bool()?,
        }),
        "far_delete" => Some(Msg::TreeDeleteFileResult {
            generation: first.as_u64()?,
            ok: rest.first()?.as_bool()?,
        }),
        "buffers" => Some(Msg::BufferList {
            buffers: decode_buffer_entries(first)?,
        }),
        // the chunk resolves nvim's own two sentinels before sending, so
        // what arrives is always a plain count of milliseconds and a
        // payload that is not one leaves the reader's timing alone
        "ttimeout" => {
            let within: u64 = first.as_str()?.parse().ok()?;
            Some(Msg::EscapeTimeout(Duration::from_millis(within)))
        }
        // nvim's own number, clamped and still accepted: the option is a
        // small count, and a build that read a wider one would still draw
        // the row the highest reading asks for
        "showtabline" => Some(Msg::ShowTablineChanged {
            value: u8::try_from(first.as_u64()?).unwrap_or(u8::MAX),
        }),
        "layout" => decode_layout(params),
        "float" => decode_float_observed(params),
        // the window view opened for one of its own surfaces holding a
        // buffer view did not put there: the surface id and the window
        // taken, and one that names no surface decodes to nothing
        // a close view asked for has run, whatever it did
        "native_window_closed" => Some(Msg::NativeWindowClosed {
            win: view_core::events::WinHandle(first.as_u64()?),
        }),
        // the one-shot `WinClosed` the open chunk registers on its window;
        // the connection is stamped where the message is routed
        "native_window_gone" => Some(Msg::NativeWindowGone {
            win: view_core::events::WinHandle(first.as_u64()?),
            generation: None,
        }),
        "native_window_taken" => Some(Msg::NativeWindowTaken {
            surface: view_core::native::geometry::NativeSurface::from_id(first.as_str()?)?,
            win: view_core::events::WinHandle(rest.first()?.as_u64()?),
        }),
        // one window-local channel of a surface view owns found holding
        // something else, sent as the hold sets it back
        "channel_held" => Some(Msg::ChannelHeld {
            channel: first.as_str()?.to_owned(),
            holder: rest.first()?.as_str()?.to_owned(),
        }),
        // the idle re-reading of `vim.notify`, sent only when the answer
        // changed: the takeover's own reading is taken before the UI
        // attaches, so a notifier a config installs on `UIEnter` is one
        // only this event can report
        "notify_sink" => Some(Msg::NotifySinkRead {
            foreign: first.as_bool()?,
        }),
        // a submitted `:` line that has returned to nvim's main loop, sent
        // by the command's own registration (`REGISTER_COMMAND_CHUNK`) so
        // it follows every invocation the line made on the same channel
        "line_ran" => Some(Msg::CommandLineRan {
            line: first.as_str()?.to_owned(),
        }),
        // the registration a hold's bound sends, finding the report above
        // cleared or no line waiting to report, sent before it puts the
        // report back
        "line_report_restored" => Some(Msg::LineReportRestored {
            armed: first.as_u64()?,
        }),
        // sent to every view sharing the server when one joins or leaves
        // it, which decides whether an invocation may be another view's
        "views_attached" => Some(Msg::ViewsAttached {
            count: first.as_u64()?,
        }),
        // the `:` reading taken again after a plugin loaded late, sent only
        // when it disagrees with the last one: the registration's own answer
        // names only what was mapped when it went out, and a plugin that
        // maps `:` afterwards is what closes the palette's speculation
        // (`REGISTER_MAPPINGS_CHUNK`)
        "colon_mapped" => Some(Msg::ColonMappingRead {
            mapped: first.as_bool()?,
        }),
        // the user's keys and `'timeoutlen'` read again on the same events,
        // sent only when they moved: a config that maps on `VeryLazy` has
        // mapped nothing yet when the registration reads them
        "user_keys" => Some(user_keys_from(Some(first), rest.first(), rest.get(1)).into_msg()),
        // whose each of those keys is, on the same events, sent only when a
        // row moved
        "user_owners" => Some(Msg::UserMappingOwners {
            owners: decode_owners(Some(first)),
        }),
        _ => None,
    }
}

/// Decodes the `buffers` trigger's list of `(buf, name, modified, current,
/// path)` tuples, or `None` for a payload that is not a list.
///
/// An entry the chunk could not have produced is dropped, and the rest of
/// the list stands: the set nvim just sent is a better answer than the set
/// view already held, whichever one entry of it decoded badly.
fn decode_buffer_entries(list: &Value) -> Option<Vec<BufferEntry>> {
    Some(
        list.as_array()?
            .iter()
            .filter_map(|entry| {
                let [buf, name, modified, current, path, swap] = entry.as_array()?.as_slice()
                else {
                    return None;
                };
                Some(
                    BufferEntry::new(
                        buf.as_u64()?,
                        name.as_str().unwrap_or_default().to_owned(),
                        modified.as_bool().unwrap_or(false),
                        current.as_bool().unwrap_or(false),
                    )
                    .with_path(path.as_str().unwrap_or_default().to_owned())
                    .with_swap(swap.as_str().unwrap_or_default().to_owned()),
                )
            })
            .collect(),
    )
}

/// Decodes the window trigger's `('window', win, buf, name, modified, row,
/// col, errors, warnings, buftype, filetype, loclist, lines, winfixwidth)`
/// params into [`Msg::WindowStatus`], or `None` for a shape the chunk does
/// not produce.
///
/// `buftype`, `filetype`, `loclist` and `winfixwidth` are read here and
/// nowhere else: [`TileKind::classify_window`] turns them into the tile's
/// kind.
///
/// Read off `params` whole, for the reason [`decode_float_observed`] is:
/// one pattern a reviewer can check against the `rpcnotify` call in
/// [`crate::nvim_api::REGISTER_WINDOW_STATUS_CHUNK`] argument for argument.
///
/// The cursor position and the diagnostic counts saturate into `u32`: a
/// buffer with more than four billion lines or diagnostics is one nvim
/// cannot hold, and a count that reached the ceiling still reads as "more
/// than the edge can show".
fn decode_window_status(params: &[Value]) -> Option<Msg> {
    let [_, win, buf, name, modified, row, col, errors, warnings, buftype, filetype, loclist, lines, fixed_width] =
        params
    else {
        return None;
    };
    // field by field off a default, with no single struct expression:
    // `WindowStatus` is `#[non_exhaustive]`, so a field added to it stays
    // additive for every crate that builds one
    let mut status = WindowStatus::default();
    status.buf = buf.as_u64()?;
    status.name = name.as_str().unwrap_or_default().to_owned();
    status.modified = modified.as_bool().unwrap_or(false);
    status.row = saturate_u32(row.as_u64()?);
    status.col = saturate_u32(col.as_u64()?);
    status.errors = saturate_u32(errors.as_u64()?);
    status.warnings = saturate_u32(warnings.as_u64()?);
    // `getwininfo`'s `loclist` is a number, and nothing but 1 marks a
    // location list
    status.kind = TileKind::classify_window(
        buftype.as_str()?,
        filetype.as_str()?,
        loclist.as_u64() == Some(1),
        fixed_width.as_bool()?,
    );
    status.lines = saturate_u32(lines.as_u64()?);
    Some(Msg::WindowStatus {
        win: WinHandle(win.as_u64()?),
        status,
    })
}

/// Decodes the float watcher's `('float', win, buf, row, col, width,
/// height, zindex, filetype, name, anchor, hidden)` params into
/// [`Msg::FloatObserved`], or `None` for a shape the chunk does not
/// produce.
///
/// Read off `params` whole rather than off the `(first, rest)` split its
/// caller already made: twelve positional fields destructured in one
/// pattern is the shape a reviewer can check against the `rpcnotify` call
/// in [`crate::nvim_api::REGISTER_BRIDGE_CHUNK`] argument for argument.
///
/// `row`/`col` arrive through [`wire_i64`] because they are `Float` in
/// nvim's own window-config API and may be negative (a float placed partly
/// off-grid); `width`/`height` are counts and saturate. `zindex` saturates
/// into `u16`, which is wider than the 1001 the highest observed float
/// carries. A missing `anchor` is impossible from this chunk (it defaults
/// the field in Lua) and still degrades to nvim's own `NW` default rather
/// than dropping the sighting; `hidden` degrades the same way, to the
/// `false` a window carrying no `hide` flag has.
fn decode_float_observed(params: &[Value]) -> Option<Msg> {
    let [_, win, buf, row, col, width, height, zindex, filetype, name, anchor, hidden] = params
    else {
        return None;
    };
    Some(Msg::FloatObserved(FloatSighting {
        win: win.as_u64()?,
        buf: buf.as_u64()?,
        row: wire_i64(row)?,
        col: wire_i64(col)?,
        width: saturate_u16(wire_i64(width)?),
        height: saturate_u16(wire_i64(height)?),
        anchor: FloatAnchor::from_wire(anchor.as_str().unwrap_or_default()),
        zindex: saturate_u16(wire_i64(zindex)?),
        filetype: filetype.as_str().unwrap_or_default().to_owned(),
        name: name.as_str().unwrap_or_default().to_owned(),
        hidden: hidden.as_bool().unwrap_or(false),
    }))
}

/// A wire number as `i64`, whether it arrived as an integer or a float.
///
/// nvim's msgpack encoder emits an integral Lua number as an Integer, so
/// the second arm answers only a value that really did carry a fraction --
/// which `nvim_win_get_config`'s `Float`-typed `row`/`col` legitimately
/// can. Truncating toward zero there rather than refusing: half a cell of
/// offset is not a reason to drop a sighting, and the `as` conversion
/// saturates at the bounds rather than wrapping.
fn wire_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
}

/// Saturates a wire `i64` into the `u16` a cell count or a `zindex` is,
/// clamping at both ends rather than wrapping: a negative width is not a
/// huge one.
fn saturate_u16(value: i64) -> u16 {
    u16::try_from(value).unwrap_or(if value < 0 { 0 } else { u16::MAX })
}

/// Decodes one `nvim_buf_lines_event` notification's `(buf, changedtick,
/// firstline, lastline, linedata, more)` positional params (see
/// `docs/nvim-buf-attach-wire-capture.md` capture #2) into
/// `Msg::BufTextChanged`, or `None` when `buf` names a buffer this
/// connection has no attach entry recorded for -- a stray event racing a
/// detach (`buf_detach` already removed the entry before nvim's own
/// confirmation arrives) rather than a wire-shape decode failure, so it is
/// dropped the same way every other stale-generation reply in this crate
/// is, not treated as malformed.
///
/// A decode failure on a buffer that DOES have an entry (an unexpected
/// shape -- e.g. `lastline` arriving as `-1`, which `.as_u64()` refuses --
/// not merely an absent one) still returns `None` for this event, but marks
/// the entry desynced first: this connection cannot reconstruct what that
/// event said, and the next event it does manage to decode for this same
/// buffer must own up to the gap rather than fold in atop state that skipped
/// an edit. See `AttachedBuf::desynced`'s own doc for the full contract this
/// implements, and the reader thread's own notification-routing match for
/// the other place (a full sink's dropped `try_send`) that also marks it.
///
/// `more` (the trailing element) is read positionally but never carried
/// onto `Msg::BufTextChanged`: every capture in the wire-capture doc
/// produced `more: false` for a single `nvim_buf_set_lines` call, and this
/// crate has no batching state to fold a `true` into yet -- a future
/// consumer that needs it can add the field without changing this
/// function's decode shape.
pub(super) fn decode_buf_lines_event(
    params: &[Value],
    attached: &Mutex<HashMap<u64, AttachedBuf>>,
) -> Option<Msg> {
    let [buf, changedtick, firstline, lastline, linedata, ..] = params else {
        return None;
    };
    let buf = crate::ui_events::decode_ext_handle(buf)?;
    let body = (|| -> Option<(u64, u64, Vec<String>, u64)> {
        Some((
            firstline.as_u64()?,
            lastline.as_u64()?,
            linedata
                .as_array()?
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()?,
            changedtick.as_u64()?,
        ))
    })();
    let mut guard = attached.lock().ok()?;
    let entry = guard.get_mut(&buf)?;
    match body {
        Some((firstline, lastline, linedata, changedtick)) => {
            let desynced = std::mem::replace(&mut entry.desynced, false);
            Some(Msg::BufTextChanged {
                buf: view_core::msg::BufferHandle(buf),
                generation: entry.generation,
                firstline,
                lastline,
                linedata,
                changedtick,
                desynced,
            })
        }
        None => {
            entry.desynced = true;
            None
        }
    }
}

/// Decodes one `nvim_buf_changedtick_event` (`[buf, changedtick]`) into the
/// empty edit it amounts to: the tick moved and no text did, which an undo
/// back to the same text or a save of a modified buffer does. A review folds
/// it like any edit, so its next write names the tick the buffer now has.
/// The first one after an attach is the attach's own announcement, which
/// carries the buffer's tick at the attach: a review compares it with the
/// tick it bound at, so an edit made between the two is not missed.
pub(super) fn decode_buf_changedtick_event(
    params: &[Value],
    attached: &Mutex<HashMap<u64, AttachedBuf>>,
) -> Option<Msg> {
    let [buf, changedtick, ..] = params else {
        return None;
    };
    let buf = crate::ui_events::decode_ext_handle(buf)?;
    let mut guard = attached.lock().ok()?;
    let entry = guard.get_mut(&buf)?;
    let Some(changedtick) = changedtick.as_u64() else {
        entry.desynced = true;
        return None;
    };
    let desynced = std::mem::replace(&mut entry.desynced, false);
    Some(Msg::BufTextChanged {
        buf: view_core::msg::BufferHandle(buf),
        generation: entry.generation,
        firstline: 0,
        lastline: 0,
        linedata: Vec::new(),
        changedtick,
        desynced,
    })
}

/// What one mapping registration answered: the claims, and its reading of
/// whether `:` carries a user mapping.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct MappingReport {
    pub(super) claimed: Vec<MappingClaim>,
    pub(super) colon_mapped: bool,
    pub(super) user_keys: UserKeys,
}

/// The user's own normal-mode key sequences and `'timeoutlen'`, as a
/// mapping registration read them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UserKeys {
    pub(super) keys: Vec<String>,
    /// Whose each key is, by its `keytrans()` lhs.
    pub(super) owners: Vec<(String, MappingOwner)>,
    /// `None` where `'timeout'` is off.
    pub(super) timeoutlen: Option<Duration>,
    pub(super) cmdline: Vec<CmdlineMap>,
}

/// nvim's own default, read where a reply carries no `'timeoutlen'`.
impl Default for UserKeys {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            owners: Vec::new(),
            timeoutlen: Some(view_core::msg::DEFAULT_TIMEOUTLEN),
            cmdline: Vec::new(),
        }
    }
}

impl UserKeys {
    fn into_msg(self) -> Msg {
        Msg::UserMappingsRead {
            keys: self.keys,
            timeoutlen: self.timeoutlen,
            cmdline: self.cmdline,
        }
    }

    /// The keys, and then whose each one is.
    pub(super) fn into_msgs(mut self) -> [Msg; 2] {
        let owners = Msg::UserMappingOwners {
            owners: std::mem::take(&mut self.owners),
        };
        [self.into_msg(), owners]
    }
}

/// One `{label, script, buffer}` row, or `None` for a row with no `label`.
fn decode_owner(row: &Value) -> Option<MappingOwner> {
    let pairs = row.as_map()?;
    let label = crate::wire::map_find(pairs, "label")?.as_str()?;
    let script = crate::wire::map_find(pairs, "script")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let buffer = crate::wire::map_find(pairs, "buffer")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(MappingOwner::new(label, script).with_buffer(buffer))
}

/// The `{lhs, label, script, buffer}` rows of `rows`, each paired with its
/// own lhs. A row missing its lhs or label is dropped, and so is every
/// other row the reply holds once it is not a list.
fn decode_owners(rows: Option<&Value>) -> Vec<(String, MappingOwner)> {
    rows.and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let lhs = crate::wire::map_find(row.as_map()?, "lhs")?.as_str()?;
                    Some((lhs.to_owned(), decode_owner(row)?))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Decodes the user's keys under `user_keys`, `'timeoutlen'` under
/// `timeoutlen`, where a negative one says `'timeout'` is off, and the
/// command-line mappings under `cmdline_maps`, and whose each key is under
/// `user_owners`. A key that is not a string is dropped.
fn decode_user_keys(pairs: &[(Value, Value)]) -> UserKeys {
    let keys = user_keys_from(
        crate::wire::map_find(pairs, crate::nvim_api::MAPPINGS_USER_KEYS_KEY),
        crate::wire::map_find(pairs, crate::nvim_api::MAPPINGS_TIMEOUT_KEY),
        crate::wire::map_find(pairs, crate::nvim_api::MAPPINGS_CMDLINE_KEY),
    );
    UserKeys {
        owners: decode_owners(crate::wire::map_find(pairs, "user_owners")),
        ..keys
    }
}

/// Decodes the rows of `REGISTER_MAPPINGS_CHUNK`'s command-line reading.
/// A row missing its `lhs` or `rhs` is dropped, and a missing flag reads
/// as `false`. An empty Lua table crosses as a map, which holds no row.
fn decode_cmdline_maps(rows: Option<&Value>) -> Vec<CmdlineMap> {
    let flag = |pairs: &[(Value, Value)], key: &str| {
        crate::wire::map_find(pairs, key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    rows.and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let pairs = row.as_map()?;
                    Some(CmdlineMap {
                        lhs: crate::wire::map_find(pairs, "lhs")?.as_str()?.to_owned(),
                        rhs: crate::wire::map_find(pairs, "rhs")?.as_str()?.to_owned(),
                        abbr: flag(pairs, "abbr"),
                        noremap: flag(pairs, "noremap"),
                        expr: flag(pairs, "expr"),
                        nowait: flag(pairs, "nowait"),
                        buffer: flag(pairs, "buffer"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The user's keys, `'timeoutlen'` and command-line mappings out of the
/// three values that carry them, in a registration's reply or on the
/// bridge.
fn user_keys_from(
    keys: Option<&Value>,
    timeoutlen: Option<&Value>,
    cmdline: Option<&Value>,
) -> UserKeys {
    let keys = keys
        .and_then(Value::as_array)
        .map(|keys| {
            keys.iter()
                .filter_map(|key| key.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let timeoutlen = match timeoutlen.and_then(Value::as_i64) {
        Some(ms) => u64::try_from(ms).ok().map(Duration::from_millis),
        None => UserKeys::default().timeoutlen,
    };
    UserKeys {
        keys,
        owners: Vec::new(),
        timeoutlen,
        cmdline: decode_cmdline_maps(cmdline),
    }
}

/// Decodes a mapping registration's reply: the claim rows under `claims`,
/// and the `:` reading under `colon_mapped`.
///
/// An absent or undecodable `colon_mapped` reads as `false` -- the palette
/// then speculates on `:` in a session where the reading could not be taken,
/// which costs an empty palette for the withdraw window on a config that
/// does map it, against never speculating at all on every config that does
/// not.
pub(super) fn decode_mapping_report(result: &Value) -> MappingReport {
    let Some(pairs) = result.as_map() else {
        return MappingReport::default();
    };
    MappingReport {
        claimed: crate::wire::map_find(pairs, crate::nvim_api::MAPPINGS_CLAIMS_KEY)
            .map(decode_mapping_claims)
            .unwrap_or_default(),
        colon_mapped: crate::wire::map_find(pairs, crate::nvim_api::MAPPINGS_COLON_KEY)
            .and_then(Value::as_bool)
            .unwrap_or(false),
        user_keys: decode_user_keys(pairs),
    }
}

/// Decodes the claim rows themselves: an array of `{feature, verb, lhs,
/// had_user_mapping, keys, displaced}`, one per key the chunk registered,
/// in registration order. `keys` is present on a row that invokes view,
/// and `displaced` on one set over a mapping nvim could describe.
///
/// A row missing `feature` or `lhs` is dropped rather than reported as a
/// claim naming nothing, and a missing `had_user_mapping` reads as `false`:
/// the flag is what promotes a claim to news, so an undecodable one must not
/// invent an announcement about a user's key.
fn decode_mapping_claims(result: &Value) -> Vec<MappingClaim> {
    let Some(rows) = result.as_array() else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let pairs = row.as_map()?;
            Some(
                MappingClaim::new(
                    crate::wire::map_find(pairs, "feature")?.as_str()?,
                    crate::wire::map_find(pairs, "lhs")?.as_str()?,
                    crate::wire::map_find(pairs, "had_user_mapping")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                )
                .with_keys(
                    crate::wire::map_find(pairs, "keys")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                )
                .with_verb(
                    crate::wire::map_find(pairs, "verb")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                )
                .with_displaced(crate::wire::map_find(pairs, "displaced").and_then(decode_owner)),
            )
        })
        .collect()
}

/// What the takeover's one reply carries: the mapping registration's
/// claims, nvim's own `:messages` at `VimEnter`, whether a notifier other
/// than nvim's own stands at `vim.notify` once every step has run, and the
/// claimant modules whose own `disable` ran.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct TakeoverReading {
    pub(super) claimed: Vec<MappingClaim>,
    /// The mapping registration's `:` reading, carried through the takeover
    /// exactly as the claims beside it are.
    pub(super) colon_mapped: bool,
    pub(super) user_keys: UserKeys,
    pub(super) messages: String,
    pub(super) foreign_notifier: bool,
}

/// Decodes the takeover's one reply: the claims under `claims`, the startup
/// messages under `messages`, and the `vim.notify` reading under
/// `foreign_notifier`.
///
/// Any key absent is the honest answer for that part alone -- a session
/// that registered no mappings, a startup that said nothing, a reading a
/// `debug.getinfo` could not take -- so none can take the others down with
/// it, and the notifier's absent answer is the painting side.
pub(super) fn decode_takeover_reply(result: &Value) -> TakeoverReading {
    let Some(pairs) = result.as_map() else {
        return TakeoverReading::default();
    };
    let mappings = crate::wire::map_find(pairs, crate::nvim_api::TAKEOVER_CLAIMS_KEY)
        .map(decode_mapping_report)
        .unwrap_or_default();
    TakeoverReading {
        claimed: mappings.claimed,
        colon_mapped: mappings.colon_mapped,
        user_keys: mappings.user_keys,
        messages: crate::wire::map_find(pairs, crate::nvim_api::TAKEOVER_MESSAGES_KEY)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        foreign_notifier: crate::wire::map_find(pairs, crate::nvim_api::TAKEOVER_NOTIFIER_KEY)
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

/// What a takeover's error reply says, as one line for view's history.
///
/// nvim answers an erroring `nvim_exec_lua` with a `[kind, message]` pair,
/// and the message is the whole of what a reader needs; the pair's shape is
/// the engine's own and is not worth reproducing in a message a user reads.
/// A reply of any other shape is rendered as it arrived rather than
/// dropped, since a shape nothing here expects is exactly the case a
/// triage log has to be able to see.
pub(super) fn takeover_error_text(error: &Value) -> String {
    let said = match error {
        Value::Array(parts) => parts.iter().find_map(Value::as_str).map(str::to_owned),
        other => other.as_str().map(str::to_owned),
    };
    let said = said.unwrap_or_else(|| format!("{error:?}"));
    format!(
        "This session could not take over the editor's messages: {}.",
        said.trim_end_matches('.')
    )
}

/// Decodes a buffer-list reply into each listed buffer's `bufnr` and
/// `name`, dropping `modified` (see
/// `docs/picker-buffer-list-wire-capture.md`). The handle is what a picker
/// key opens the buffer by. A row missing either key is dropped: an
/// unnamed scratch buffer still round-trips, since nvim replies `name = ""`
/// for one rather than omitting the key (capture #1), so a missing key here
/// can only mean a row shape this crate has never actually seen from the
/// pinned engine.
pub(super) fn decode_buffer_list_reply(result: &Value) -> Vec<(u64, String)> {
    let Some(rows) = result.as_array() else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let pairs = row.as_map()?;
            let handle = crate::wire::map_find(pairs, "bufnr")?.as_u64()?;
            let name = crate::wire::map_find(pairs, "name")?.as_str()?;
            Some((handle, name.to_owned()))
        })
        .collect()
}

/// What one connection answered about the recovery it performed while
/// starting, as decoded from [`SWAP_RECOVERY_PROBE`].
///
/// [`SWAP_RECOVERY_PROBE`]: crate::process::SWAP_RECOVERY_PROBE
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct SwapRecoveryReading {
    /// The full paths of the buffers that came back holding work the file on
    /// disk does not have.
    pub(super) recovered: Vec<String>,
    /// Whether the engine wrote a recovery report on screen at all.
    pub(super) reported: bool,
    /// The engine's own error text when the recovery it was asked for could
    /// not be performed, `None` when it went through.
    pub(super) failure: Option<String>,
    /// Whether the buffer this connection came up holding is empty -- read,
    /// not inferred from the error, because a failed recovery is not one
    /// shape.
    pub(super) empty: bool,
    /// Whether the started engine had `'swapfile'` off.
    pub(super) swap_off: bool,
    /// Whether the reading was taken after `VimEnter`, when it is final.
    pub(super) entered: bool,
    /// The full paths of the files with unsaved text left in the swap folder.
    pub(super) kept: Vec<String>,
}

/// Decodes [`SWAP_RECOVERY_PROBE`]'s eight-element answer. The first element,
/// the recovered count, is the length of the paths element and is read as
/// that list.
///
/// A shape this crate has never seen from the pinned engine degrades to the
/// default -- the same "absent or malformed is exactly as informative as an
/// explicit nothing" precedent [`decode_hl_probe_reply`] follows, and the
/// conservative direction for all four: no notice claiming a recovery that
/// was not read, no redraw over a report that may not be there, no failure
/// attributed to an engine that did not report one, and no claim about a
/// buffer nobody looked in.
///
/// [`SWAP_RECOVERY_PROBE`]: crate::process::SWAP_RECOVERY_PROBE
pub(super) fn decode_swap_recovery_reply(result: &Value) -> SwapRecoveryReading {
    let Some(fields) = result.as_array() else {
        return SwapRecoveryReading::default();
    };
    let paths = |at: usize| {
        fields
            .get(at)
            .and_then(Value::as_array)
            .map(|paths| {
                paths
                    .iter()
                    .filter_map(|path| path.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    SwapRecoveryReading {
        recovered: paths(4),
        // vimscript has no boolean type: `||` and a comparison both answer
        // with the numbers 0 and 1, which is what arrives here
        reported: fields.get(1).and_then(Value::as_u64).unwrap_or(0) != 0,
        failure: fields
            .get(2)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        empty: fields.get(3).and_then(Value::as_u64).unwrap_or(0) != 0,
        swap_off: fields.get(5).and_then(Value::as_u64).unwrap_or(0) != 0,
        entered: fields.get(6).and_then(Value::as_u64).unwrap_or(0) != 0,
        kept: paths(7),
    }
}

/// Decodes a picker-preview reply's `loaded`/`lines` keys, live-verified
/// against a real `nvim --clean --headless` (see
/// `docs/picker-preview-wire-capture.md`): `loaded: false` carries no
/// `lines` key at all, so `lines` is read only once `loaded` is confirmed
/// `true`, and a non-map/malformed `result` this crate has not actually seen
/// from the pinned engine degrades to `(false, [])` -- the same "absent or
/// malformed is exactly as informative as an explicit false" precedent
/// `decode_hl_probe_reply` follows.
pub(super) fn decode_preview_reply(result: &Value) -> (bool, Vec<String>) {
    let Some(pairs) = result.as_map() else {
        return (false, Vec::new());
    };
    let loaded = crate::wire::map_find(pairs, "loaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !loaded {
        return (false, Vec::new());
    }
    let lines = crate::wire::map_find(pairs, "lines")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    (true, lines)
}

/// Decodes a withheld float's `lines` key, in the shape
/// `crate::nvim_api::READ_FLOAT_ROWS_CHUNK` returns it.
///
/// A non-map or malformed `result` degrades to no lines -- the same
/// "absent or malformed is exactly as informative as an explicit false"
/// precedent `decode_preview_reply` follows, and the safe direction here:
/// a float whose text view cannot read is one view gives back to the
/// screen.
pub(super) fn decode_float_rows_reply(result: &Value) -> Vec<String> {
    let Some(pairs) = result.as_map() else {
        return Vec::new();
    };
    crate::wire::map_find(pairs, "lines")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Decodes a rename reply's `ok` key, live-verified against a real `nvim
/// --clean --headless` (see `docs/tree-rename-wire-capture.md`): the chunk
/// returns `{ ok = true }` on a successful `vim.fn.rename` plus buffer
/// retarget, and `{ ok = false }` when it refused to overwrite an existing
/// destination. A non-map/malformed `result` this crate has not actually
/// seen from the pinned engine degrades to `false` -- the same "absent or
/// malformed is exactly as informative as an explicit false" precedent
/// `decode_hl_probe_reply` follows, and the safe reading here besides: a
/// rename this decoder cannot confirm succeeded must not trigger the rescan
/// that assumes it did.
pub(super) fn decode_rename_reply(result: &Value) -> bool {
    result
        .as_map()
        .and_then(|pairs| crate::wire::map_find(pairs, "ok"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Decodes a tree create/rename prompt's reply, live-verified against a real
/// `nvim --clean --headless` (see `docs/tree-input-prompt-wire-capture.md`):
/// `vim.fn.input` replies with a bare string, not a map -- an empty string
/// both on an outright `<Esc>` cancel and on the user submitting a blank
/// answer, neither of which names a file to create or rename to, so both
/// degrade to `None` the same way a non-string `result` this crate has not
/// actually seen from the pinned engine does.
pub(super) fn decode_prompt_reply(result: &Value) -> Option<String> {
    result.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Decodes a tree delete confirmation's reply, live-verified against a real
/// `nvim --clean --headless` (see `docs/tree-input-prompt-wire-capture.md`):
/// `TREE_DELETE_CONFIRM_CHUNK` returns `{ buffer_open = true }` when it
/// refused to even offer the prompt, or otherwise `{ choice = N }`, `N`
/// being `vim.fn.confirm`'s own 1-based button index per `:help confirm()`
/// -- `1` for the first (`&Yes`), `2` for the second (`&No`), and `0` when
/// the dialog was force-closed (e.g. `<C-c>`) without a choice. Only an
/// explicit `choice = 1` confirms; every other shape, including a
/// non-table `result` this crate has not actually seen from the pinned
/// engine, degrades to `Declined` -- the same "absent or malformed is
/// exactly as informative as an explicit false" precedent `decode_rename_reply`
/// follows, and the safe reading here besides: a delete this decoder cannot
/// confirm the user chose must not happen.
pub(super) fn decode_delete_confirm_reply(result: &Value) -> DeleteConfirmOutcome {
    let Some(map) = result.as_map() else {
        return DeleteConfirmOutcome::Declined;
    };
    if crate::wire::map_find(map, "buffer_open").and_then(Value::as_bool) == Some(true) {
        return DeleteConfirmOutcome::BufferOpen;
    }
    if crate::wire::map_find(map, "choice").and_then(Value::as_i64) == Some(1) {
        return DeleteConfirmOutcome::Confirmed;
    }
    DeleteConfirmOutcome::Declined
}

/// The reading a `colorscheme` or `launch_scheme` bridge event carries
/// after the scheme's name: the accent probe's groups under that probe's
/// keys, and `Normal`'s colours under the default-colours probe's `fg` and
/// `bg`, with the same meaning for a missing key. `launch_scheme` is the
/// reading `VimEnter` sends for the scheme the config left in force.
///
/// `None` for any other event, and for an event carrying no reading, which
/// leaves the probes to answer as before. A reading whose every key is
/// missing reaches the wire as an empty array and reads as every colour
/// unset.
pub(super) fn decode_scheme_reading(params: &[Value]) -> Option<UiEvent> {
    let [event, _name, reading, ..] = params else {
        return None;
    };
    if !matches!(event.as_str()?, "colorscheme" | "launch_scheme")
        || !(reading.is_map() || reading.as_array().is_some_and(Vec::is_empty))
    {
        return None;
    }
    let (fg, bg) = decode_hl_probe_reply(reading);
    let (function_fg, statement_fg, levels, syntax) = decode_accent_probe_reply(reading);
    Some(UiEvent::SchemeRead(view_core::hl::SchemeReading {
        fg,
        bg,
        function_fg,
        statement_fg,
        levels,
        syntax,
    }))
}

/// The accent probe's reply: `Function`'s and `Statement`'s foregrounds,
/// the four diagnostic levels', and `Constant`'s, `PreProc`'s and
/// `Comment`'s.
///
/// A key the chunk left out is a colorscheme that sets no foreground for
/// that group, which is what the theme's fallback order exists for.
pub(super) fn decode_accent_probe_reply(result: &Value) -> AccentProbe {
    let Some(map) = result.as_map() else {
        return AccentProbe::default();
    };
    let get = |key: &str| {
        crate::wire::map_find(map, key)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
    };
    let levels = view_core::hl::LevelColors {
        error: get("error"),
        warn: get("warn"),
        info: get("info"),
        hint: get("hint"),
    };
    let syntax = view_core::hl::SyntaxColors {
        constant: get("constant"),
        preproc: get("preproc"),
        comment: get("comment"),
    };
    (get("function"), get("statement"), levels, syntax)
}

/// What [`decode_accent_probe_reply`] reads: `Function`'s and
/// `Statement`'s foregrounds, the diagnostic levels' and the syntax
/// colours.
pub(super) type AccentProbe = (
    Option<u32>,
    Option<u32>,
    view_core::hl::LevelColors,
    view_core::hl::SyntaxColors,
);

/// Decodes an `nvim_get_hl(0, {name = "Normal"})` reply's `fg`/`bg` map
/// keys, live-verified against a real `nvim --embed`: a transparent
/// `Normal` (`hi Normal guifg=#f8f8f2`, no `guibg`) replies `{fg =
/// 16316658}` with no `bg` key at all; an explicit background (`hi Normal
/// guibg=#282a36`) replies `{fg = 16316658, bg = 2632246}` with both
/// present. A key's absence, not a sentinel value, is what disambiguates
/// "unset" from "genuinely zero" -- the exact ambiguity `default_colors_set`
/// alone cannot resolve (see [`view_core::msg::RpcCall::GetDefaultHl`]).
/// `result` shapes this crate has not seen from a real `nvim_get_hl`
/// (non-map, or present keys of an unexpected wire type) degrade to `None`
/// for that channel rather than erroring: a malformed reply is exactly as
/// informative as an absent key for this probe's purposes.
pub(super) fn decode_hl_probe_reply(result: &Value) -> (Option<u32>, Option<u32>) {
    let Some(map) = result.as_map() else {
        return (None, None);
    };
    let get = |key: &str| {
        crate::wire::map_find(map, key)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    };
    (get("fg"), get("bg"))
}
