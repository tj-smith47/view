//! The browser tile: opening it on an address, the keys and clicks it
//! answers, and what the browser says back.

use crate::model::{LiveFrame, Model, OverlayKind};
use crate::msg::{BrowserCall, BrowserScroll, Effect, MouseInput, RpcCall};
use crate::native::browser_view::{admit_url, BrowseMode, BrowserState, HintStep, HintTarget};
use crate::native::geometry::{NativeSurface, OverlayBox, OverlayRect};
use crate::native::keys::canonical;

/// What one browser key does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserAction {
    /// Scrolls the page.
    Scroll(BrowserScroll),
    /// Sends every key after it to the page until `<Esc>`.
    Insert,
    /// Labels every link, button and field on screen; typing a label
    /// clicks it.
    Hints,
    /// Types an address on the tile's bottom edge, opened with `<CR>`.
    Open,
    /// Moves through the page history, back when negative.
    History(i8),
    /// Loads the page again.
    Reload,
    /// Copies the page's address.
    Yank,
    /// Stops the browser and closes the tile.
    Close,
    /// Goes back to the previous window from a tile in a window of its own,
    /// and closes a floating one.
    Leave,
}

/// Every key the browser tile answers in normal mode, what it does, and how
/// it reads in `docs/keymaps.md`. [`browser_key`] dispatches from it. A
/// doubled key (`gg`, `yy`) is two presses of one key.
pub(crate) const BROWSER_KEYS: &[(&str, BrowserAction, &str)] = &[
    (
        "j",
        BrowserAction::Scroll(BrowserScroll::Lines(1)),
        "scroll down",
    ),
    (
        "k",
        BrowserAction::Scroll(BrowserScroll::Lines(-1)),
        "scroll up",
    ),
    (
        "<C-d>",
        BrowserAction::Scroll(BrowserScroll::HalfPages(1)),
        "scroll half a screen down",
    ),
    (
        "<C-u>",
        BrowserAction::Scroll(BrowserScroll::HalfPages(-1)),
        "scroll half a screen up",
    ),
    (
        "gg",
        BrowserAction::Scroll(BrowserScroll::Top),
        "scroll to the top of the page",
    ),
    (
        "G",
        BrowserAction::Scroll(BrowserScroll::Bottom),
        "scroll to the bottom of the page",
    ),
    (
        "f",
        BrowserAction::Hints,
        "show a label over every link, button and field on screen; type a label to click it",
    ),
    (
        "i",
        BrowserAction::Insert,
        "type into the page: every key goes to it until `<Esc>`",
    ),
    (
        "o",
        BrowserAction::Open,
        "open an address, typed on the tile's bottom edge and opened with `<CR>`",
    ),
    ("H", BrowserAction::History(-1), "go back a page"),
    ("L", BrowserAction::History(1), "go forward a page"),
    ("r", BrowserAction::Reload, "load the page again"),
    (
        "yy",
        BrowserAction::Yank,
        "copy the page's address, to the system clipboard and over OSC 52",
    ),
    ("q", BrowserAction::Close, "close the browser"),
    (
        "<Esc>",
        BrowserAction::Leave,
        "close the browser, or in a window of its own go back to the window you came from",
    ),
];

/// Lines one wheel notch scrolls the page.
const WHEEL_LINES: i32 = 3;

/// Answers `:View browser <verb>`: `open <address>`, `focus` (or nothing),
/// and `close`. With `[browser] enabled = false` every form answers a
/// notice.
pub(super) fn invoke(model: &mut Model, verb: &str) -> Vec<Effect> {
    if !model.browser.enabled {
        return notice(
            model,
            "view: the browser is off; set [browser] enabled = true in view.toml to use it"
                .to_owned(),
        );
    }
    let verb = verb.trim();
    let (word, rest) = verb.split_once(char::is_whitespace).unwrap_or((verb, ""));
    match word {
        "" | "focus" => focus(model),
        "open" if rest.trim().is_empty() => {
            let home = model.browser.home.clone();
            open(model, &home)
        }
        "open" => open(model, rest),
        "close" => close_browser(model),
        _ => notice(
            model,
            "view: :View browser takes open <address>, focus or close".to_owned(),
        ),
    }
}

