//! Routing one keypress to whatever owns the keyboard: the engine, a native
//! pane, or the overlay on top of the stack, with the chord bindings, the
//! permission gate and the Meta reading every one of them shares.

use crate::model::{Focus, Model, OverlayKind};
use crate::msg::{Effect, Msg, RpcCall, TerminalLoan};
use crate::native::ai_panel::TranscriptScroll;
use crate::native::geometry::NativeSurface;
use crate::native::keys::{notation_char, Action, Resolved};
use crate::native::prompt::Held;
use crate::native::submit_hold::Sequence;
use crate::native::toast::HoldOutcome;

use super::{ai, message_history_key, path_to_wire, surfaces};

/// Whether `notation` may reach past an unanswered permission request to
/// the panel's own arm beneath it -- un-entering the panel, interrupting a
/// turn, dismissing a crash banner, or re-widthing the panel itself.
///
/// The resize pair is here rather than being swallowed the way a scroll key
/// is, because the two are not the same kind of key: a scroll moves a
/// transcript window the question is painted over, so it would land
/// somewhere the reader cannot see, while a width decides nothing the
/// question owns and re-lays out whatever is on screen -- a panel too
/// narrow to read the request in is exactly when a user reaches for it.
///
/// A closed list rather than "any `<...>` notation" on purpose. The
/// composer's own named keys are edits like any other keystroke: `<CR>`
/// starts a turn, `<BS>`, `<lt>` (nvim's escape for a literal `<`, see
/// `keys::encode_key`) and the bound line break type into the prompt.
/// Letting those through because they are spelled with angle brackets
/// would leave the composer editable behind a decision the user has not
/// made yet -- with `<CR>` able to start a second turn on top of the one
/// whose permission request is still on screen -- while the plain
/// characters beside them are swallowed.
///
/// Takes the model because one entry is conditional: `<C-d>` is two keys
/// wearing one notation, and only the banner-dismissing one is a way out.
/// Takes `binding` already resolved because the answer for a chord depends
/// on the prefix the previous keystroke left waiting, which is state this
/// predicate must not consume.
pub(super) fn reaches_past_a_panel_owner(
    model: &Model,
    notation: &str,
    binding: Option<Resolved>,
) -> bool {
    // A chord's first key is here too, though it moves nothing: the prefix
    // it leaves waiting is recorded before this gate either way, so what
    // reaching past buys it is only that it takes the same path as the
    // press that completes it rather than a second, silent one. The
    // composer's own line break is not a way past anything: the composer is
    // exactly what a panel owner is standing in front of.
    if matches!(
        binding,
        Some(Resolved::Pending | Resolved::Act(Action::Resize(_) | Action::ResizeMode))
    ) {
        return true;
    }
    match notation {
        "<Esc>" | "<C-c>" => true,
        // A way out only while there is a banner to dismiss. With none,
        // this is the half-page scroll key (see [`ai_scroll_for`]), which
        // is not a way out of anything: letting it through would scroll a
        // transcript the pending question is painted over, while every
        // other scroll key at the same question is swallowed.
        "<C-d>" => model.ai_panel().local_error.is_some(),
        _ => false,
    }
}

/// What `notation` means to the focused surface, consuming whichever chord
/// prefix the previous keystroke left waiting.
///
/// The one place a key is resolved against the bindings: the tree, the
/// agent panel and its composer share one configured set
/// ([`Model::key_bindings`]), and a second reading of it here or there is
/// how one surface comes to answer a key another ignores. The prefix is
/// taken rather than read because a keystroke consumes it whatever it turns
/// out to mean -- an unmatched follower falls through to its ordinary
/// handling with nothing left pending behind it.
///
/// A resize's direction reads the way nvim's own `<C-w><` and `<C-w>>` do
/// -- left narrows and right widens whichever edge the sidebar is pinned to
/// -- rather than following the moving edge, which would invert between the
/// tree and the panel.
pub(super) fn take_binding(model: &mut Model, notation: &str) -> Option<Resolved> {
    let pending = model.pending_chord.take();
    let resolved = model.key_bindings.resolve(pending.as_deref(), notation);
    if resolved == Some(Resolved::Pending) {
        model.pending_chord = Some(notation.to_string());
    }
    resolved
}

/// Which way `notation` moves the AI panel's transcript window, or `None`
/// for a key that does not scroll it.
///
/// Every one of them is a named notation the composer cannot type, which is
/// what lets the transcript scroll while a half-written prompt sits on the
/// composer line. `<C-d>` is here too, but its own arm in `route_key`
/// reaches it first and gives a crash banner the key while one is up.
pub(super) fn ai_scroll_for(notation: &str) -> Option<TranscriptScroll> {
    match notation {
        "<PageUp>" => Some(TranscriptScroll::PageBack),
        "<PageDown>" => Some(TranscriptScroll::PageForward),
        "<C-u>" => Some(TranscriptScroll::HalfPageBack),
        "<C-d>" => Some(TranscriptScroll::HalfPageForward),
        _ => None,
    }
}

/// Scrolls the AI panel's transcript for one scroll key, reporting whether
/// the window moved.
///
/// Carries no guard of its own against a permission prompt owning the
/// keys: [`reaches_past_a_panel_owner`] is the single place that decides
/// what gets this far, so a second opinion here could only ever disagree
/// with it.
pub(super) fn scroll_ai_transcript(model: &mut Model, notation: &str) -> bool {
    let Some(scroll) = ai_scroll_for(notation) else {
        return false;
    };
    let (height, width) = ai_panel_size(model);
    model
        .ai_panel_mut()
        .scroll_transcript(scroll, height, width)
}

