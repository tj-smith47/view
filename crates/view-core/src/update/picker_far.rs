//! The picker in a remote session: its Files corpus, its live grep and the
//! preview of a file no buffer holds all come from the engine on the far
//! host, since this machine's disk holds none of the files the far editor
//! opens.

use crate::model::Model;
use crate::msg::{Effect, FarGrepFailure, RpcCall};
use crate::native::picker::{PickerItem, PickerState, Source};

/// The source a picker verb names: one of the far host's in a remote
/// session, rooted at [`Model::remote_root`]; one of `model.cwd`
/// otherwise. `None` for a verb that is
/// none of the picker's own.
pub(super) fn source_for_verb(model: &Model, verb: &str) -> Option<Source> {
    let Some(_) = &model.remote else {
        return super::surfaces::picker_source_for_verb(verb, &model.cwd);
    };
    let root = model.remote_root.clone().unwrap_or_default();
    match verb {
        "files" => Some(Source::FarFiles { root }),
        "buffers" => Some(Source::Buffers),
        "grep" => Some(Source::FarGrep { root }),
        _ => None,
    }
}

/// What a newly opened session over `source` asks first, at `generation`:
/// the engine's buffer list, the far listing, or an empty query the
/// matcher answers from its own walk.
pub(super) fn first_query(source: &Source, generation: u64) -> Effect {
    match source {
        Source::Buffers => Effect::Rpc(RpcCall::ListBuffers { generation }),
        Source::FarFiles { root } => Effect::Rpc(RpcCall::ListFarFiles {
            generation,
            root: root.clone(),
        }),
        _ => Effect::PickerQuery {
            generation,
            needle: String::new(),
            source: source.clone(),
            resolved: None,
        },
    }
}

/// What one query edit asks, at `generation`: the matcher filters what it
/// holds, and a far grep also starts the search on the far host, ending
/// the one the previous query started there.
pub(super) fn query(p: &PickerState, generation: u64) -> Vec<Effect> {
    let mut effects = vec![Effect::PickerQuery {
        generation,
        needle: p.query().to_string(),
        source: p.source().clone(),
        resolved: None,
    }];
    if let Source::FarGrep { root } = p.source() {
        effects.push(Effect::Rpc(RpcCall::FarGrep {
            generation,
            root: root.clone(),
            needle: p.query().to_string(),
        }));
    }
    effects
}

/// What closing a session over `source` owes: the matcher drops it, and a
/// far grep still running on the far host is ended.
pub(super) fn close(source: &Source) -> Vec<Effect> {
    let mut effects = vec![Effect::PickerClose];
    if let Source::FarGrep { root } = source {
        effects.push(Effect::Rpc(RpcCall::FarGrep {
            generation: 0,
            root: root.clone(),
            needle: String::new(),
        }));
    }
    effects
}

/// Seeds the open Files session with the far listing it asked for when it
/// opened, matched against whatever has been typed since, or says its root
/// does not exist. The absolute root the far host resolved becomes
/// [`Model::remote_root`].
pub(super) fn on_files(
    model: &mut Model,
    generation: u64,
    root: String,
    items: Vec<PickerItem>,
    truncated: bool,
    missing: bool,
) -> Vec<Effect> {
    let host = model.remote.clone().unwrap_or_default();
    let Some(p) = model
        .picker_mut()
        .filter(|p| matches!(p.source(), Source::FarFiles { .. }))
        .filter(|p| p.opened_generation() == generation)
    else {
        return Vec::new();
    };
    if missing {
        p.set_far_missing(crate::native::tree::far_missing_line(&host, &root));
    }
    p.resolve_far_root(root.clone());
    p.set_corpus_cut(truncated);
    let effect = Effect::PickerQuery {
        generation: p.generation(),
        needle: p.query().to_string(),
        source: p.source().clone(),
        resolved: Some(items),
    };
    model.remote_root = Some(root);
    model.dirty = true;
    vec![effect]
}

/// Adds one batch of the far search's matches to the query that asked for
/// them, and says once per session why a far search could not search. A
/// batch for a query since edited is dropped.
pub(super) fn on_grep(
    model: &mut Model,
    generation: u64,
    root: String,
    items: Vec<PickerItem>,
    failure: Option<Box<FarGrepFailure>>,
) -> Vec<Effect> {
    let host = model.remote.clone().unwrap_or_default();
    let Some(p) = model
        .picker_mut()
        .filter(|p| matches!(p.source(), Source::FarGrep { .. }))
        .filter(|p| p.generation() == generation)
    else {
        return Vec::new();
    };
    if matches!(failure.as_deref(), Some(FarGrepFailure::Missing)) {
        p.set_far_missing(crate::native::tree::far_missing_line(&host, &root));
        model.dirty = true;
        return Vec::new();
    }
    p.resolve_far_root(root);
    let tell = failure.filter(|_| p.first_far_failure());
    let mut effects = Vec::new();
    if !items.is_empty() {
        effects.push(Effect::PickerQuery {
            generation,
            needle: p.query().to_string(),
            source: p.source().clone(),
            resolved: Some(items),
        });
    }
    if let Some(notice) = tell.and_then(|failure| failure_notice(&host, &failure)) {
        model.dirty = true;
        effects.extend(model.engine.record_native_notice(notice, false));
    }
    effects
}

/// The notice for a far search on `host` that could not search, or `None`
/// for a root that does not exist, which the list itself says in place of
/// results.
fn failure_notice(host: &str, failure: &FarGrepFailure) -> Option<String> {
    match failure {
        FarGrepFailure::NoProgram(tried) => Some(format!(
            "view: live grep on {host} could not start a search (tried {})",
            tried.join(", ")
        )),
        FarGrepFailure::Failed {
            program,
            code,
            stderr,
        } => Some(
            match stderr.lines().map(str::trim).find(|l| !l.is_empty()) {
                Some(line) => format!("view: live grep on {host} failed: {line}"),
                None => format!("view: live grep on {host} failed: {program} exited {code}"),
            },
        ),
        FarGrepFailure::Missing => None,
    }
}

/// What reads the preview of a file no buffer holds: the far host's copy
/// in a remote session, this machine's otherwise.
pub(super) fn preview_fallback(
    model: &Model,
    generation: u64,
    path: String,
    first_line: u64,
    line_count: u64,
) -> Effect {
    if model.remote.is_some() {
        Effect::Rpc(RpcCall::FarPreviewWindow {
            generation,
            path,
            first_line,
            line_count,
        })
    } else {
        Effect::PickerPreviewFallbackWindow {
            generation,
            path,
            first_line,
            line_count,
        }
    }
}

#[cfg(test)]
mod tests;
