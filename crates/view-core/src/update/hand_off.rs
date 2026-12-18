//! The keyboard leaving a native window through nvim.
//!
//! nvim moves its cursor out of a window when it runs the request, and view
//! learns of the move from the redraw that follows, a round trip later over
//! a remote link. Keys typed in between belong to where the cursor is going,
//! so the window gives them up the moment view asks nvim to leave it, and
//! nvim's answer to a [`RpcCall::ConfirmWindowLeave`] sent behind the
//! request gives them back when nothing moved. Keys typed before that answer
//! arrives, behind a leave that moved nothing, reach the window's scratch
//! buffer, which takes no text, and are lost.

use crate::model::{Focus, Model};
use crate::msg::{Effect, RpcCall, TabpageDestination};
use crate::native::keys::{Action, Resolved};
use crate::native::mappings::Rhs;

/// Folds the window moves `effects` ask nvim for into the focus the next key
/// reads: the first one made while a native window holds the keyboard hands
/// the keyboard to nvim and asks nvim where its cursor ended up, and a
/// request entering the window left takes the keyboard back. A request that
/// moves the cursor or closes the window it is in holds the keys behind it,
/// those among `effects` and those typed later, until nvim answers where
/// the cursor is, since nvim reads a key ahead of any request still waiting
/// to run.
pub(super) fn note_focus_hand_off(model: &mut Model, effects: &mut Vec<Effect>) {
    let mut confirm = false;
    for effect in effects.iter() {
        let Effect::Rpc(call) = effect else {
            continue;
        };
        if let RpcCall::OpenNativeWindow {
            surface,
            enter: true,
            ..
        } = call
        {
            model.engine.grids_mut().cancel_hand_off(*surface);
        }
        if model.engine.grids().native_pane_focus().is_some() && leaves_window(model, call) {
            model.engine.grids_mut().hand_off_focus();
            confirm = true;
        }
    }
    // a confirmation already among the effects closes the leaves an update
    // nested inside this one folded
    let folded = effects
        .iter()
        .rposition(|effect| matches!(effect, Effect::Rpc(RpcCall::ConfirmWindowLeave { .. })))
        .map_or(0, |at| at + 1);
    let is_barrier =
        |effect: &Effect| matches!(effect, Effect::Rpc(call) if moves_ahead_of_keys(model, call));
    let barrier = effects[folded..].iter().position(is_barrier);
    // the keys behind a leave a nested update folded are kept with it too
    let first = effects.iter().position(is_barrier);
    let mut behind = Vec::new();
    if let Some(at) = first {
        let mut next = at + 1;
        while next < effects.len() {
            if matches!(
                effects[next],
                Effect::Rpc(
                    RpcCall::Input { .. } | RpcCall::InputMouse { .. } | RpcCall::Paste { .. }
                )
            ) {
                behind.push(effects.remove(next));
            } else {
                next += 1;
            }
        }
    }
    // behind everything else the update sends, so nvim answers once a key
    // passed on after the leave has moved the cursor too
    let moved = effects
        .iter()
        .position(|effect| matches!(effect, Effect::Rpc(RpcCall::ConfirmWindowLeave { .. })))
        .map(|at| effects.remove(at))
        .is_some();
    if confirm || moved || barrier.is_some() {
        // numbered afresh where it moves, so the numbers still rise in the
        // order the requests go on the wire
        let seq = model.submit_hold.next_leave();
        if confirm {
            model.submit_hold.note_hand_off(seq);
        }
        effects.push(Effect::Rpc(RpcCall::ConfirmWindowLeave { seq }));
    }
    model.submit_hold.defer(behind);
    if barrier.is_some() {
        effects.extend(crate::native::submit_hold::hold_for_leave(model));
    }
}