/// The open AI panel's own resolved size in terminal cells, rows first --
/// the same numbers `view-surface` paints it at, so a page moves the window
/// by exactly what the panel last drew, over the rows a wrapped composer
/// left it.
fn ai_panel_size(model: &Model) -> (usize, usize) {
    model
        .overlays()
        .iter()
        .rev()
        .find(|overlay| matches!(overlay.kind, OverlayKind::Ai))
        .map_or((0, 0), |overlay| {
            let rect = model.overlay_rect(overlay);
            (usize::from(rect.height), usize::from(rect.width))
        })
}

/// The key a shell reads as "stop this job", which suspends view from
/// wherever the keyboard is.
pub(super) const SUSPEND_KEY: &str = "<C-z>";

/// Whether keys at `focus` go straight to the engine and no surface of
/// view's own holds the keyboard. The palette is nvim's command line, so it
/// takes no keys from the engine.
fn engine_takes_keys(focus: Focus) -> bool {
    matches!(focus, Focus::Engine | Focus::Pane(NativeSurface::Palette))
}

/// Whether [`SUSPEND_KEY`] is view's to answer: a surface of view's own
/// holds the keyboard, a prompt nvim relays included, or the engine is not
/// answering, and no view binding claims the key. In a buffer and on nvim's
/// command line the key reaches a live nvim, whose `suspend` lends the
/// terminal the same way; a wedged nvim would never act on it. The engine
/// counts as not answering from its first wedged reading: while the banner
/// alone is up, and under the busy modal after it.
fn holds_the_keyboard(model: &Model) -> bool {
    (model.supervision.wedge().is_some() || !engine_takes_keys(model.focus()))
        && model
            .key_bindings
            .resolve(model.pending_chord.as_deref(), SUSPEND_KEY)
            .is_none()
}

/// Lends the terminal to the shell for [`SUSPEND_KEY`], dropping any chord
/// or sequence the surface was holding. The surface keeps the keyboard, so
/// `fg` comes back to it. A recording replayed into a branch stops nothing.
pub(super) fn suspend(model: &mut Model) -> Vec<Effect> {
    model.pending_chord = None;
    let _ = model.submit_hold.take_sequence();
    if model.dvr.replaying() {
        return Vec::new();
    }
    vec![Effect::LendTerminal(TerminalLoan::Shell)]
}