/// Opens `typed` in the tile, starting a browser when none is open and
/// sending the open one there otherwise, and moves the keyboard to the
/// tile when it does not hold it. An address [`admit_url`] refuses opens nothing and says why.
fn open(model: &mut Model, typed: &str) -> Vec<Effect> {
    let url = match admit_url(typed) {
        Ok(url) => url,
        Err(why) => return notice(model, why.to_string()),
    };
    let Some(state) = browser_mut(model) else {
        return start(model, url);
    };
    state.navigate(url.clone());
    let generation = state.generation();
    model.dirty = true;
    let mut effects = vec![Effect::Browser(BrowserCall::Navigate { generation, url })];
    if !holds_keyboard(model) {
        effects.extend(enter(model));
    }
    effects
}

/// Moves the keyboard to the tile, opening it on `[browser] home` when it
/// is not open.
fn focus(model: &mut Model) -> Vec<Effect> {
    if browser(model).is_none() {
        let home = model.browser.home.clone();
        return open(model, &home);
    }
    enter(model)
}

/// Enters the open tile's window, or raises a floating one to the top of
/// the stack, under a prompt standing there.
fn enter(model: &mut Model) -> Vec<Effect> {
    if model.surfaces.windowed(NativeSurface::Browser) {
        return vec![Effect::Rpc(super::surfaces::open_native_window(
            model,
            NativeSurface::Browser,
            true,
        ))];
    }
    let state = model.close_browser_tile();
    restore_floating(model, state);
    Vec::new()
}

/// Puts a tile on the stack for `url` and starts its browser. In a window
/// of its own the window opens.
fn start(model: &mut Model, url: String) -> Vec<Effect> {
    let mut state = BrowserState::open(url.clone());
    let generation = state.generation();
    let dark = crate::theme::Theme::dark_background(model.engine.hl());
    let _ = state.note_scheme(dark);
    if let Some(tree) = model.tree_mut() {
        tree.close_hover();
    }
    place(model, state);
    let px = tile_px(model);
    let cells = page_cells(model);
    if let Some(state) = browser_mut(model) {
        let _ = state.note_size(px, cells);
    }
    let mut effects = vec![Effect::Browser(BrowserCall::Start {
        generation,
        url,
        px,
        cells,
        dark,
    })];
    model.dirty = true;
    if model.surfaces.windowed(NativeSurface::Browser) {
        effects.push(Effect::Rpc(super::surfaces::open_native_window(
            model,
            NativeSurface::Browser,
            true,
        )));
    }
    effects
}

fn is_tile(kind: &OverlayKind) -> bool {
    matches!(kind, OverlayKind::Browser(_))
}

/// The cells the page stands in, columns then rows.
fn page_cells(model: &Model) -> (u16, u16) {
    page_area(model).map_or((0, 0), |area| (area.width, area.height))
}

/// The pixels the browser draws its page at.
fn tile_px(model: &Model) -> (u32, u32) {
    let cells = page_area(model).map(|area| (u32::from(area.width), u32::from(area.height)));
    super::media::cells_px(model, cells)
}

/// Puts the tile on top of the stack, or under the prompt on top of it,
/// which keeps the keyboard.
fn place(model: &mut Model, state: BrowserState) {
    let geometry = tile_box(model);
    let prompt_is_topmost = matches!(
        model.overlays().last().map(|overlay| &overlay.kind),
        Some(OverlayKind::Prompt(_))
    );
    if prompt_is_topmost {
        model.insert_overlay_beneath_top(geometry, OverlayKind::Browser(state));
    } else {
        model.push_overlay(geometry, OverlayKind::Browser(state));
    }
    model.dirty = true;
}

