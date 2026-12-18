//! What `[ui] theme` does at the one moment it can do anything: nvim's own
//! `VimEnter`, after the user's config has finished sourcing.
//!
//! There is one palette in a view session and nvim owns it. A named
//! colorscheme is therefore a command sent to nvim, not a set of colors held
//! here -- view's chrome is derived from the highlight table nvim reports
//! afterwards, by the same path that derives it for a scheme the user's own
//! config chose.

use crate::model::Model;
use crate::msg::{Effect, ReplyToken, ReplyValue, RpcCall};

/// The effects nvim's `VimEnter` is owed, in the order it is owed them.
///
/// The reply's place in this list is not when it is sent. The loop holds a
/// `VimEnter` answer behind everything else the pass produces -- these
/// calls, and the takeover and attach a native session adds after them --
/// because the engine's startup chunk drains what it parked on the channel
/// as soon as this answer frees it, and what it finds parked is what the
/// settled screen is drawn from (`view::runtime`'s `dispatch`). Nothing
/// here may wait on nvim in the meantime: it is inside the `rpcrequest`
/// this answers and cannot serve a call that blocks on it.
pub(super) fn on_vim_enter(model: &mut Model, token: ReplyToken) -> Vec<Effect> {
    let mut effects = vec![
        Effect::Reply {
            token,
            value: ReplyValue::Nil,
        },
        // this is also the first moment the reading is final -- nvim opens
        // the files it was given, and replays their swap files, before
        // `VimEnter` fires
        Effect::Rpc(RpcCall::ProbeSwapRecovery {
            generation: model.supervision.renew_swap_probe(),
        }),
    ];
    // last, and only when the user named one: a scheme applied any earlier
    // is one the config sourcing right up to this event would replace, and
    // `None` is not a scheme called "auto" -- the user named nothing, so
    // nothing is imposed and the chrome derives from wherever the config
    // ended
    if let Some(name) = &model.colorscheme {
        effects.push(Effect::Rpc(RpcCall::Colorscheme { name: name.clone() }));
    }
    // a replacement engine starts with no fit hook, so every `VimEnter`
    // hands it over again
    effects.extend(model.fit_active_call().map(Effect::Rpc));
    // a replacement engine starts with no hand-off either
    effects.extend(super::open::handoff_call(model));
    // a replacement engine's `VimEnter`: the surfaces the restart closed out
    // of the dead engine's windows. Empty on the first launch
    effects.extend(super::surfaces::reopen_after_restart(model));
    // and the review it took the buffer of, which binds from `update` once
    // any branch replay is done
    super::review::note_engine_started(model);
    effects
}