/// Routes one keypress to whatever currently owns the keyboard, after
/// [`note_supervision_choice`](super::supervision::note_supervision_choice)
/// has had its look at it.
///
/// Split out of [`update`](super::update)'s `Msg::Key` arm so that the supervision modal's
/// bookkeeping can run first without consuming the key: this is the routing
/// a keypress gets whether or not that modal is on screen, which is the
/// whole of what makes that modal free to answer.
///
/// `modal_was_open` is that modal's state as the key *arrived*, which the
/// caller has to carry in because the bookkeeping above may already have
/// closed it.
fn route_key(model: &mut Model, notation: String, modal_was_open: bool) -> Vec<Effect> {
    // a sequence is held by the surface it was typed on, and a key that
    // reaches any other finds nothing held
    if !holds_sequences(model) {
        model.submit_hold.take_sequence();
    }
    let cmdline_open = model.engine.cmdline.is_some();
    model.dirty |= model
        .engine
        .messages
        .resolve_startup_hold(HoldOutcome::Release);
    // a prompt view itself answered retires on the `cmdline_hide` that key
    // causes (see `UiEvent::CmdlineHide`); this handles the case where
    // nvim's own Lua resolved the question without view forwarding a key,
    // so that flag never got set. The overlay owns the question's entry: a
    // prompt routes `Route::Prompt` and holds no idle timer, and nvim sends
    // no msg_clear on resolution, so nothing else would take it down.
    // excludes the AI trust prompt and the external-write conflict prompt:
    // neither has a paired cmdline_show to have gone quiet, so
    // `cmdline_open` reads `false` for either from the moment it opens, and
    // this heuristic would otherwise pop it before the answer arm below
    // ever sees the keystroke meant to resolve it. A question whose
    // choices have not arrived has no cmdline yet to have gone quiet.
    if !cmdline_open && relays_a_prompt(model) && !focused_prompt_awaits_choices(model) {
        model.pop_focused_overlay();
        let _ = model.engine.messages.dismiss_answered_prompt();
        model.dirty = true;
    }
    if notation == SUSPEND_KEY && holds_the_keyboard(model) && !super::browser::takes_text(model) {
        return suspend(model);
    }
    if matches!(model.focus(), Focus::Pane(_)) {
        if let Some(effects) = super::hand_off::held_window_key(model, &notation) {
            return effects;
        }
    }
    let releasing = model.submit_hold.releasing;
    match model.focus() {
        // `native_pane_focus()` reads nvim's own cursor grid, and the
        // palette carries no grid of its own to put that cursor on,
        // so this arm never actually sees `Focus::Pane(Palette)`; it is
        // grouped with the engine because typing into the command line is
        // nvim's own input-capturing mode either way, and the match needs
        // every `NativeSurface` named somewhere.
        Focus::Engine | Focus::Pane(NativeSurface::Palette) => {
            // A sticky error outlives every incidental keypress by design
            // (`MessageEntry::is_persistent`), which without a way out is a
            // box that occludes the buffer until some later error happens to
            // replace it. `<Esc>` is the way out: it is the key a reader
            // already reaches for to cancel, and the same reflex clears
            // highlights and the message line in the configs nvim users
            // arrive from.
            //
            // The key still reaches nvim either way, so nothing an `<Esc>`
            // does in the engine is shadowed and a session with no toast up
            // pays one string compare for this.
            //
            // Deliberately not narrowed to normal mode, which is what it
            // used to be. The only mode signal a UI gets is `mode_change`,
            // and that is nvim's *cursor shape* mode, which a plugin can
            // leave standing at a value `mode()` disagrees with: on a
            // default heavy launch with a config drawing its own cmdline
            // and messages -- the launch this notice exists for -- nvim
            // reports `replace` at rest and never corrects it, while
            // `mode()` answers `n` throughout (compat, a heavy
            // unaccommodated launch whose config takes `guicursor` over and
            // hands it back around its own cmdline). A mode-gated dismissal
            // is therefore not merely approximate there, it is absent: the
            // one way out of a box across the top of the buffer never
            // fires, for the whole session.
            //
            // What that costs is real and smaller: an `<Esc>` leaving
            // insert or visual takes a standing wire error with it, so a
            // sticky message can go before it has been read. Its text
            // stays readable in the message history (`<leader>fm`), and a
            // way out that always works is worth more than a dismissal
            // that is always deliberate.
            //
            // What it must not cost is a notice view raised about a
            // condition that is still true: its standing-ness is the
            // claim, and unlike the text it does not come back. Those
            // carry a family, `dismiss_sticky` leaves them alone, and
            // their own way down is the rule above -- any input, `<Esc>`
            // included, once the line has stood its reading window.
            //
            // The busy modal is excluded outright. It offers `<Esc>` as its
            // own dismissal (`SupervisionChoice::Dismiss`), and the error
            // standing behind it is usually the account of why the engine
            // wedged in the first place -- taking both with one keystroke
            // spends an answer the user made on a dismissal they did not
            // (the same reasoning `note_supervision_choice` already applies
            // to a focused overlay under the modal).
            if notation == "<Esc>" && !modal_was_open && model.engine.messages.dismiss_sticky() {
                model.dirty = true;
            }
            engine_input(model, notation)
        }
        Focus::Pane(NativeSurface::Tree) => {
            sequence_key(model, notation, modal_was_open, super::tree_keys::key)
        }
        Focus::Pane(NativeSurface::Agent) => surfaces::agent_pane_key(model, &notation),
        Focus::Pane(NativeSurface::Notifications) => sequence_key(
            model,
            notation,
            modal_was_open,
            surfaces::notifications_pane_key,
        ),
        Focus::Pane(NativeSurface::Image) => {
            sequence_key(model, notation, modal_was_open, super::image::viewer_key)
        }
        Focus::Pane(NativeSurface::Media) => {
            sequence_key(model, notation, modal_was_open, super::media::media_key)
        }
        Focus::Pane(NativeSurface::Browser) => browser_tile_key(model, notation, modal_was_open),
        Focus::Native(_) => match model.focused_overlay_mut().map(|ov| &mut ov.kind) {
            // an nvim-relayed prompt answers by feeding the engine a
            // keystroke -- the engine is blocked in its own input
            // loop, not on an RpcRequest, so this is the one Native
            // arm that still reaches RpcCall::Input. The AI trust
            // prompt is the one exception (see PromptState's Origin
            // doc): it resolves locally, so this returns
            // Effect::AiTrustSet instead of forwarding the key.
            Some(OverlayKind::Prompt(p)) => {
                // a key read before the box was painted was aimed at the
                // screen before it
                let answerable = p.answerable(releasing);
                if answerable && p.awaits_choices() {
                    // every shape nvim asks a question in cancels on
                    // either, so the choices still on the way cannot
                    // change the answer, and a question whose choices never
                    // come still lets go of the keyboard
                    if matches!(notation.as_str(), "<Esc>" | "<C-c>") {
                        dismiss_top_prompt(model);
                        model.dirty = true;
                        return vec![Effect::Rpc(RpcCall::Input { notation })];
                    }
                    p.hold(Held::Key(notation));
                    return Vec::new();
                }
                if !answerable || !p.accepts(&notation) {
                    return Vec::new();
                }
                if let Some(project_root) = p.ai_trust_project_root() {
                    let project_root = project_root.to_path_buf();
                    let verb = p.ai_trust_verb().unwrap_or_default().to_string();
                    // trust is given by `y` alone: `<CR>` takes the
                    // default, which is `No`
                    let trusted =
                        notation_char(&notation).is_some_and(|c| c.eq_ignore_ascii_case(&'y'));
                    model.pop_focused_overlay();
                    model.dirty = true;
                    return vec![Effect::AiTrustSet {
                        project_root,
                        trusted,
                        verb,
                    }];
                }
                // the external-write conflict prompt resolves locally too,
                // on the same terms the AI trust prompt does: "Reload" (the
                // bracketed default) re-drives `RpcCall::Checktime` with
                // `force: true` (see that field's own doc for why a bare
                // second checktime cannot re-decide what the first already
                // did), and "Keep local" issues nothing at all -- the
                // buffer's local edits are exactly what checktime's own
                // conflict branch already guaranteed it left untouched
                if let Some(path) = p.external_write_conflict_path() {
                    let path = path.to_path_buf();
                    let reload = p.accepted_is_default(&notation);
                    model.pop_focused_overlay();
                    model.dirty = true;
                    if !reload {
                        return Vec::new();
                    }
                    let request_id = model.next_checktime_request_id();
                    return vec![Effect::Rpc(RpcCall::Checktime {
                        request_id,
                        paths: vec![path_to_wire(&path)],
                        force: true,
                    })];
                }
                if let Some(at) = p.dvr_branch_at() {
                    let go = p.accepted_is_default(&notation);
                    model.pop_focused_overlay();
                    model.dirty = true;
                    // a confirmed branch keeps the frame it branches from
                    // on screen, saying so, until the replacement is up:
                    // the live screen it abandons is never shown again
                    if !go {
                        model.dvr.close_scrub();
                        return Vec::new();
                    }
                    let generation = model.dvr.confirm_branch(at);
                    return vec![Effect::ScheduleReplayBound {
                        after: crate::native::dvr::HOLD_BOUND,
                        generation,
                    }];
                }
                // recorded before the key leaves, so the `cmdline_hide` it
                // causes can tell a resolution from the wire-identical
                // re-arm an unmatched key produces
                p.note_answer(&notation);
                vec![Effect::Rpc(RpcCall::Input { notation })]
            }
            Some(OverlayKind::Picker(_)) => super::picker_keys::picker_key(model, &notation),
            Some(OverlayKind::Tree(_)) => {
                sequence_key(model, notation, modal_was_open, super::tree_keys::key)
            }
            // A pending permission request blocks the issuing agent's own
            // turn until answered; its digits and <Esc> reach it here
            // because `model.focus()` only ever names this overlay once
            // the user has deliberately entered it (`AiPanelState::focused`,
            // consulted by `Model::takes_focus_now`) -- never merely by
            // being open, and never by side effect of whatever mode the
            // engine happens to be in. With the panel not entered,
            // `model.focus()` is `Focus::Engine` instead, so every key --
            // including a digit as an ordinary engine count -- reaches
            // nvim through this same `match`'s `Focus::Engine` arm
            // untouched.
            Some(OverlayKind::Ai) => {
                // Resolved here rather than inside the panel's own handler:
                // resolving consumes the chord prefix the previous keystroke
                // left waiting, which must happen exactly once per keystroke
                // whatever the key turns out to mean.
                let binding = take_binding(model, &notation);
                ai::ai_panel_key(model, &notation, binding)
            }
            // Guarded on the notation rather than handling <Esc> itself:
            // closing is the same pop for every overlay, and the fallback
            // below is where that lives, so the history's own arm answers
            // only the keys that are its own.
            Some(OverlayKind::MessageHistory(_)) if notation != "<Esc>" => {
                sequence_key(model, notation, modal_was_open, message_history_key)
            }
            Some(OverlayKind::KeyLog(_)) if notation != "<Esc>" => {
                sequence_key(model, notation, modal_was_open, super::key_log::key)
            }
            Some(OverlayKind::Image(_)) => {
                sequence_key(model, notation, modal_was_open, super::image::viewer_key)
            }
            Some(OverlayKind::Media(_)) => {
                sequence_key(model, notation, modal_was_open, super::media::media_key)
            }
            Some(OverlayKind::Browser(_)) => browser_tile_key(model, notation, modal_was_open),
            // the key belongs to the overlay on top of the stack,
            // and no other overlay kind carries a key handler yet,
            // so consuming it is the whole of that routing. <Esc>
            // closes exactly that one overlay, which is why it pops
            // rather than clearing: an overlay underneath it keeps
            // the keyboard.
            _ => {
                if notation == "<Esc>" {
                    model.pop_focused_overlay();
                    model.dirty = true;
                }
                Vec::new()
            }
        },
    }
}