/// Whether `call` goes to nvim as a request that moves the cursor to
/// another window, or closes the window the cursor is in, so a key sent
/// behind it would be read first. A window command typed as keys is read
/// in order with the keys behind it, and an entry into a surface's window
/// holds them on its own (`submit_hold::hold_for_window`).
fn moves_ahead_of_keys(model: &Model, call: &RpcCall) -> bool {
    match call {
        RpcCall::FocusPreviousWindow
        | RpcCall::MoveWindowToTabpage { .. }
        | RpcCall::SelectTab { .. }
        | RpcCall::SelectBuffer { .. }
        | RpcCall::ShowReport { .. } => true,
        RpcCall::CloseNativeWindow { win } => {
            let grids = model.engine.grids();
            grids
                .cursor_grid()
                .and_then(|grid| grids.window_handle(grid))
                .is_some_and(|cursor| cursor.0 == *win)
        }
        _ => false,
    }
}

/// Whether `call`, made from a native window, may move nvim's cursor to
/// another window. Every call is named, so one added to [`RpcCall`] is
/// placed on one side or the other before it compiles.
fn leaves_window(model: &Model, call: &RpcCall) -> bool {
    match call {
        RpcCall::FocusPreviousWindow
        | RpcCall::MoveWindowToTabpage { .. }
        | RpcCall::SelectTab { .. }
        | RpcCall::SelectBuffer { .. }
        | RpcCall::ShowReport { .. } => true,
        // asked for by a path that cannot tell whether the keys it sends
        // leave: a user's own mapping passed on from the window
        RpcCall::ConfirmWindowLeave { .. } => true,
        RpcCall::OpenNativeWindow { surface, enter, .. } => {
            *enter && model.engine.grids().native_pane_focus() != Some(*surface)
        }
        RpcCall::Input { notation } => {
            (notation.starts_with("<C-w>") && !resizes_only(notation)) || moves_tiles(notation)
        }
        RpcCall::InputMouse { action, grid, .. } => {
            action == "press" && model.engine.grids().cursor_grid() != Some(*grid)
        }
        // the open holds the keys typed behind it until nvim answers where
        // the file landed (`submit_hold::note_open_answered`)
        RpcCall::OpenPicked { .. }
        | RpcCall::OpenFileAt { .. }
        // a window closed is released at once, which already hands the
        // keyboard back
        | RpcCall::CloseNativeWindow { .. }
        | RpcCall::TryResize { .. }
        | RpcCall::TryResizeGrid { .. }
        | RpcCall::Paste { .. }
        | RpcCall::SetUiExt { .. }
        | RpcCall::SetFocus { .. }
        | RpcCall::HoldOption { .. }
        | RpcCall::ReleaseOption { .. }
        | RpcCall::HoldWindowOption { .. }
        | RpcCall::HoldNotify
        | RpcCall::Notify { .. }
        | RpcCall::UiAttach { .. }
        | RpcCall::GetDefaultHl { .. }
        | RpcCall::GetAccentHl { .. }
        | RpcCall::Colorscheme { .. }
        | RpcCall::RegisterOpenHandoff { .. }
        | RpcCall::ProbeSwapRecovery { .. }
        | RpcCall::Redraw
        // the session ends, so no window is left to leave
        | RpcCall::Detach
        | RpcCall::ClaimStdoutTty
        | RpcCall::Takeover { .. }
        | RpcCall::RegisterMappings { .. }
        | RpcCall::RegisterBridge { .. }
        | RpcCall::RestoreLineReport { .. }
        | RpcCall::RegisterClipboard { .. }
        | RpcCall::ListBuffers { .. }
        | RpcCall::ListFarTree { .. }
        | RpcCall::ListFarFiles { .. }
        | RpcCall::FarGrep { .. }
        | RpcCall::FarPreviewWindow { .. }
        | RpcCall::FarGitStatus { .. }
        | RpcCall::FarCreateFile { .. }
        | RpcCall::FarDeleteFile { .. }
        | RpcCall::FlushReplay { .. }
        | RpcCall::ReplayBlocking { .. }
        | RpcCall::PreviewBufferWindow { .. }
        | RpcCall::ReadFloatRows { .. }
        | RpcCall::ScanFloats
        | RpcCall::CloseFloat { .. }
        | RpcCall::SetWindowSize { .. }
        | RpcCall::SpreadWindowSize { .. }
        | RpcCall::ZoomWindow { .. }
        | RpcCall::EvenOutZoom { .. }
        | RpcCall::ForgetZoom { .. }
        | RpcCall::ForgetResize { .. }
        | RpcCall::FitWindow { .. }
        | RpcCall::FitEntered { .. }
        | RpcCall::SetFitActive { .. }
        | RpcCall::RenameFile { .. }
        | RpcCall::TreeCreatePrompt { .. }
        | RpcCall::TreeRenamePrompt { .. }
        | RpcCall::TreeDeleteConfirm { .. }
        | RpcCall::BufSetText { .. }
        | RpcCall::BufAttach { .. }
        | RpcCall::LoadHidden { .. }
        | RpcCall::ReleaseHidden { .. }
        | RpcCall::BufDetach { .. }
        | RpcCall::ReviewShow { .. }
        | RpcCall::ReviewClear { .. }
        | RpcCall::ReviewRefit { .. }
        | RpcCall::AiFsRead { .. }
        | RpcCall::AiFsWrite { .. }
        | RpcCall::Checktime { .. }
        | RpcCall::ChecktimeShown { .. } => false,
    }
}