/// The share of the terminal a floating tile covers.
fn tile_box(model: &Model) -> OverlayBox {
    let size = model.surfaces.layout(NativeSurface::Browser).size;
    OverlayBox::new(size, size)
}

/// Tells the browser the tile's size when it differs from the size it was
/// last told.
pub(super) fn resize(model: &mut Model) -> Option<Effect> {
    browser(model)?;
    let px = tile_px(model);
    let cells = page_cells(model);
    let state = browser_mut(model)?;
    state.note_size(px, cells).then(|| {
        Effect::Browser(BrowserCall::Resize {
            generation: state.generation(),
            px,
            cells,
        })
    })
}

/// Tells the browser view's theme turned dark or light, when the tile is
/// open and the theme's background is known and differs from the one it
/// was last told. A background no longer known tells it nothing.
pub(super) fn follow_scheme(model: &mut Model) -> Option<Effect> {
    browser(model)?;
    let dark = crate::theme::Theme::dark_background(model.engine.hl())?;
    let state = browser_mut(model)?;
    state.note_scheme(Some(dark)).then(|| {
        Effect::Browser(BrowserCall::Scheme {
            generation: state.generation(),
            dark,
        })
    })
}

/// Takes a floating tile off the stack with its browser still running, for
/// [`restore_floating`] to put back.
pub(super) fn take_floating(model: &mut Model) -> Option<BrowserState> {
    if model.surfaces.windowed(NativeSurface::Browser) {
        return None;
    }
    let mut state = model.close_browser_tile()?;
    state.leave_hints();
    Some(state)
}

/// Puts back on top of the stack, under a prompt standing there, a tile
/// [`take_floating`] took.
pub(super) fn restore_floating(model: &mut Model, state: Option<BrowserState>) {
    if let Some(state) = state {
        place(model, state);
    }
}

/// Whether the tile holds the keyboard and takes every key as text: the
/// page's in insert mode, and the address's while one is typed.
pub(super) fn takes_text(model: &Model) -> bool {
    holds_keyboard(model)
        && browser(model)
            .is_some_and(|state| matches!(state.mode(), BrowseMode::Insert | BrowseMode::Address))
}

/// Leaves hint mode before a key it lets through as normal mode reads it:
/// `:` and a window command.
pub(super) fn pass_hints(model: &mut Model, notation: &str) {
    if notation != ":" && notation != "<C-w>" {
        return;
    }
    if let Some(state) = browser_mut(model).filter(|state| state.mode() == BrowseMode::Hints) {
        state.leave_hints();
        model.dirty = true;
    }
}

/// Ends hint mode once the tile no longer holds the keyboard, whatever
/// took it: the cursor moving to another window, another float raised
/// over the tile, or the tile going. Then tells the browser hint mode has
/// ended, once for each request, so it lets go of what it kept for it.
/// Run after every update.
pub(super) fn settle_hints(model: &mut Model) -> Option<Effect> {
    browser(model)?;
    let holds = holds_keyboard(model);
    let state = browser_mut(model)?;
    let mut dirty = false;
    if !holds && state.mode() == BrowseMode::Hints {
        state.leave_hints();
        dirty = true;
    }
    let ended = state.take_ended_hints().then(|| {
        Effect::Browser(BrowserCall::HintsEnded {
            generation: state.generation(),
        })
    });
    model.dirty |= dirty;
    ended
}

/// Whether the tile holds the keyboard: its window has the cursor, or it
/// is the float that takes keys.
fn holds_keyboard(model: &Model) -> bool {
    if model.surfaces.windowed(NativeSurface::Browser) {
        return model.focus() == crate::model::Focus::Pane(NativeSurface::Browser);
    }
    model
        .focused_overlay()
        .is_some_and(|overlay| is_tile(&overlay.kind))
}

