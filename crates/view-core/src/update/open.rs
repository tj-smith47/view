//! The one open path the command line, the file tree and the picker share.

use std::path::{Path, PathBuf};

use crate::model::Model;
use crate::msg::{Effect, LoanOutcome, OpenIn, ReviewOpenTarget, RpcCall, TerminalLoan};
use crate::native::open::{classify, MediaMode, OpenKind, OpenTarget};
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

/// Opens the picture or video the engine handed over. A tile it opens holds
/// paint over the redraw of the window the edit was made in until that
/// window shows its own buffer again. A path this session opens as text is
/// dropped: the edit [`dispatch`] answers it with fires the hand-off again.
/// A remote session opens everything as text, so a stray hand-off opens
/// nothing.
pub(super) fn handed_over(model: &mut Model, path: PathBuf) -> Vec<Effect> {
    if open_kind(model, &path) == OpenKind::Text {
        return Vec::new();
    }
    let mut effects = dispatch(
        model,
        vec![OpenTarget { path, line: None }],
        OpenIn::Current,
    );
    // a player lent the terminal draws over the window itself
    if super::image::viewer(model).is_some() || super::media::media(model).is_some() {
        effects.extend(super::tile_settle::hold_handed_over(model));
    }
    effects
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

/// The start every notice that the tile is unavailable shares, which keeps
/// one of them standing at a time.
pub(super) const PANE_UNAVAILABLE_FAMILY: &str = "Playing media inside a pane needs libmpv, ";

/// The rest of that notice.
const PLAYING_FULL_SCREEN: &str = "The media plays full screen. Set [media] mode to choose.";

/// Plays the whole batch of media in one run: in the media tile where
/// `[media] mode` and this build allow it, and otherwise with the terminal
/// lent to the player. `auto` uses the tile only for the default player,
/// and `pane` without the tile says why it lends the terminal, once while
/// the notice stands. A replay plays nothing, and an open while a replay
/// drains plays nothing, and says so once the person has sent input since
/// the drain began.
fn play(model: &mut Model, paths: Vec<PathBuf>) -> Vec<Effect> {
    // a replayed open was heard when the person opened it
    if paths.is_empty() || model.dvr.replaying() {
        return Vec::new();
    }
    // one nvim hands over now may be a replayed input too, and cannot be
    // told from a person's, so it is refused the way a review command is;
    // it is said only once the person has sent input of their own, since
    // a replayed open was heard when it was recorded
    if model.dvr.draining() {
        if !model.dvr.live_input_while_draining() {
            return Vec::new();
        }
        model.dirty = true;
        return model.engine.record_native_notice_once(
            super::dvr::MEDIA_DRAIN_FAMILY,
            super::dvr::MEDIA_DRAIN_NOTICE.to_owned(),
        );
    }
    let mode = model.open.media_mode;
    if mode.plays_in_tile(model.media_pane_available, &model.open.player) {
        return super::media::open_media(model, paths);
    }
    let mut effects = if mode == MediaMode::Pane {
        pane_unavailable(model, None)
    } else {
        Vec::new()
    };
    effects.push(lend_media(model, paths));
    effects
}

/// Tells a person whose `[media] mode = "pane"` the tile cannot honour that
/// the media plays full screen, with the loader's reason when libmpv is there
/// and did not load. Nothing is said while such a notice stands, so the
/// reason is not reworded away by the next open.
pub(super) fn pane_unavailable(model: &mut Model, why: Option<&str>) -> Vec<Effect> {
    let standing = model.engine.messages.entries.iter().any(|entry| {
        entry.is_native()
            && entry
                .content()
                .first()
                .is_some_and(|(_, line)| line.starts_with(PANE_UNAVAILABLE_FAMILY))
    });
    if standing {
        return Vec::new();
    }
    let text = match why {
        Some(why) => {
            format!("{PANE_UNAVAILABLE_FAMILY}which did not load ({why}). {PLAYING_FULL_SCREEN}")
        }
        None => format!("{PANE_UNAVAILABLE_FAMILY}which is not installed. {PLAYING_FULL_SCREEN}"),
    };
    model
        .engine
        .record_native_notice_once(PANE_UNAVAILABLE_FAMILY, text)
}

/// Lends the terminal to `[media] player` for `paths`.
pub(super) fn lend_media(model: &Model, paths: Vec<PathBuf>) -> Effect {
    Effect::LendTerminal(TerminalLoan::Media {
        player: model.open.player.clone(),
        paths,
        kitty_graphics: model.caps.kitty_graphics,
    })
}

/// Takes the screen back from a loan, with a notice when the player was
/// missing, could not start, or failed.
pub(super) fn returned(model: &mut Model, outcome: LoanOutcome) -> Vec<Effect> {
    model.dirty = true;
    match loan_notice(outcome) {
        Some(notice) => model.engine.record_native_notice(notice, false),
        None => Vec::new(),
    }
}

/// What a person is told about how a player's run ended, or `None` when it
/// ended as asked. mpv exits 4 when it is quit by a key or a signal, which
/// is no failure.
pub(super) fn loan_notice(outcome: LoanOutcome) -> Option<String> {
    Some(match outcome {
        LoanOutcome::Resumed
        | LoanOutcome::PlayerExited {
            code: None | Some(0 | 4),
        } => {
            return None;
        }
        LoanOutcome::PlayerMissing { player } => {
            crate::native::open::missing_player_notice(&player)
        }
        LoanOutcome::PlayerFailed(err) => format!("The media player did not start: {err}."),
        LoanOutcome::PaneUnavailable(why) => {
            format!("{PANE_UNAVAILABLE_FAMILY}, and it did not load ({why}).")
        }
        LoanOutcome::PlayerExited { code: Some(code) } => {
            format!("The media player exited with code {code}.")
        }
    })
}

#[cfg(test)]
mod tests;