/// Whether `notation` is a run of whole window commands that each resize
/// windows and leave the cursor where it is (`<C-w>=`, `<C-w>3_`,
/// `<C-w><lt>`), each with or without a count. A lone `<C-w>` is not: the
/// key that follows it is still to come.
fn resizes_only(notation: &str) -> bool {
    let mut commands = notation.split("<C-w>");
    commands.next() == Some("")
        && commands.all(|command| {
            let follower = command.trim_start_matches(|c: char| c.is_ascii_digit());
            follower == "<C-_>"
                || matches!(
                    crate::native::keys::notation_char(follower),
                    Some('_' | '|' | '=' | '+' | '-' | '<' | '>')
                )
        })
}

/// Whether `notation` is a desktop chord nvim answers with window or tabpage
/// keys of its own, which a surface passes on whole.
fn moves_tiles(notation: &str) -> bool {
    crate::native::chords::desktop_chords().iter().any(|chord| {
        matches!(chord.rhs, Rhs::Keys(_))
            && (chord.with_super == notation || chord.with_alt == notation)
    })
}

/// The window commands a window of view's own refuses: each splits the
/// window, and the new window shows the surface's scratch buffer, or a
/// file, in a window no surface owns.
const SPLITS: [&str; 21] = [
    "s", "S", "<C-s>", "v", "<C-v>", "n", "<C-n>", "^", "<C-^>", "<C-6>", "]", "<C-]>", "f",
    "<C-f>", "F", "i", "<C-i>", "<Tab>", "d", "<C-d>", "}",
];

/// The `<C-w>g` commands a window of view's own refuses, on [`SPLITS`]'s
/// grounds.
const G_SPLITS: [&str; 3] = ["]", "<C-]>", "}"];

/// A `<C-w>` prefix held in a window of view's own while it waits for more
/// keys: the count typed after `<C-w>`, and whether `g` followed it.
fn held_prefix(chord: &str) -> Option<(&str, bool)> {
    let rest = chord.strip_prefix("<C-w>")?;
    let (count, g) = match rest.strip_suffix('g') {
        Some(count) => (count, true),
        None => (rest, false),
    };
    let held = (g || !count.is_empty()) && count.bytes().all(|byte| byte.is_ascii_digit());
    held.then_some((count, g))
}

/// What `notation` does when it follows a `<C-w>` prefix held in a window
/// of view's own (a count, or `g`), or `None` when no such prefix is held.
pub(super) fn held_window_key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    let chord = model.pending_chord.take()?;
    let Some((count, g)) = held_prefix(&chord) else {
        model.pending_chord = Some(chord);
        return None;
    };
    let count = count.to_string();
    Some(if g {
        window_g_command(model, &count, notation)
    } else {
        counted_window_command(model, &count, notation)
    })
}