/// Takes a paste for the tile holding the keyboard: into the page as text
/// in insert mode, into the address being typed while one is typed, and
/// `None` in normal mode.
pub(super) fn paste(model: &mut Model, text: &str) -> Option<Vec<Effect>> {
    if !holds_keyboard(model) {
        return None;
    }
    let state = browser_mut(model)?;
    match state.mode() {
        BrowseMode::Insert => Some(vec![Effect::Browser(BrowserCall::Text {
            generation: state.generation(),
            text: text.to_owned(),
        })]),
        BrowseMode::Address => {
            state.paste_address(text);
            model.dirty = true;
            Some(Vec::new())
        }
        BrowseMode::Normal | BrowseMode::Hints => None,
    }
}

/// Answers `notation` for the tile holding the keyboard, in either
/// placement, or `None` for a key it does not answer.
///
/// In insert mode every key but `<Esc>` goes to the page, while an address
/// is typed every key edits it, and while labels stand every key is read
/// by [`hint_key`]. In normal mode, in a window of its
/// own, window commands are the picture viewer's (see
/// [`super::image::pane_chord`]), and the first key of a doubled one waits
/// for the second, an `<Esc>` after it dropping it alone.
pub(super) fn browser_key(model: &mut Model, notation: &str) -> Option<Vec<Effect>> {
    let state = browser_mut(model)?;
    let generation = state.generation();
    if state.mode() == BrowseMode::Address {
        return Some(address_key(model, notation));
    }
    if state.mode() == BrowseMode::Hints {
        return Some(hint_key(model, notation));
    }
    if state.mode() == BrowseMode::Insert {
        if notation == "<Esc>" {
            let _ = state.set_mode(BrowseMode::Normal);
            model.dirty = true;
            return Some(Vec::new());
        }
        return Some(vec![Effect::Browser(BrowserCall::Key {
            generation,
            notation: notation.to_owned(),
        })]);
    }
    let armed = state.take_pending();
    if armed.is_some() && notation == "<Esc>" {
        return Some(Vec::new());
    }
    let windowed = model.surfaces.windowed(NativeSurface::Browser);
    if windowed && notation != "<Esc>" {
        if let Some(effects) = super::image::pane_chord(model, NativeSurface::Browser, notation) {
            return Some(effects);
        }
    }
    let typed = canonical(notation);
    let key = match armed {
        Some(first) if typed.chars().eq([first]) => format!("{first}{first}"),
        _ => typed,
    };
    let Some(action) = action(&key) else {
        let mut chars = key.chars();
        let (Some(first), None) = (chars.next(), chars.next()) else {
            return None;
        };
        action(&format!("{first}{first}"))?;
        browser_mut(model)?.arm(first);
        return Some(Vec::new());
    };
    Some(act(model, action, windowed, generation))
}

/// The action [`BROWSER_KEYS`] gives `key`, already canonical.
fn action(key: &str) -> Option<BrowserAction> {
    BROWSER_KEYS
        .iter()
        .find(|(spelled, ..)| *spelled == key || canonical(spelled) == key)
        .map(|&(_, action, _)| action)
}

fn act(model: &mut Model, action: BrowserAction, windowed: bool, generation: u64) -> Vec<Effect> {
    let call = match action {
        BrowserAction::Scroll(by) => BrowserCall::Scroll {
            generation,
            by,
            cell: None,
        },
        BrowserAction::History(delta) => BrowserCall::History { generation, delta },
        BrowserAction::Reload => BrowserCall::Reload { generation },
        BrowserAction::Insert => {
            if let Some(state) = browser_mut(model) {
                let _ = state.set_mode(BrowseMode::Insert);
            }
            model.dirty = true;
            return Vec::new();
        }
        BrowserAction::Hints => {
            let Some(state) = browser_mut(model) else {
                return Vec::new();
            };
            let request = state.begin_hints();
            model.dirty = true;
            BrowserCall::Hints {
                generation,
                request,
            }
        }
        BrowserAction::Open => {
            if let Some(state) = browser_mut(model) {
                let _ = state.set_mode(BrowseMode::Address);
            }
            model.dirty = true;
            return Vec::new();
        }
        BrowserAction::Yank => {
            let url = browser(model).map(|state| state.url().to_owned());
            return super::surfaces::copy_selection(url);
        }
        BrowserAction::Leave if windowed => return vec![Effect::Rpc(RpcCall::FocusPreviousWindow)],
        BrowserAction::Close | BrowserAction::Leave => return close_browser(model),
    };
    vec![Effect::Browser(call)]
}

