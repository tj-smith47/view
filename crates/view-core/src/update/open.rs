//! The one open path the command line, the file tree and the picker share.

use std::path::{Path, PathBuf};

use crate::model::Model;
use crate::msg::{Effect, LoanOutcome, OpenIn, ReviewOpenTarget, RpcCall, TerminalLoan};
use crate::native::open::{classify, names_a_path, OpenKind, OpenTarget};
use crate::native::picker::Picked;
use crate::native::submit_hold::hold_for_open;

/// Opens every target. Text goes to the engine in the window `how` names.
/// Pictures are collected into one batch and media into another, and
/// neither reads `how`. A remote session opens everything as text
/// ([`open_kind`]).
pub(super) fn dispatch(model: &mut Model, targets: Vec<OpenTarget>, how: OpenIn) -> Vec<Effect> {
    let sorted = sort(model, targets);
    let mut effects = Vec::new();
    for OpenTarget { path, line } in sorted.text {
        let target = Picked::File {
            path: super::path_to_wire(&path),
            line,
        };
        effects.extend(open_chosen(model, target, how));
    }
    effects.extend(super::image::open_viewer(model, sorted.images));
    effects.extend(play(model, sorted.media));
    effects
}

/// Opens the paths the command line named in the current window. A remote
/// session opens none, since the paths are on the far machine.
pub(super) fn open_paths(model: &mut Model, paths: Vec<PathBuf>) -> Vec<Effect> {
    if model.remote.is_some() {
        return Vec::new();
    }
    let targets = paths
        .into_iter()
        .map(|path| OpenTarget { path, line: None })
        .collect();
    dispatch(model, targets, OpenIn::Current)
}

/// Opens the picture or video the engine handed over. A path this session
/// opens as text is dropped: the edit [`dispatch`] answers it with fires
/// the hand-off again. A remote session opens everything as text, so a
/// stray hand-off opens nothing.
pub(super) fn handed_over(model: &mut Model, path: PathBuf) -> Vec<Effect> {
    if open_kind(model, &path) == OpenKind::Text {
        return Vec::new();
    }
    dispatch(
        model,
        vec![OpenTarget { path, line: None }],
        OpenIn::Current,
    )
}

/// The registration that hands nvim's own edit of a picture or a video to
/// [`handed_over`], or `None` when both classes are off or the session is
/// remote.
pub(super) fn handoff_call(model: &Model) -> Option<Effect> {
    let open = &model.open;
    (model.remote.is_none() && (open.image || open.media)).then_some(Effect::Rpc(
        RpcCall::RegisterOpenHandoff {
            image: open.image,
            media: open.media,
        },
    ))
}

/// Opens `target` in the window `how` names, holding the keys typed behind
/// it until nvim answers. The windows view claims go with the open, so a
/// choice made with the cursor in a sidebar never opens inside one.
pub(super) fn open_chosen(model: &mut Model, target: Picked, how: OpenIn) -> Vec<Effect> {
    let claimed = claimed(model);
    let (generation, mut effects) = hold_for_open(model);
    effects.push(Effect::Rpc(RpcCall::OpenPicked {
        target,
        how,
        claimed,
        generation,
    }));
    effects
}

/// Opens `path` with the cursor on `line`, in the window showing it or
/// where `open_target` names, on [`open_chosen`]'s terms for the keys typed
/// behind it and the windows view claims. Returns the generation the open
/// carries to nvim and the effects.
pub(super) fn open_at(
    model: &mut Model,
    path: String,
    line: Option<u32>,
    open_target: ReviewOpenTarget,
) -> (u64, Vec<Effect>) {
    let claimed = claimed(model);
    let (generation, mut effects) = hold_for_open(model);
    effects.push(Effect::Rpc(RpcCall::OpenFileAt {
        path,
        line,
        open_target,
        claimed,
        generation,
    }));
    (generation, effects)
}

/// The windows view paints a surface of its own over.
fn claimed(model: &Model) -> Vec<crate::events::WinHandle> {
    model
        .engine
        .grids()
        .native_window_claims()
        .into_iter()
        .map(|(win, _)| win)
        .collect()
}

/// The targets of one open, by the class each opens as.
#[derive(Debug, Default, PartialEq, Eq)]
struct Sorted {
    text: Vec<OpenTarget>,
    images: Vec<PathBuf>,
    media: Vec<PathBuf>,
}

/// What `path` opens as in this session. A remote session opens everything
/// as text, since the files are on the far machine.
pub(super) fn open_kind(model: &Model, path: &Path) -> OpenKind {
    if model.remote.is_some() {
        OpenKind::Text
    } else {
        classify(path, &model.open)
    }
}

fn sort(model: &Model, targets: Vec<OpenTarget>) -> Sorted {
    let mut sorted = Sorted::default();
    for target in targets {
        match open_kind(model, &target.path) {
            OpenKind::Text => sorted.text.push(target),
            OpenKind::Image => sorted.images.push(target.path),
            OpenKind::Media => sorted.media.push(target.path),
        }
    }
    sorted
}

/// Lends the terminal to the player for the whole batch of media.
fn play(model: &Model, paths: Vec<PathBuf>) -> Option<Effect> {
    (!paths.is_empty()).then(|| {
        Effect::LendTerminal(TerminalLoan::Media {
            player: model.open.player.clone(),
            paths,
            kitty_graphics: model.caps.kitty_graphics,
        })
    })
}

/// Takes the screen back from a loan, with a notice when the player was
/// missing, could not start, or failed. mpv exits 4 when it is quit by a
/// key or a signal, which is no failure.
pub(super) fn returned(model: &mut Model, outcome: LoanOutcome) -> Vec<Effect> {
    model.dirty = true;
    let notice = match outcome {
        LoanOutcome::Resumed
        | LoanOutcome::PlayerExited {
            code: None | Some(0 | 4),
        } => {
            return Vec::new();
        }
        LoanOutcome::PlayerMissing { player } if names_a_path(&player) => {
            format!("{} not found; set [media] player", player.display())
        }
        LoanOutcome::PlayerMissing { player } => {
            format!("{} not found on PATH; set [media] player", player.display())
        }
        LoanOutcome::PlayerFailed(err) => format!("the media player did not start: {err}"),
        LoanOutcome::PlayerExited { code: Some(code) } => {
            format!("the media player exited with code {code}")
        }
    };
    model.engine.record_native_notice(notice, false)
}

#[cfg(test)]
mod tests;