/// Retires the Prompt overlay if it is the topmost one, and the question it
/// was asking with it -- the shared close every definitive resolution takes,
/// whether it arrives as a tree prompt-reply RPC (create/rename/delete) or as
/// the `cmdline_hide` an answered engine prompt comes back as.
///
/// The question goes with the box because it is a message entry like any
/// other, held on screen only by the cmdline that was asking it: leaving it
/// behind trades a lingering overlay for a lingering toast reading the same
/// words. nvim sends no `msg_clear` when a prompt resolves, so this is the
/// only point that ends it.
pub(super) fn dismiss_top_prompt(model: &mut Model) {
    if matches!(
        model.focused_overlay_mut().map(|ov| &ov.kind),
        Some(OverlayKind::Prompt(_))
    ) {
        model.pop_focused_overlay();
        let _ = model.engine.messages.dismiss_answered_prompt();
    }
}

/// `notation` sent to nvim as typed, with the command-line tracking the
/// typed-ahead hold keeps over every key the engine receives.
fn engine_input(model: &mut Model, notation: String) -> Vec<Effect> {
    let mut effects = crate::native::submit_hold::fold_engine_key(model, &notation);
    effects.insert(0, Effect::Rpc(RpcCall::Input { notation }));
    effects
}

/// Routes one key, reading a Meta key no binding claims as its `<Esc>`
/// first while a surface of view's own holds the keyboard.
///
/// A terminal sends Alt+x and a quick `<Esc>` then `x` as the same bytes,
/// so an `<Esc>` typed quickly before `:` arrives as `<M-:>`. The `<Esc>`
/// leaves the surface, and the Meta key follows it whole to nvim, which
/// runs a mapping of it (a desktop chord, a user's own `<M-h>`) and reads
/// an unmapped one as `<Esc>` and its key, as it does in insert mode. At
/// a prompt nvim relays, where nvim's own input loop reads the keys, the
/// Meta key is sent in the `<Esc>`'s place. At a pending permission the
/// question keeps the keyboard, and the Meta key answers nothing and types
/// nothing. A floating media tile, and a floating browser in normal mode
/// with no key pending, whose `<Esc>` would end what it plays or shows,
/// keep the keyboard and send the Meta key to nvim whole.
///
/// A chord nvim maps to one of view's own verbs goes to nvim whole from
/// any surface of view's own (see [`forward_invocation`]).
pub(super) fn route_unescaped(
    model: &mut Model,
    notation: String,
    modal_was_open: bool,
) -> Vec<Effect> {
    let native = !engine_takes_keys(model.focus());
    // the lookup is spent only while a surface of view's own holds the
    // keyboard
    let unbound = native
        && model
            .key_bindings
            .resolve(model.pending_chord.as_deref(), &notation)
            .is_none();
    if unbound && !relays_a_prompt(model) {
        if let Some(feature) = model.submit_hold.invokes(&notation).map(str::to_owned) {
            return forward_invocation(model, vec![notation], Some(&feature), modal_was_open);
        }
    }
    match crate::native::keys::escaped_key(&notation) {
        Some(_) if unbound && permission_owns_the_keys(model) => Vec::new(),
        // the `<Esc>` would stop the music or close the page, so the tile
        // stays and the Meta key goes on whole, as from a buffer tile
        Some(_) if unbound && esc_ends_floating_tile(model) => engine_input(model, notation),
        Some(key) if unbound => {
            let mut effects = route_key(model, "<Esc>".to_string(), modal_was_open);
            if let Some(sent) = effects.iter_mut().find_map(|effect| match effect {
                Effect::Rpc(RpcCall::Input { notation: sent }) if sent == "<Esc>" => Some(sent),
                _ => None,
            }) {
                *sent = notation;
                return effects;
            }
            // a windowed surface's `<Esc>` hands the keyboard to nvim
            // ahead of the redraw that moves nvim's cursor out of it
            super::hand_off::note_focus_hand_off(model, &mut effects);
            if model.focus() == Focus::Engine {
                effects.extend(engine_input(model, notation));
            } else {
                effects.extend(route_key(model, key, modal_was_open));
            }
            effects
        }
        _ => route_key(model, notation, modal_was_open),
    }
}