/// One key while labels stand: `<Esc>` leaves hint mode, `<BS>` takes back
/// the last key typed, and a home-row key types toward a label. A label
/// typed in full clicks its element where it stands now and leaves hint
/// mode; any key no label goes on with, a scroll key among them, leaves it
/// without a click.
fn hint_key(model: &mut Model, notation: &str) -> Vec<Effect> {
    model.dirty = true;
    let Some(state) = browser_mut(model) else {
        return Vec::new();
    };
    if notation == "<BS>" {
        let _ = state.erase_hint();
        return Vec::new();
    }
    let key = crate::native::keys::notation_char(notation)
        .filter(|c| crate::native::browser_view::HINT_KEYS.contains(&c.to_ascii_lowercase()));
    let step = key.map_or(HintStep::Missed, |key| state.type_hint(key));
    match step {
        HintStep::Narrowed => Vec::new(),
        HintStep::Chosen(element) => {
            state.leave_hints();
            vec![Effect::Browser(BrowserCall::Click {
                generation: state.generation(),
                request: state.hint_request(),
                element,
            })]
        }
        _ => {
            state.leave_hints();
            Vec::new()
        }
    }
}

/// One key while an address is typed: `<CR>` opens what was typed through
/// [`admit_url`], `<Esc>` drops it, and every other key edits it. The text
/// reaches the open whole, `|` and `"` among it, since no command line
/// reads it.
fn address_key(model: &mut Model, notation: &str) -> Vec<Effect> {
    let Some(state) = browser_mut(model) else {
        return Vec::new();
    };
    let effects = match notation {
        "<CR>" => {
            let typed = state.typed().to_owned();
            let _ = state.set_mode(BrowseMode::Normal);
            open(model, &typed)
        }
        "<Esc>" => {
            let _ = state.set_mode(BrowseMode::Normal);
            Vec::new()
        }
        _ => {
            let _ = state.edit_address(notation);
            Vec::new()
        }
    };
    model.dirty = true;
    effects
}

/// Sends a click, a drag or a wheel turn over the tile's page to the page,
/// at the cell of the page it lands on, or `None` for an event that is not
/// the page's. A drag or a release after a press on the page goes to it
/// wherever the pointer is, held to the page's edge. A press on the page
/// of a tile that does not hold the keyboard also gives it the keyboard.
pub(super) fn mouse(model: &mut Model, input: &MouseInput) -> Option<Vec<Effect>> {
    let area = page_area(model)?;
    let inside = area.contains(input.row, input.col) && on_page(model, input.row, input.col);
    let cell = (
        input
            .col
            .saturating_sub(area.col)
            .min(area.width.saturating_sub(1)),
        input
            .row
            .saturating_sub(area.row)
            .min(area.height.saturating_sub(1)),
    );
    let state = browser_mut(model)?;
    let generation = state.generation();
    let pressed = state.pressed();
    let call = match (input.button.as_str(), input.action.as_str()) {
        ("wheel", direction) if inside => {
            // the labels stand where the page was before it moved
            if state.mode() == BrowseMode::Hints {
                state.leave_hints();
                model.dirty = true;
            }
            let by = match direction {
                "up" => BrowserScroll::Lines(-WHEEL_LINES),
                "down" => BrowserScroll::Lines(WHEEL_LINES),
                "left" => BrowserScroll::Columns(-WHEEL_LINES),
                "right" => BrowserScroll::Columns(WHEEL_LINES),
                _ => return None,
            };
            BrowserCall::Scroll {
                generation,
                by,
                cell: Some(cell),
            }
        }
        (_, "press") if inside => {
            if state.mode() == BrowseMode::Hints {
                state.leave_hints();
                model.dirty = true;
            }
            let state = browser_mut(model)?;
            state.set_pressed(true);
            let call = Effect::Browser(mouse_call(generation, cell, input));
            let mut effects = vec![call];
            if !holds_keyboard(model) {
                effects.extend(enter(model));
            }
            return Some(effects);
        }
        (_, "drag") if pressed => mouse_call(generation, cell, input),
        (_, "release") if pressed => {
            state.set_pressed(false);
            mouse_call(generation, cell, input)
        }
        ("move", _) if inside => mouse_call(generation, cell, input),
        _ => return None,
    };
    Some(vec![Effect::Browser(call)])
}