/// What the window command `<C-w>` then `follower` does from a window of
/// view's own (see [`counted_window_command`]).
pub(super) fn window_command(model: &mut Model, follower: &str) -> Vec<Effect> {
    counted_window_command(model, "", follower)
}

/// What `<C-w>`, the typed `count`, then `follower` does from a window of
/// view's own. A digit extends the count and `g` waits for its third key,
/// both held until the command is complete, since nvim would run a split
/// the moment it arrived. A follower view's own key bindings answer behind
/// `<C-w>` runs here, its resize stepped `count` times. `T` moves the
/// window to a new tabpage, which keeps it the surface's, after the
/// current tabpage or before tabpage `count`, as nvim places it.
/// [`SPLITS`] drop the whole command; every other follower goes to nvim
/// behind the prefix and the count.
fn counted_window_command(model: &mut Model, count: &str, follower: &str) -> Vec<Effect> {
    model.pending_chord = None;
    let digit = follower.len() == 1
        && follower
            .bytes()
            .all(|byte| byte.is_ascii_digit() && (byte != b'0' || !count.is_empty()));
    if digit {
        model.pending_chord = Some(format!("<C-w>{count}{follower}"));
        return Vec::new();
    }
    // a count too long for a `u32` asks for more steps than any share has
    let steps = if count.is_empty() {
        1
    } else {
        count.parse().unwrap_or(u32::MAX)
    };
    match model.key_bindings.resolve(Some("<C-w>"), follower) {
        Some(Resolved::Act(Action::Resize(direction))) => {
            return match model.focus() {
                Focus::Pane(surface) => {
                    super::resize::step_sidebar(model, surface, direction.widens(), steps)
                }
                _ => Vec::new(),
            };
        }
        Some(Resolved::Act(Action::ResizeMode)) => return super::resize::enter(model),
        _ => {}
    }
    match follower {
        "T" => {
            let destination = if count.is_empty() {
                TabpageDestination::NewAfterCurrent
            } else {
                TabpageDestination::NewBefore(steps)
            };
            super::surfaces::window_to_tabpage(model, destination)
        }
        "g" => {
            model.pending_chord = Some(format!("<C-w>{count}g"));
            Vec::new()
        }
        follower if SPLITS.contains(&follower) => Vec::new(),
        follower => inputs(count, &[follower]),
    }
}

/// What `<C-w>`, the typed `count`, `g`, then `third` does from a window of
/// view's own: nothing for [`G_SPLITS`], and the keys to nvim otherwise.
fn window_g_command(model: &mut Model, count: &str, third: &str) -> Vec<Effect> {
    model.pending_chord = None;
    if G_SPLITS.contains(&third) {
        return Vec::new();
    }
    inputs(count, &["g", third])
}

/// `<C-w>`, each digit of `count`, then `keys`.
fn window_keys<'a>(count: &'a str, keys: &'a [&'a str]) -> impl Iterator<Item = &'a str> {
    let digits = count.char_indices().map(|(at, _)| &count[at..=at]);
    std::iter::once("<C-w>")
        .chain(digits)
        .chain(keys.iter().copied())
}

/// [`window_keys`] as one nvim input, so [`leaves_window`] reads the whole
/// command and a resize from a window of view's own keeps the keyboard.
fn inputs(count: &str, keys: &[&str]) -> Vec<Effect> {
    vec![Effect::Rpc(RpcCall::Input {
        notation: window_keys(count, keys).collect(),
    })]
}

/// nvim's answer, naming `win`, to the newest `ConfirmWindowLeave` sent.
#[cfg(test)]
pub(crate) fn answer_newest_leave(
    model: &mut Model,
    win: Option<crate::events::WinHandle>,
) -> Vec<Effect> {
    let seq = model.submit_hold.newest_leave();
    super::update(
        model,
        crate::msg::Msg::WindowLeft {
            win,
            seq,
            generation: None,
        },
    )
}

#[cfg(test)]
mod tests;