/// Whether `msg` is a key for a prompt view raised itself.
pub(super) fn answers_a_view_prompt(model: &Model, msg: &Msg) -> bool {
    matches!(msg, Msg::Key(_))
        && matches!(
            model.focused_overlay().map(|ov| &ov.kind),
            Some(OverlayKind::Prompt(_))
        )
        && !relays_a_prompt(model)
}

/// Whether a key arriving now meets a question view asks of its own that a
/// painted frame has shown: the focused prompt, or the agent's permission
/// question where the panel has the keyboard.
pub(super) fn meets_a_painted_view_question(model: &Model) -> bool {
    let prompt = matches!(
        model.focused_overlay().map(|ov| &ov.kind),
        Some(OverlayKind::Prompt(p)) if !p.relays_the_engine() && p.shown()
    );
    prompt
        || permission_owns_the_keys(model)
            && model
                .ai_panel()
                .pending_permission
                .as_ref()
                .is_some_and(|p| p.shown())
}

/// Whether the focused overlay is a question nvim has asked and whose
/// choices have not arrived.
fn focused_prompt_awaits_choices(model: &Model) -> bool {
    matches!(
        model.focused_overlay().map(|ov| &ov.kind),
        Some(OverlayKind::Prompt(p)) if p.awaits_choices()
    )
}

/// Whether the focused overlay is a prompt nvim relays from its own input
/// loop, which reads every key itself.
fn relays_a_prompt(model: &Model) -> bool {
    matches!(
        model.focused_overlay().map(|ov| &ov.kind),
        Some(OverlayKind::Prompt(p)) if p.relays_the_engine()
    )
}

/// Whether the agent panel has the keyboard with a permission request
/// waiting on it, where only the keys [`reaches_past_a_panel_owner`] names
/// and the question's own answers act.
fn permission_owns_the_keys(model: &Model) -> bool {
    let panel = match model.focus() {
        Focus::Pane(NativeSurface::Agent) => true,
        Focus::Native(_) => matches!(
            model.focused_overlay().map(|ov| &ov.kind),
            Some(OverlayKind::Ai)
        ),
        _ => false,
    };
    panel && model.ai_panel().pending_permission.is_some()
}

/// A surface's own key handler, `None` for a key it does not answer.
type Answer = fn(&mut Model, &str) -> Option<Vec<Effect>>;

/// The handler of the focused surface when it answers keys of its own and
/// types no text, so a key it does not answer may begin a mapped sequence.
fn sequence_answer(model: &Model) -> Option<Answer> {
    match model.focus() {
        Focus::Pane(NativeSurface::Tree) => Some(super::tree_keys::key),
        Focus::Pane(NativeSurface::Notifications) => Some(surfaces::notifications_pane_key),
        Focus::Pane(NativeSurface::Image) => Some(super::image::viewer_key),
        Focus::Pane(NativeSurface::Media) => Some(super::media::media_key),
        Focus::Pane(NativeSurface::Browser) if !super::browser::takes_text(model) => {
            Some(super::browser::browser_key)
        }
        Focus::Native(_) => match &model.focused_overlay()?.kind {
            OverlayKind::Tree(_) => Some(super::tree_keys::key),
            OverlayKind::MessageHistory(_) => Some(message_history_key),
            OverlayKind::KeyLog(_) => Some(super::key_log::key),
            OverlayKind::Image(_) => Some(super::image::viewer_key),
            OverlayKind::Media(_) => Some(super::media::media_key),
            OverlayKind::Browser(_) if !super::browser::takes_text(model) => {
                Some(super::browser::browser_key)
            }
            _ => None,
        },
        _ => None,
    }
}