fn mouse_call(generation: u64, cell: (u16, u16), input: &MouseInput) -> BrowserCall {
    BrowserCall::Mouse {
        generation,
        cell,
        button: input.button.clone(),
        action: input.action.clone(),
    }
}

/// Whether the page shows at terminal cell `(row, col)`: the floating tile
/// is the topmost float there, or nothing floats there and the window under
/// it is the tile's own.
fn on_page(model: &Model, row: u16, col: u16) -> bool {
    let top = model.overlay_at(row, col);
    if !model.surfaces.windowed(NativeSurface::Browser) {
        return top.is_some_and(|id| {
            model
                .overlays()
                .iter()
                .any(|overlay| overlay.id == id && is_tile(&overlay.kind))
        });
    }
    let offset = model.look.grid_offset();
    let grid_row = row
        .checked_sub(model.chrome_rows())
        .and_then(|row| row.checked_sub(offset));
    let (Some(grid_row), Some(grid_col), None) = (grid_row, col.checked_sub(offset), top) else {
        return false;
    };
    let grids = model.engine.painted_grids();
    grids
        .hit_test(grid_col, grid_row)
        .is_some_and(|(grid, ..)| grids.native_surface(grid) == Some(NativeSurface::Browser))
}

/// The terminal cells the page is drawn in: a floating tile's box inside
/// its border, the title on the top edge and the address on the bottom
/// one, and the text area of a tile's window of its own.
fn page_area(model: &Model) -> Option<OverlayRect> {
    if model.surfaces.windowed(NativeSurface::Browser) {
        browser(model)?;
        let (row, col, width, height) = model
            .engine
            .grids()
            .native_pane_text(NativeSurface::Browser)?;
        let offset = model.look.grid_offset();
        return Some(OverlayRect {
            row: row
                .saturating_add(model.chrome_rows())
                .saturating_add(offset),
            col: col.saturating_add(offset),
            width,
            height,
        });
    }
    let overlay = model
        .overlays()
        .iter()
        .find(|overlay| is_tile(&overlay.kind))?;
    let rect = model.overlay_rect(overlay);
    Some(OverlayRect {
        row: rect.row.saturating_add(1),
        col: rect.col.saturating_add(1),
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    })
}

/// Closes the tile, and the window it sits in when it has one, and stops
/// its browser.
pub(super) fn close_browser(model: &mut Model) -> Vec<Effect> {
    let close = release_window(model);
    let mut effects = close_browser_state(model);
    effects.extend(close);
    effects
}

/// Drops the tile's state wherever it sits in the stack, and stops its
/// browser.
pub(super) fn close_browser_state(model: &mut Model) -> Vec<Effect> {
    model.dirty = true;
    model
        .close_browser_tile()
        .map(|state| {
            Effect::Browser(BrowserCall::Stop {
                generation: state.generation(),
            })
        })
        .into_iter()
        .collect()
}