/// What a colorscheme nvim could not find owes the user: the name they wrote
/// and where they wrote it, so the fix is one edit away.
///
/// The derived chrome stands untouched. A name nvim cannot load changes
/// nothing about the highlight table it is already reporting, so the frame
/// after this notice is byte-for-byte the frame a session that named nothing
/// would have painted.
pub(super) fn on_colorscheme_missing(model: &mut Model, name: &str) -> Vec<Effect> {
    model.engine.record_native_notice(
        format!(
            "The editor cannot find the colorscheme {name} that [ui] theme names, so view's \
             chrome follows the colorscheme your own config ends on this session. Set [ui] \
             theme to an installed colorscheme."
        ),
        false,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::msg::{EngineRequest, Msg};
    use crate::theme::Theme;
    use crate::update::update;

    /// Every colorscheme call one `VimEnter` produced, in order.
    fn schemes(effects: &[Effect]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|eff| match eff {
                Effect::Rpc(RpcCall::Colorscheme { name }) => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    fn vim_enter(model: &mut Model) -> Vec<Effect> {
        update(
            model,
            Msg::EngineRequest(EngineRequest::VimEnter {
                token: ReplyToken { msgid: 7 },
                leader: crate::msg::DEFAULT_MAPLEADER.to_string(),
            }),
        )
    }

    /// One call, and only when a name was resolved. The count is the
    /// assertion, not merely the presence: `VimEnter` is dispatched from
    /// two places (the presink a fast config fires it into, and the
    /// steady-state loop a slow one reaches), and a scheme applied twice
    /// would run a user's colorscheme file twice on every launch.
    #[test]
    fn a_named_theme_issues_one_colorscheme_call() {
        let mut model = Model::new();
        model.colorscheme = Some("gruvbox".to_string());
        let effects = vim_enter(&mut model);
        assert_eq!(schemes(&effects), vec!["gruvbox"]);
        assert!(
            matches!(effects.first(), Some(Effect::Reply { .. })),
            "the reply still leads: nvim is blocked inside the request this answers, so a call \
             ahead of it waits on the engine that is waiting on view -- {effects:?}"
        );
    }

    /// The `auto` half of the same key. `None` is not a colorscheme called
    /// "auto": the user named nothing, so nothing is imposed and the chrome
    /// derives from wherever their own config ended.
    #[test]
    fn an_unnamed_theme_issues_no_colorscheme_call() {
        let mut model = Model::new();
        let effects = vim_enter(&mut model);
        assert!(
            schemes(&effects).is_empty(),
            "a session that named no scheme sent one anyway: {effects:?}"
        );
        assert!(
            effects
                .iter()
                .any(|eff| matches!(eff, Effect::Rpc(RpcCall::ProbeSwapRecovery { .. }))),
            "and everything `VimEnter` already owed is still owed: {effects:?}"
        );
    }

    use crate::events::UiEvent;
    use crate::hl::{LevelColors, SchemeReading, SyntaxColors};

    /// habamax's colours, as the running session starts on.
    const OLD: SchemeReading = SchemeReading {
        fg: Some(0xbc_bcbc),
        bg: Some(0x1c_1c1c),
        function_fg: Some(0x87_afaf),
        statement_fg: Some(0xaf_87af),
        levels: LevelColors {
            error: Some(0xd7_5f5f),
            warn: Some(0xd7_af5f),
            info: Some(0x5f_87af),
            hint: Some(0x87_af87),
        },
        syntax: SyntaxColors {
            constant: Some(0xd7_af5f),
            preproc: Some(0xaf_87af),
            comment: Some(0x76_7676),
        },
    };

    /// blue's colours, the scheme a switcher applies.
    const NEW: SchemeReading = SchemeReading {
        fg: Some(0xff_d700),
        bg: Some(0x00_0087),
        function_fg: Some(0xff_ffff),
        statement_fg: Some(0xff_ff00),
        levels: LevelColors {
            error: Some(0xff_0000),
            warn: Some(0xff_ff00),
            info: Some(0x00_ffff),
            hint: Some(0x00_ff00),
        },
        syntax: SyntaxColors {
            constant: Some(0xff_af00),
            preproc: Some(0xff_00ff),
            comment: Some(0x87_87af),
        },
    };

    fn redraw(model: &mut Model, events: Vec<UiEvent>) {
        let _ = update(model, Msg::Redraw(events));
    }

    fn wire_defaults(reading: SchemeReading) -> UiEvent {
        UiEvent::DefaultColorsSet {
            fg: reading.fg,
            bg: Some(reading.bg.unwrap_or(0)),
            sp: None,
        }
    }

    /// A session that reached `reading` the way it does without the
    /// bridge: the defaults on the wire, then both probe replies.
    fn settled_on(reading: SchemeReading) -> Model {
        let mut model = Model::new();
        redraw(&mut model, vec![wire_defaults(reading), UiEvent::Flush]);
        let generation = model.engine.hl().probe_generation();
        let _ = update(
            &mut model,
            Msg::HlProbeReply {
                generation,
                fg: reading.fg,
                bg: reading.bg,
            },
        );
        let _ = update(
            &mut model,
            Msg::AccentProbeReply {
                generation,
                function_fg: reading.function_fg,
                statement_fg: reading.statement_fg,
                levels: reading.levels,
                syntax: reading.syntax,
            },
        );
        model
    }

    /// The frame painted from the batch a switch flushes is the new
    /// scheme's whole: the bridge's reading reaches the model ahead of that
    /// batch's highlights, in the order nvim writes them (the reading, then
    /// `hi clear`'s defaults, then the scheme's own), so no colour in it
    /// waits for a probe reply the paint loop never awaits.
    #[test]
    fn the_batch_a_scheme_switch_flushes_derives_the_new_scheme_whole() {
        let mut model = settled_on(OLD);
        redraw(
            &mut model,
            vec![
                UiEvent::SchemeRead(NEW),
                wire_defaults(OLD),
                wire_defaults(NEW),
                UiEvent::Flush,
            ],
        );
        assert_eq!(
            Theme::from_hl(model.engine.hl()),
            Theme::from_hl(settled_on(NEW).engine.hl()),
            "the first frame after the switch mixes in the old scheme's probed colours"
        );
    }

    /// A scheme with no background of its own puts the ambiguous zero on
    /// the wire, which the theme holds back while a probe is out. The
    /// reading answers it, so the old scheme's background does not stay on
    /// screen under the new foreground.
    #[test]
    fn a_switch_to_a_scheme_with_no_background_paints_none_at_once() {
        let transparent = SchemeReading { bg: None, ..NEW };
        let mut model = settled_on(OLD);
        redraw(
            &mut model,
            vec![
                UiEvent::SchemeRead(transparent),
                wire_defaults(transparent),
                UiEvent::Flush,
            ],
        );
        let theme = Theme::from_hl(model.engine.hl());
        assert_eq!(theme.bg, None, "the old background survived the switch");
        assert_eq!(theme, Theme::from_hl(settled_on(transparent).engine.hl()));
    }

    /// A scheme that keeps `Normal` sends no `default_colors_set`, so the
    /// reading alone moves the probed groups, and an accent reply answering
    /// a probe sent before the switch is stale and dropped.
    #[test]
    fn a_probe_reply_from_before_the_switch_does_not_undo_the_reading() {
        let same_normal = SchemeReading {
            fg: OLD.fg,
            bg: OLD.bg,
            ..NEW
        };
        let mut model = settled_on(OLD);
        let before = model.engine.hl().probe_generation();
        redraw(
            &mut model,
            vec![UiEvent::SchemeRead(same_normal), UiEvent::Flush],
        );
        let _ = update(
            &mut model,
            Msg::AccentProbeReply {
                generation: before,
                function_fg: OLD.function_fg,
                statement_fg: OLD.statement_fg,
                levels: OLD.levels,
                syntax: OLD.syntax,
            },
        );
        assert_eq!(
            Theme::from_hl(model.engine.hl()).accent().fg,
            NEW.function_fg,
            "a reply read before the switch put the old accent back"
        );
    }

    /// The probes a batch's effects send, by the generation each carries.
    fn probes(effects: &[Effect]) -> (Vec<u64>, Vec<u64>) {
        let mut defaults = Vec::new();
        let mut accents = Vec::new();
        for effect in effects {
            match effect {
                Effect::Rpc(RpcCall::GetDefaultHl { generation }) => defaults.push(*generation),
                Effect::Rpc(RpcCall::GetAccentHl { generation }) => accents.push(*generation),
                _ => {}
            }
        }
        (defaults, accents)
    }

    /// A reading is the last word only until something after it changes the
    /// scheme: a user `ColorScheme` handler that runs after view's, or a
    /// scheme whose own `:redraw` sent its defaults ahead of the reading. So
    /// the reading sends both probes on the generation it opens, and their
    /// replies, read inside nvim after the reading was, replace it.
    #[test]
    fn a_reading_probes_its_own_generation_and_a_later_reply_wins() {
        let mut model = settled_on(OLD);
        let midway = update(
            &mut model,
            Msg::Redraw(vec![wire_defaults(NEW), UiEvent::Flush]),
        );
        let (stale, _) = probes(&midway);
        let read = update(
            &mut model,
            Msg::Redraw(vec![UiEvent::SchemeRead(NEW), UiEvent::Flush]),
        );
        let generation = model.engine.hl().probe_generation();
        assert_eq!(
            probes(&read),
            (vec![generation], vec![generation]),
            "the reading sent no probe on the generation it opened: {read:?}"
        );
        assert_ne!(stale, vec![generation]);

        let handled = SchemeReading { bg: None, ..NEW };
        for &generation in stale.iter().chain([generation].iter()) {
            let _ = update(
                &mut model,
                Msg::HlProbeReply {
                    generation,
                    fg: handled.fg,
                    bg: handled.bg,
                },
            );
            let _ = update(
                &mut model,
                Msg::AccentProbeReply {
                    generation,
                    function_fg: OLD.function_fg,
                    statement_fg: handled.statement_fg,
                    levels: handled.levels,
                    syntax: handled.syntax,
                },
            );
        }
        let theme = Theme::from_hl(model.engine.hl());
        assert_eq!(
            theme.bg, None,
            "the reading's background outlived the reply read after it"
        );
        assert_eq!(
            theme.accent().fg,
            OLD.function_fg,
            "the reading's accent outlived the reply read after it"
        );
    }

    #[test]
    fn a_missing_colorscheme_keeps_the_derived_theme_and_records_a_notice() {
        let mut model = Model::new();
        model.colorscheme = Some("nonexistent-scheme".to_string());
        let before = Theme::from_hl(model.engine.hl());

        let _ = update(
            &mut model,
            Msg::ColorSchemeMissing {
                name: "nonexistent-scheme".to_string(),
            },
        );

        let notices: Vec<String> = model
            .engine
            .messages
            .visible_lines(40)
            .into_iter()
            .map(|spans| spans.into_iter().map(|s| s.text).collect::<String>())
            .collect();
        assert_eq!(notices.len(), 1, "exactly one notice, got {notices:?}");
        assert!(
            notices[0].starts_with("The editor ")
                && notices[0]
                    .trim_end()
                    .ends_with("Set [ui] theme to an installed colorscheme."),
            "{notices:?}"
        );
        for fact in ["nonexistent-scheme", "[ui] theme"] {
            assert!(
                notices[0].contains(fact),
                "{fact} is missing from {:?}",
                notices[0]
            );
        }
        assert_eq!(
            Theme::from_hl(model.engine.hl()),
            before,
            "a scheme nvim never loaded moved no highlight, so the chrome the frame derives is \
             the one an unnamed session would have derived"
        );
    }
}