/// The handler of the focused surface for a key of its own it let a key
/// sequence try first, which it answers once no sequence follows: the media
/// tile's keys (see [`super::media::media_key`]) and a list's first `g`
/// (see [`begins_a_sequence`]).
fn held_back_answer(model: &Model) -> Option<Answer> {
    let held: Answer = match model.focus() {
        Focus::Pane(NativeSurface::Media) => super::media::held_key,
        Focus::Pane(NativeSurface::Tree) => super::tree_keys::held_key,
        Focus::Pane(NativeSurface::Notifications) => surfaces::history_held_key,
        Focus::Native(_) => match &model.focused_overlay()?.kind {
            OverlayKind::Media(_) => super::media::held_key,
            OverlayKind::Tree(_) => super::tree_keys::held_key,
            OverlayKind::MessageHistory(_) => surfaces::history_held_key,
            OverlayKind::KeyLog(_) => super::key_log::held_key,
            _ => return None,
        },
        _ => return None,
    };
    Some(held)
}

/// Whether `notation`, a key the focused surface answers, begins a key
/// sequence that reaches nvim from it. The surface then leaves the key to
/// [`sequence_key`], which holds it for nvim's `'timeoutlen'` as it holds
/// any other prefix, and answers it through [`held_back_answer`] once no
/// sequence follows.
pub(super) fn begins_a_sequence(model: &Model, notation: &str) -> bool {
    let typed = [notation.to_owned()];
    matches!(
        model.submit_hold.sequence(&typed, passes_user_keys(model)),
        Sequence::Prefix
    )
}

fn holds_sequences(model: &Model) -> bool {
    sequence_answer(model).is_some()
}

/// Whether the user's own mappings reach nvim from the focused surface:
/// one with a window of its own, where nvim's cursor is, as it is in a
/// buffer tile.
pub(super) fn passes_user_keys(model: &Model) -> bool {
    matches!(model.focus(), Focus::Pane(_))
}

/// A key for a surface that answers keys of its own and types no text.
///
/// `answer` is the surface's own handler. A key it does not answer that
/// begins a key sequence nvim maps is held, and the keys after it with
/// it, until they spell the whole sequence, which goes to nvim (see
/// [`forward_invocation`]), or part from every sequence, or nvim's own
/// `'timeoutlen'` passes (see [`resolve_held`]). So `<Space>uf` in the tree
/// floats it, and `<Space>ax` with no `<Space>a` sequence mapped opens the
/// tree's create prompt on the `a`. The sequences are view's own
/// invocations, and on a surface with a window of its own the user's own
/// mappings too. A `:` nvim would read as a command opens its command
/// line, and every key after it is typed there until the line is
/// submitted or left.
fn sequence_key(
    model: &mut Model,
    notation: String,
    modal_was_open: bool,
    answer: Answer,
) -> Vec<Effect> {
    let mut keys = model.submit_hold.take_sequence();
    if keys.is_empty() {
        // nvim opens its command line from any window, and a line typed
        // inside one round trip reaches here before nvim reports it open
        let opens_a_line = notation == ":" && crate::native::submit_hold::may_open(model);
        if opens_a_line || model.engine.cmdline.is_some() || model.submit_hold.types_a_line() {
            super::list_keys::spend_pending_g(model);
            return engine_input(model, notation);
        }
        if let Some(effects) = answer(model, &notation) {
            return effects;
        }
    }
    keys.push(notation);
    match model.submit_hold.sequence(&keys, passes_user_keys(model)) {
        Sequence::Prefix => {
            let carried = keys.len() > 1;
            let untimed = model.submit_hold.untimed();
            model.dvr.hold_sequenced(carried, untimed);
            model.submit_hold.keep_sequence(keys)
        }
        Sequence::Neither => {
            let Some(last) = keys.pop() else {
                return Vec::new();
            };
            if keys.is_empty() {
                return Vec::new();
            }
            let mut effects = resolve_held(model, keys, modal_was_open, answer);
            effects.extend(sequence_key(model, last, modal_was_open, answer));
            effects
        }
        Sequence::Complete(_) | Sequence::User => resolve_held(model, keys, modal_was_open, answer),
    }
}

/// Sends held `keys` where nvim sends them once no longer sequence can
/// follow: to the mapping they spell, or else back to the surface, which
/// answers each key after the first.
fn resolve_held(
    model: &mut Model,
    keys: Vec<String>,
    modal_was_open: bool,
    answer: Answer,
) -> Vec<Effect> {
    match model.submit_hold.spelled(&keys, passes_user_keys(model)) {
        Sequence::Complete(feature) => {
            forward_invocation(model, keys, Some(&feature), modal_was_open)
        }
        Sequence::User => forward_invocation(model, keys, None, modal_was_open),
        Sequence::Prefix | Sequence::Neither => {
            // the first key is one the surface answered nothing to, unless
            // it held the key back for the sequence to try first
            let mut keys = keys.into_iter();
            let first = keys.next();
            let mut effects = match (first, held_back_answer(model)) {
                (Some(first), Some(held)) => held(model, &first).unwrap_or_default(),
                _ => Vec::new(),
            };
            for key in keys {
                // a key after the first may be one the surface held back too
                let answered = answer(model, &key);
                let held_back = || held_back_answer(model).and_then(|held| held(model, &key));
                effects.extend(answered.or_else(held_back).unwrap_or_default());
            }
            effects
        }
    }
}