/// Gives up the tile's window and retires an open still in flight.
fn release_window(model: &mut Model) -> Option<Effect> {
    let win = model.engine.grids().native_window(NativeSurface::Browser);
    if let Some(win) = win {
        model.engine.grids_mut().release_native_window(win);
    }
    if model.surfaces.pending_open(NativeSurface::Browser) {
        // an open still in flight would claim a window this close no
        // longer wants (see `close_windowed_tree`)
        model.surfaces.cancel_pending_open(NativeSurface::Browser);
    }
    win.map(|win| Effect::Rpc(RpcCall::CloseNativeWindow { win: win.0 }))
}

/// Takes the browser's report of the page it shows, when it is the tile's.
pub(super) fn page(model: &mut Model, generation: u64, url: String, title: String) -> Vec<Effect> {
    if browser_mut(model).is_some_and(|state| state.take_page(generation, url, title)) {
        model.dirty = true;
    }
    Vec::new()
}

/// Takes a frame the browser drew, when it is the tile's.
pub(super) fn frame(model: &mut Model, generation: u64, frame: LiveFrame) -> Vec<Effect> {
    if browser_mut(model).is_some_and(|state| state.take_frame(generation, frame)) {
        model.dirty = true;
    }
    Vec::new()
}

/// Takes the browser's answer to a hint request, when it is for the tile's
/// browser and the request it still waits on, and says so when the page
/// could not be looked at or has nothing on screen to label.
pub(super) fn hints(
    model: &mut Model,
    generation: u64,
    request: u64,
    targets: Option<Vec<HintTarget>>,
) -> Vec<Effect> {
    let Some(state) = browser_mut(model).filter(|state| state.awaits_hints(generation, request))
    else {
        return Vec::new();
    };
    let Some(targets) = targets else {
        state.leave_hints();
        return notice(
            model,
            "view: the page could not be looked at for links to label".to_owned(),
        );
    };
    if state.take_hints(targets) == 0 {
        return notice(
            model,
            "view: no link, button or field is on screen to label".to_owned(),
        );
    }
    model.dirty = true;
    Vec::new()
}

/// Says the browser clicked nothing for a chosen label, when it is the
/// tile's: the element is gone, has left the screen or is covered.
pub(super) fn hint_gone(model: &mut Model, generation: u64) -> Vec<Effect> {
    if browser(model).map(BrowserState::generation) != Some(generation) {
        return Vec::new();
    }
    notice(
        model,
        "view: that label's element is gone or covered; nothing was clicked".to_owned(),
    )
}

/// Closes the tile once its browser has stopped, and says why. The browser
/// is already gone, so nothing is stopped.
pub(super) fn ended(model: &mut Model, generation: u64, reason: String) -> Vec<Effect> {
    if browser(model).map(BrowserState::generation) != Some(generation) {
        return Vec::new();
    }
    let mut effects: Vec<Effect> = release_window(model).into_iter().collect();
    let _ = model.close_browser_tile();
    effects.extend(notice(model, reason));
    effects
}

fn notice(model: &mut Model, text: String) -> Vec<Effect> {
    model.dirty = true;
    model.engine.record_native_notice(text, false)
}

/// The open tile's state, wherever it sits in the stack.
pub(super) fn browser(model: &Model) -> Option<&BrowserState> {
    model
        .overlays()
        .iter()
        .find_map(|overlay| match &overlay.kind {
            OverlayKind::Browser(state) => Some(state),
            _ => None,
        })
}

fn browser_mut(model: &mut Model) -> Option<&mut BrowserState> {
    model
        .overlays_mut()
        .iter_mut()
        .find_map(|overlay| match &mut overlay.kind {
            OverlayKind::Browser(state) => Some(state),
            _ => None,
        })
}

#[cfg(test)]
mod tests;
