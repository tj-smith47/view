//! The reader thread's answer to each response: the waiter its `msgid`
//! named decides where the reply goes.

use super::decode::{
    decode_accent_probe_reply, decode_buffer_list_reply, decode_delete_confirm_reply,
    decode_float_rows_reply, decode_hl_probe_reply, decode_mapping_report, decode_preview_reply,
    decode_prompt_reply, decode_rename_reply, decode_swap_recovery_reply, decode_takeover_reply,
    takeover_error_text, SwapRecoveryReading, TakeoverReading,
};
use super::{encode_message, EngineError, Waiter};
use crate::damage::PumpShared;
use crate::hidden_buffers::{
    decode_load_hidden_format, decode_load_hidden_reply, decode_load_hidden_rows,
    resolve_hidden_hold, Created, HiddenHold,
};
use crate::rpc::RpcMessage;
use rmpv::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use view_core::msg::{DeleteConfirmOutcome, Msg};

/// Sends the reply `error`/`result` where `waiter` says it goes; a
/// response no waiter claims is dropped.
pub(super) fn resolve(
    waiter: Option<Waiter>,
    error: Value,
    result: Value,
    reader_pump: &Option<Arc<PumpShared>>,
    reader_hidden_bufs: &Arc<Mutex<HashMap<String, HiddenHold>>>,
    reader_outbox: &Arc<crate::outbox::Outbox>,
) {
    match waiter {
        Some(Waiter::Reply(tx)) => {
            let outcome = if error == Value::Nil {
                Ok(result)
            } else {
                Err(EngineError::Remote(error))
            };
            let _ = tx.send(outcome);
        }
        Some(Waiter::HlProbe { generation }) => {
            if let Some(pump) = &reader_pump {
                // an error reply (e.g. a malformed probe
                // params shape) degrades to "confirmed
                // unset" rather than leaving this
                // generation permanently unresolved: the
                // safe default is the terminal's own
                // background showing through, not a
                // stuck-forever ambiguous state
                let (fg, bg) = if error == Value::Nil {
                    decode_hl_probe_reply(&result)
                } else {
                    (None, None)
                };
                pump.route_probe_reply(Msg::HlProbeReply { generation, fg, bg });
            }
        }
        Some(Waiter::AccentProbe { generation }) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to "this
                // colorscheme sets neither", which is
                // the fallback the theme already has an
                // answer for; leaving the generation
                // unresolved would keep the frame
                // marked accent-less forever
                let (function_fg, statement_fg, levels, syntax) = if error == Value::Nil {
                    decode_accent_probe_reply(&result)
                } else {
                    Default::default()
                };
                pump.route_probe_reply(Msg::AccentProbeReply {
                    generation,
                    function_fg,
                    statement_fg,
                    levels,
                    syntax,
                });
            }
        }
        Some(Waiter::Heartbeat { generation }) => {
            if let Some(pump) = &reader_pump {
                // an error reply still answers the only
                // question this probe asks -- the engine
                // was reachable enough to reply -- so it
                // acknowledges the generation exactly as
                // a successful one does rather than
                // leaving the watch to time it out as
                // silence
                pump.route_heartbeat(Msg::HeartbeatReply { generation });
            }
        }
        Some(Waiter::MappingClaims) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to "claimed
                // nothing" rather than leaving the report
                // permanently unanswered: the chunk is
                // constant and its arguments are static
                // table data, so the only way here is a
                // registration that did not happen, and a
                // registration that did not happen took
                // no key it could name
                let report = if error == Value::Nil {
                    decode_mapping_report(&result)
                } else {
                    Default::default()
                };
                for msg in report.user_keys.into_msgs() {
                    pump.route_claims(msg);
                }
                pump.route_claims(Msg::MappingsClaimed {
                    claimed: report.claimed,
                    colon_mapped: report.colon_mapped,
                    generation: pump.generation(),
                });
            }
        }
        Some(Waiter::Takeover) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to "claimed
                // nothing", on the same terms the
                // mapping reply beside it does, and
                // says so: a takeover whose own batch
                // raised is a diagnostic about this
                // launch, and the history the standing
                // notice points at is where a launch's
                // diagnostics already land. Swallowed,
                // it left a session quietly placing its
                // notices on the wrong surface with
                // nothing to read afterwards
                let reading = if error == Value::Nil {
                    decode_takeover_reply(&result)
                } else {
                    TakeoverReading {
                        messages: takeover_error_text(&error),
                        ..TakeoverReading::default()
                    }
                };
                if !reading.messages.is_empty() {
                    pump.route_startup_messages(Msg::StartupMessages {
                        text: reading.messages,
                    });
                }
                pump.route_notify_sink(Msg::NotifySinkRead {
                    foreign: reading.foreign_notifier,
                });
                for msg in reading.user_keys.into_msgs() {
                    pump.route_claims(msg);
                }
                pump.route_claims(Msg::MappingsClaimed {
                    claimed: reading.claimed,
                    colon_mapped: reading.colon_mapped,
                    generation: pump.generation(),
                });
            }
        }
        Some(Waiter::NotifySinkProbe) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to "nvim's own
                // echo": the chunk never armed, so no
                // reading will ever come, and view holds
                // floats off the screen until this
                // question is answered -- an unanswered
                // arming would leave a window withheld
                // for the life of the engine. A success
                // reply carries nothing the
                // notifications do not
                if error != Value::Nil {
                    pump.route_notify_sink(Msg::NotifySinkRead { foreign: false });
                }
            }
        }
        Some(Waiter::SwapRecovery { generation }) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to "recovered
                // nothing, reported nothing, failed at
                // nothing", the same safe default every
                // decode beside this one takes: the
                // expression is constant, so the only way
                // here is an engine that could not answer
                // at all, and announcing a recovery,
                // redrawing over a report or naming a
                // failure would each be a claim about a
                // session nobody read
                let reading = if error == Value::Nil {
                    decode_swap_recovery_reply(&result)
                } else {
                    SwapRecoveryReading::default()
                };
                pump.route_swap_recovery(Msg::SwapRecovered {
                    generation,
                    recovered: reading.recovered,
                    reported: reading.reported,
                    failure: reading.failure,
                    empty: reading.empty,
                    swap_off: reading.swap_off,
                    entered: reading.entered,
                    kept: reading.kept,
                });
            }
        }
        Some(Waiter::NativeWindow {
            generation,
            surface,
        }) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to no
                // handle, the same safe default
                // decode_buffer_list_reply takes: the
                // surface draws nothing and binds no
                // pane to a window that may not exist
                let win = if error == Value::Nil {
                    crate::nvim_api::native_window::decode_native_window_reply(&result)
                } else {
                    None
                };
                match win {
                    Some(win) => {
                        pump.route_native_window(Msg::NativeWindowOpened {
                            generation,
                            surface,
                            win,
                        });
                    }
                    // an error reply, or a nil one
                    // `decode_native_window_reply`
                    // could not read as a handle,
                    // still has to clear the
                    // surface's `pending_open` flag --
                    // dropping this arm silently left
                    // that flag stuck once the call
                    // failed, refusing every later
                    // open of the surface
                    None => {
                        pump.route_native_window(Msg::NativeWindowOpenFailed {
                            generation,
                            surface,
                        });
                    }
                }
            }
        }
        Some(Waiter::TtyClaim) => {
            if let Some(pump) = &reader_pump {
                // an error reply answers too: nvim ran the call, so keys
                // written from here on run behind it either way
                pump.route_claims(Msg::StdoutTtyClaimed {
                    generation: pump.generation(),
                });
            }
        }
        Some(Waiter::WindowLeft { seq }) => {
            if let Some(pump) = &reader_pump {
                let win = crate::nvim_api::native_window::decode_window_left_reply(&error, &result);
                pump.route_window_left(Msg::WindowLeft {
                    win,
                    seq,
                    generation: Some(pump.generation()),
                });
            }
        }
        Some(Waiter::BufferList { generation }) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to an empty
                // buffer list, the same "safe default
                // over a stuck generation" precedent
                // decode_hl_probe_reply and
                // decode_mapping_report already follow
                // -- see
                // docs/picker-buffer-list-wire-capture.md
                let buffers = if error == Value::Nil {
                    decode_buffer_list_reply(&result)
                } else {
                    Vec::new()
                };
                pump.route_buffer_list(Msg::PickerBuffers {
                    generation,
                    buffers,
                });
            }
        }
        Some(Waiter::LoadHidden { generation, path }) => {
            // an error reply degrades to "no handle",
            // the same "safe default over a stuck
            // generation" precedent decode_buffer_list_reply
            // and decode_hl_probe_reply already follow.
            // The review surfaces it as a review that
            // cannot bind rather than one that silently
            // offers an accept with nowhere to write.
            let (buf, created, changedtick) = if error == Value::Nil {
                decode_load_hidden_reply(&result)
            } else {
                (None, Created::No, 0)
            };
            let (rows, format) = if buf.is_some() {
                (
                    decode_load_hidden_rows(&result),
                    decode_load_hidden_format(&result),
                )
            } else {
                (Vec::new(), view_core::msg::BufFormat::default())
            };
            // path's hold already exists -- load_hidden
            // takes it at issue time, not here -- so this
            // only ever fills it in. A Some return means
            // a release_hidden call already brought the
            // count to zero while this reply was still in
            // flight, and nothing else is left to issue
            // the delete this connection itself created
            // the buffer for, so this thread does it.
            if let Some(to_delete) = resolve_hidden_hold(
                reader_hidden_bufs,
                &path,
                buf,
                matches!(created, Created::Yes),
            ) {
                if let Ok(bytes) = encode_message(&RpcMessage::Notification {
                    method: "nvim_exec_lua".to_owned(),
                    params: vec![
                        Value::from(crate::nvim_api::RELEASE_HIDDEN_CHUNK),
                        Value::Array(vec![Value::from(to_delete.0)]),
                    ],
                }) {
                    let _ = reader_outbox.send(bytes);
                }
            }
            if let Some(pump) = &reader_pump {
                pump.route_hidden_buffer_loaded(Msg::HiddenBufferLoaded {
                    generation,
                    buf,
                    created: matches!(created, Created::Yes),
                    changedtick,
                    rows,
                    format,
                });
            }
        }
        Some(Waiter::AiFs { request_id, write }) => {
            if let Some(pump) = &reader_pump {
                // no degrade-to-default here, unlike
                // every generation-gated reply beside
                // it: an unanswered agent request
                // blocks the agent forever, so an
                // error reply becomes an answered
                // refusal instead
                pump.route_ai_fs(crate::nvim_api::decode_ai_fs_reply(
                    request_id, write, &error, &result,
                ));
            }
        }
        Some(Waiter::Checktime(call)) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to "no
                // buffer" for a probe, the same "safe
                // default" every generation-gated reply
                // above follows: a probe that could not
                // even ask raises no conflict rather
                // than one that reads as a real answer.
                // A forced reload degrades the other
                // way, to "the reload failed" -- see
                // decode_checktime_reply's own doc.
                pump.route_checktime(crate::nvim_api::decode_checktime_reply(
                    call, &error, &result,
                ));
            }
        }
        Some(Waiter::Preview { generation, path }) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to "no buffer
                // loaded" (loaded: false), the same
                // "safe default over a stuck generation"
                // precedent decode_buffer_list_reply and
                // decode_hl_probe_reply already follow --
                // see docs/picker-preview-wire-capture.md
                let (loaded, lines) = if error == Value::Nil {
                    decode_preview_reply(&result)
                } else {
                    (false, Vec::new())
                };
                pump.route_preview(Msg::PickerPreviewReply {
                    generation,
                    path,
                    loaded,
                    lines,
                });
            }
        }
        Some(Waiter::FloatRows { win }) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to "no
                // rows", the same "safe default"
                // precedent every async reply here
                // follows -- and the safe direction for
                // this one specifically: a float whose
                // rows view could not read is given back
                // to the screen rather than held off it
                let lines = if error == Value::Nil {
                    decode_float_rows_reply(&result)
                } else {
                    Vec::new()
                };
                pump.route_float_rows(Msg::FloatRows { win, lines });
            }
        }
        Some(Waiter::Rename { generation }) => {
            if let Some(pump) = &reader_pump {
                // an error reply (including the chunk's
                // own explicit refusal to overwrite an
                // existing destination -- see
                // docs/tree-rename-wire-capture.md)
                // degrades to ok: false, the same "safe
                // default over a stuck generation"
                // precedent every other async reply here
                // follows; either way the file and its
                // buffer, if any, are exactly where they
                // were before this rename was issued
                let ok = error == Value::Nil && decode_rename_reply(&result);
                pump.route_rename(Msg::TreeRenameReply { generation, ok });
            }
        }
        Some(Waiter::CreatePrompt { generation }) => {
            if let Some(pump) = &reader_pump {
                // an error reply (including the user
                // cancelling the prompt, which nvim
                // reports as an empty-string result, not
                // an error) degrades to `None` the same
                // way; either reading means "no file was
                // named" and the executor must not create
                // one
                let name = if error == Value::Nil {
                    decode_prompt_reply(&result)
                } else {
                    None
                };
                pump.route_create_prompt(Msg::TreeCreatePromptReply { generation, name });
            }
        }
        Some(Waiter::RenamePrompt {
            generation,
            old_path,
        }) => {
            if let Some(pump) = &reader_pump {
                // same degrade as `CreatePrompt`: an
                // error or a cancelled prompt both mean
                // "no new name was given", so the rename
                // this would otherwise issue must not
                // happen
                let name = if error == Value::Nil {
                    decode_prompt_reply(&result)
                } else {
                    None
                };
                pump.route_rename_prompt(Msg::TreeRenamePromptReply {
                    generation,
                    old_path,
                    name,
                });
            }
        }
        Some(Waiter::DeleteConfirm { generation, path }) => {
            if let Some(pump) = &reader_pump {
                // an error reply degrades to Declined,
                // the same safe-default precedent every
                // other async reply here follows: a
                // delete this decoder cannot confirm the
                // user chose must not happen
                let outcome = if error == Value::Nil {
                    decode_delete_confirm_reply(&result)
                } else {
                    DeleteConfirmOutcome::Declined
                };
                pump.route_delete_confirm(Msg::TreeDeleteConfirmReply {
                    generation,
                    path,
                    outcome,
                });
            }
        }
        Some(Waiter::Opened { generation }) => {
            if let Some(pump) = &reader_pump {
                let window = crate::nvim_api::decode_open_reply(&error, &result);
                let _ = pump.route_msg(Msg::PickedOpened { generation, window });
            }
        }
        // a chunk that ran schedules its answer as a
        // bridge event, and one nvim refused never will
        Some(Waiter::ReplayFlush { generation }) => {
            if let (Some(pump), false) = (&reader_pump, error == Value::Nil) {
                pump.route_replay_flushed(Msg::ReplayFlushed { generation });
            }
        }
        // best-effort: the bound that asked is armed
        // again, and asks again
        Some(Waiter::ReplayBlocking { generation }) => {
            let blocking = crate::nvim_api::branch::decode_blocking(&error, &result);
            if let (Some(pump), Some(blocking)) = (&reader_pump, blocking) {
                let _ = pump.route_msg(Msg::ReplayBlocking {
                    generation,
                    blocking,
                });
            }
        }
        Some(Waiter::GridRequest {
            grid,
            width,
            height,
        }) => {
            if let Some(pump) = reader_pump.as_ref().filter(|_| error != Value::Nil) {
                pump.route_grid_refused(Msg::GridRequestRefused {
                    generation: pump.generation(),
                    grid: view_core::grid::registry::GridId(grid),
                    width,
                    height,
                });
            }
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::sync::mpsc;
    use view_core::grid::registry::GridId;

    fn answer(error: Value) -> Vec<Msg> {
        let shared = PumpShared::new();
        let (tx, rx) = mpsc::sync_channel::<Msg>(4);
        let (_pump, _cutover) = shared.attach_sink(tx);
        let (writes, _unread) = mpsc::channel::<Vec<u8>>();
        let outbox = Arc::new(crate::outbox::Outbox::new(
            Box::new(std::io::sink()),
            writes,
            #[cfg(any(unix, windows))]
            None,
        ));
        let waiter = Waiter::GridRequest {
            grid: 2,
            width: 38,
            height: 18,
        };
        let generation = shared.generation();
        resolve(
            Some(waiter),
            error,
            Value::Nil,
            &Some(shared),
            &Arc::new(Mutex::new(HashMap::new())),
            &outbox,
        );
        rx.try_iter()
            .inspect(|msg| {
                assert!(
                    matches!(msg, Msg::GridRequestRefused { generation: g, .. } if *g == generation),
                    "stamped with the connection's generation: {msg:?}"
                );
            })
            .collect()
    }

    /// nvim refuses a grid request for a window outside its current tab
    /// page, and the refusal reaches the loop naming the grid and the size
    /// it asked for, so the window can ask again.
    #[test]
    fn a_refused_grid_request_reaches_the_loop_with_the_size_it_asked_for() {
        let seen = answer(Value::from("Invalid window handle: 2"));
        assert!(
            matches!(
                &seen[..],
                [Msg::GridRequestRefused {
                    grid: GridId(2),
                    width: 38,
                    height: 18,
                    ..
                }]
            ),
            "{seen:?}"
        );
    }

    /// An accepted grid request sends the loop nothing.
    #[test]
    fn an_accepted_grid_request_reaches_the_loop_as_nothing() {
        let seen = answer(Value::Nil);
        assert!(seen.is_empty(), "{seen:?}");
    }
}