/// Resolves the keys the focused surface holds once nvim's
/// `'timeoutlen'` has passed on them. Keys whose surface no longer has
/// the keyboard are dropped.
pub(super) fn expire_sequence(model: &mut Model, generation: u64) -> Vec<Effect> {
    let keys = model.submit_hold.take_expired_sequence(generation);
    let Some(answer) = sequence_answer(model) else {
        return Vec::new();
    };
    if keys.is_empty() {
        return Vec::new();
    }
    resolve_held(model, keys, false, answer)
}

/// Sends `keys`, which spell a key sequence nvim maps, from a surface of
/// view's own. A sequence invoking `feature` arms the typed-ahead hold
/// behind it; a user's own mapping, `feature` `None`, arms nothing. What
/// that mapping does is nvim's to know, so from a surface with a window of
/// its own it hands the keyboard to nvim until nvim answers where the
/// cursor is.
///
/// From a surface with a window of its own the cursor stays in that
/// window, so a verb acting on the focused tile acts on the surface. A
/// floating surface is left first, the way its `<Esc>` leaves it, so a
/// verb that moves the cursor or the tabpage takes the keyboard with it.
/// Four stay: a surface invoking its own feature, whose toggle is what
/// closes it, a panel with a permission request waiting, whose `<Esc>`
/// would cancel the request, the media tile, whose `<Esc>` would stop the
/// music, and the browser tile, whose `<Esc>` would close the page.
///
/// A window-command prefix the tree or a panel was holding, with its count
/// or `g`, is dropped: none of it reaches nvim, so the chord runs as its
/// own mapping and no window leave is recorded.
fn forward_invocation(
    model: &mut Model,
    keys: Vec<String>,
    feature: Option<&str>,
    modal_was_open: bool,
) -> Vec<Effect> {
    // nvim reads the key after a pending CTRL-W as its follower with
    // mappings off and the modifier dropped (`<C-w><M-q>` closes a window),
    // and a forwarded `<C-w>` reads as a window leave, so the prefix is
    // dropped and never sent.
    model.pending_chord = None;
    super::list_keys::spend_pending_g(model);
    let mut effects = Vec::new();
    if !matches!(model.focus(), Focus::Pane(_))
        && focused_feature(model) != feature
        && !permission_owns_the_keys(model)
        && !floating_tile_focused(model)
    {
        effects.extend(route_key(model, "<Esc>".to_string(), modal_was_open));
    }
    for key in keys {
        effects.extend(engine_input(model, key));
    }
    if feature.is_none() && matches!(model.focus(), Focus::Pane(_)) {
        let seq = model.submit_hold.next_leave();
        effects.push(Effect::Rpc(RpcCall::ConfirmWindowLeave { seq }));
    }
    effects
}

/// A key for the browser tile: in insert mode the page's and while an
/// address is typed the address's, whatever it is, and in normal mode the
/// tile's own, with a key sequence nvim maps tried as from any surface
/// that types no text. While labels stand they are the tile's own too, but
/// `:` and a window command leave them and read as in normal mode.
fn browser_tile_key(model: &mut Model, notation: String, modal_was_open: bool) -> Vec<Effect> {
    if super::browser::takes_text(model) {
        return super::browser::browser_key(model, &notation).unwrap_or_default();
    }
    super::browser::pass_hints(model, &notation);
    sequence_key(model, notation, modal_was_open, super::browser::browser_key)
}

/// Whether the floating media tile holds the keyboard.
fn floating_media_focused(model: &Model) -> bool {
    matches!(model.focus(), Focus::Native(_))
        && matches!(
            model.focused_overlay().map(|ov| &ov.kind),
            Some(OverlayKind::Media(_))
        )
}

/// Whether a floating tile whose `<Esc>` ends what it plays or shows holds
/// the keyboard: the media tile, whose `<Esc>` stops the music, and the
/// browser, whose `<Esc>` closes the page.
fn floating_tile_focused(model: &Model) -> bool {
    floating_media_focused(model)
        || matches!(model.focus(), Focus::Native(_))
            && matches!(
                model.focused_overlay().map(|ov| &ov.kind),
                Some(OverlayKind::Browser(_))
            )
}

/// Whether the floating tile holding the keyboard is one its `<Esc>` would
/// end: the media tile, and the browser in normal mode with no key
/// pending. In insert, address and hint mode the browser's `<Esc>` leaves
/// that mode, and behind a pending key it drops the key.
fn esc_ends_floating_tile(model: &Model) -> bool {
    floating_media_focused(model)
        || floating_tile_focused(model)
            && super::browser::browser(model).is_some_and(|state| {
                state.mode() == crate::native::browser_view::BrowseMode::Normal
                    && state.pending().is_none()
            })
}

/// The feature whose floating surface holds the keyboard.
fn focused_feature(model: &Model) -> Option<&'static str> {
    match model.focused_overlay().map(|ov| &ov.kind)? {
        OverlayKind::Tree(_) => Some("tree"),
        OverlayKind::Ai => Some("ai"),
        OverlayKind::MessageHistory(_) => Some("notifications"),
        OverlayKind::Picker(_) => Some("picker"),
        OverlayKind::KeyLog(_) => Some("keys"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_media_tile_holds_the_keyboard_and_the_palette_does_not() {
        assert!(!engine_takes_keys(Focus::Pane(NativeSurface::Media)));
        assert!(engine_takes_keys(Focus::Pane(NativeSurface::Palette)));
    }

    /// A key no binding claims leaves a floating media tile playing and a
    /// floating browser tile open, in every modifier form a terminal sends:
    /// Meta and Alt, which arrive as the bytes of `<Esc>` and the key and go
    /// on to nvim whole, Super, Ctrl on a letter, and function keys bare and
    /// modified. That holds where the tile's `<Esc>` would end it: the media
    /// tile, and the browser in normal mode with no key pending. In insert,
    /// address and hint mode, and behind a pending key, the browser's
    /// `<Esc>` ends only that, so a Meta key is read as its `<Esc>` there as
    /// from any surface of view's own, and the tile stays.
    #[test]
    fn an_unbound_modified_key_ends_no_floating_tile() {
        use crate::msg::{BrowserCall, Key, MediaCall};
        use crate::native::browser_view::BrowseMode;
        use crate::native::open::{MediaMode, OpenConfig};
        const KEYS: &[&str] = &[
            "<M-x>", "<M-z>", "<M-:>", "<M-q>", "<A-x>", "<A-j>", "<D-x>", "<D-q>", "<C-x>",
            "<C-g>", "<F5>", "<F12>", "<S-F3>", "<M-F5>", "<C-F2>",
        ];
        fn resized() -> Msg {
            Msg::Resized {
                width: 80,
                height: 24,
            }
        }
        let media_tile = || {
            let mut m = Model::new();
            m.open = OpenConfig {
                media: true,
                media_mode: MediaMode::Pane,
                ..OpenConfig::default()
            };
            m.media_pane_available = true;
            let _ = crate::update::update(&mut m, resized());
            let _ = crate::update::update(
                &mut m,
                Msg::OpenPaths {
                    paths: vec!["a.flac".into()],
                },
            );
            m
        };
        let browser_tile = |mode: Option<BrowseMode>| {
            let mut m = Model::new();
            let _ = crate::update::update(&mut m, resized());
            let _ = crate::update::update(
                &mut m,
                Msg::FeatureInvoke {
                    generation: None,
                    feature: "browser".to_owned(),
                    verb: "open docs.rs".to_owned(),
                },
            );
            let state = m.overlays_mut().iter_mut().find_map(|o| match &mut o.kind {
                OverlayKind::Browser(state) => Some(state),
                _ => None,
            });
            if let Some(state) = state {
                match mode {
                    Some(mode) => {
                        let _ = state.set_mode(mode);
                    }
                    None => state.arm('g'),
                }
            }
            m
        };
        let browser_open = |m: &Model| {
            m.overlays()
                .iter()
                .any(|o| matches!(o.kind, OverlayKind::Browser(_)))
        };
        // the tile, whether its `<Esc>` ends it, and the fixture
        type Fixture = Box<dyn Fn() -> Model>;
        let tiles: [(&str, bool, Fixture); 6] = [
            ("media", true, Box::new(media_tile)),
            (
                "browser",
                true,
                Box::new(move || browser_tile(Some(BrowseMode::Normal))),
            ),
            (
                "browser insert",
                false,
                Box::new(move || browser_tile(Some(BrowseMode::Insert))),
            ),
            (
                "browser address",
                false,
                Box::new(move || browser_tile(Some(BrowseMode::Address))),
            ),
            (
                "browser hints",
                false,
                Box::new(move || browser_tile(Some(BrowseMode::Hints))),
            ),
            (
                "browser pending",
                false,
                Box::new(move || browser_tile(None)),
            ),
        ];
        for (tile, ended_by_esc, fixture) in &tiles {
            for key in KEYS {
                let mut m = fixture();
                let open = |m: &Model| {
                    if *tile == "media" {
                        super::super::media::media(m).is_some()
                    } else {
                        browser_open(m)
                    }
                };
                assert!(open(&m) && floating_tile_focused(&m), "{tile}: the fixture");
                assert_eq!(
                    esc_ends_floating_tile(&m),
                    *ended_by_esc,
                    "{tile}: the fixture"
                );
                assert!(
                    m.key_bindings.resolve(None, key).is_none(),
                    "{key} is bound"
                );
                let press = |m: &mut Model, notation: &str| {
                    crate::update::update(
                        m,
                        Msg::Key(Key {
                            notation: notation.to_owned(),
                        }),
                    )
                };
                let stops = |effects: &[Effect]| {
                    effects.iter().any(|e| {
                        matches!(
                            e,
                            Effect::Media(MediaCall::Stop { .. })
                                | Effect::Browser(BrowserCall::Stop { .. })
                        )
                    })
                };
                let effects = press(&mut m, key);
                let escaped = crate::native::keys::escaped_key(key);
                if let (Some(bare), false) = (&escaped, ended_by_esc) {
                    // read as the `<Esc>` and then the key, as before
                    let mut twin = fixture();
                    let mut typed = press(&mut twin, "<Esc>");
                    typed.extend(press(&mut twin, bare));
                    assert_eq!(stops(&effects), stops(&typed), "{tile} {key}: {effects:?}");
                    assert_eq!(open(&m), open(&twin), "{tile} {key}");
                    let modes = |m: &Model| {
                        super::super::browser::browser(m).map(|s| (s.mode(), s.pending()))
                    };
                    assert_eq!(modes(&m), modes(&twin), "{tile} {key}");
                    continue;
                }
                assert!(!stops(&effects), "{tile} {key}: {effects:?}");
                assert!(open(&m), "{tile} {key}: the tile closed");
                assert!(floating_tile_focused(&m), "{tile} {key}: the tile let go");
                if escaped.is_some() {
                    let sent: Vec<&str> = effects
                        .iter()
                        .filter_map(|e| match e {
                            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
                            _ => None,
                        })
                        .collect();
                    assert_eq!(sent, [*key], "{tile} {key}: {effects:?}");
                }
            }
        }
    }
}
