//! The highlight table nvim's `hl_attr_define`/`default_colors_set` events
//! populate, kept free of any rendering-backend type so `view-core` stays
//! usable by any frontend.

/// One highlight group's rendering attributes, decoded from `hl_attr_define`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HlAttr {
    /// Foreground color, or `None` to fall back to the default.
    pub fg: Option<u32>,
    /// Background color, or `None` to fall back to the default.
    pub bg: Option<u32>,
    /// Whether the group renders bold.
    pub bold: bool,
    /// Whether the group renders italic.
    pub italic: bool,
    /// Whether the group renders underlined.
    pub underline: bool,
    /// Whether foreground and background swap for this group.
    pub reverse: bool,
}

/// One `nvim_get_hl(0, {name = "Normal"})` probe reply, tagged with the
/// `DefaultColorsSet` generation it answers. The probe exists because
/// `default_colors_set`'s wire value is ambiguous: nvim sends `rgb_bg = 0`
/// both when `Normal` has no background at all (the terminal's own default
/// should show through) and when a colorscheme genuinely sets `guibg =
/// #000000`. The probe reply's `fg`/`bg` map keys are present only when the
/// color is genuinely set, which is what disambiguates the two cases; a
/// missing key becomes `None` here, decoded by `view-engine` from the raw
/// reply before it ever reaches this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbedDefaults {
    /// The `HlTable::probe_generation` this reply answers.
    pub generation: u64,
    /// The probe-confirmed default foreground, or `None` if genuinely unset.
    pub fg: Option<u32>,
    /// The probe-confirmed default background, or `None` if genuinely unset.
    pub bg: Option<u32>,
}

/// What the bridge reads from nvim the moment a colorscheme finishes
/// loading: `Normal`'s colours, unambiguous the way a [`ProbedDefaults`]
/// reply is, and every group the probes read. It travels in the redraw
/// stream ahead of the flush that repaints the new scheme, so the frame
/// that flush paints already has every colour the scheme decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SchemeReading {
    /// `Normal`'s foreground, or `None` if the scheme sets none.
    pub fg: Option<u32>,
    /// `Normal`'s background, or `None` if the scheme sets none.
    pub bg: Option<u32>,
    /// `Function`'s foreground.
    pub function_fg: Option<u32>,
    /// `Statement`'s foreground.
    pub statement_fg: Option<u32>,
    /// The diagnostic levels' foregrounds.
    pub levels: LevelColors,
    /// The syntax foregrounds a tree row's git glyphs take.
    pub syntax: SyntaxColors,
}

/// The highlight table: default colors plus every highlight group defined
/// so far, keyed by the `hl_id` `grid_line` cells reference.
///
/// Every cell on screen resolves its style through this table, so the table
/// is a paint input exactly as [`crate::grid::Grid`] is, and tracks its own
/// changes the same way: state is private, mutation goes through the
/// methods below, and each of them records that the resolved styles moved.
/// [`crate::model::Model::take_paint_damage`] folds that record into the
/// frame's damage, which is what keeps a colorscheme change from repainting
/// one damaged row over an otherwise stale screen. See `HlTable::take_dirty`.
#[derive(Debug, Clone)]
pub struct HlTable {
    /// Default foreground, or `None` if nvim has not set one yet. Wire-
    /// ambiguous (see [`ProbedDefaults`]); `Theme::from_hl` prefers
    /// `confirmed` once its generation matches `probe_generation`.
    default_fg: Option<u32>,
    /// Default background, or `None` if nvim has not set one yet. Same
    /// wire ambiguity as `default_fg`.
    default_bg: Option<u32>,
    /// Highlight groups by id.
    attrs: std::collections::HashMap<u64, HlAttr>,
    /// Builtin UI element highlight group names (`"StatusLine"`,
    /// `"TabLineSel"`, `"Pmenu"`, ...) to the `hl_id` they currently
    /// resolve through `attrs`, populated by `hl_group_set` events. Chrome
    /// with no grid cell of its own (the tabline, the popup menu, ...)
    /// looks its style up here instead of holding a per-element `hl_id`
    /// directly, the same way a grid cell's `hl_id` looks itself up in
    /// `attrs`.
    groups: std::collections::HashMap<String, u64>,
    /// Bumped by every [`HlTable::set_default_colors`]; the `nvim_get_hl`
    /// probe effect emitted for that event carries this generation, so its
    /// eventual reply can be matched back to the event that requested it (or
    /// dropped as stale). See [`ProbedDefaults`] and `Theme::from_hl`.
    probe_generation: u64,
    /// The most recent accepted probe reply. `None` before the very first
    /// reply ever lands. May still be one generation stale relative to a
    /// `default_colors_set` that has fired since this reply arrived; reading
    /// this alone is never enough to know whether it is current -- compare
    /// `.generation` against [`HlTable::probe_generation`] first, exactly
    /// what `Theme::from_hl` does.
    confirmed: Option<ProbedDefaults>,
    /// What the accent role resolves from. nvim broadcasts neither of the
    /// two syntax groups through `hl_group_set`, so both arrive by probe.
    accent: AccentInputs,
    /// The four diagnostic levels' foregrounds. `hl_group_set` broadcasts
    /// the builtin UI groups alone, and the `Diagnostic*` groups are none
    /// of them, so these arrive by probe too.
    levels: LevelColors,
    /// The syntax groups a tree row's git glyphs take, which arrive by
    /// probe for the reason `accent` does.
    syntax: SyntaxColors,
    /// Whether any of the above changed since the last [`HlTable::take_dirty`].
    dirty: bool,
    /// See [`HlTable::revision`].
    revision: u64,
}

/// The colours the accent role resolves through, in preference order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccentInputs {
    /// The colour the user named in `[ui.tokens] accent`.
    pub token: Option<u32>,
    /// `Function`'s probed foreground.
    pub function_fg: Option<u32>,
    /// `Statement`'s probed foreground.
    pub statement_fg: Option<u32>,
}

/// The probed foregrounds of `DiagnosticError`, `DiagnosticWarn`,
/// `DiagnosticInfo` and `DiagnosticHint`, `None` where the colorscheme
/// sets none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LevelColors {
    /// `DiagnosticError`'s foreground.
    pub error: Option<u32>,
    /// `DiagnosticWarn`'s foreground.
    pub warn: Option<u32>,
    /// `DiagnosticInfo`'s foreground.
    pub info: Option<u32>,
    /// `DiagnosticHint`'s foreground.
    pub hint: Option<u32>,
}

/// The probed foregrounds of `Constant`, `PreProc` and `Comment`, `None`
/// where the colorscheme sets none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyntaxColors {
    /// `Constant`'s foreground.
    pub constant: Option<u32>,
    /// `PreProc`'s foreground.
    pub preproc: Option<u32>,
    /// `Comment`'s foreground.
    pub comment: Option<u32>,
}

impl HlTable {
    /// An empty table: no defaults, no groups, no probe reply yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            default_fg: None,
            default_bg: None,
            attrs: std::collections::HashMap::new(),
            groups: std::collections::HashMap::new(),
            probe_generation: 0,
            confirmed: None,
            accent: AccentInputs::default(),
            levels: LevelColors::default(),
            syntax: SyntaxColors::default(),
            dirty: false,
            revision: 0,
        }
    }

    /// The raw default foreground last set on the wire; see the field docs
    /// for why `Theme::from_hl` prefers a matching [`HlTable::confirmed`].
    #[must_use]
    pub fn default_fg(&self) -> Option<u32> {
        self.default_fg
    }

    /// The raw default background last set on the wire, wire-ambiguous for
    /// the value `Some(0)`; see [`ProbedDefaults`].
    #[must_use]
    pub fn default_bg(&self) -> Option<u32> {
        self.default_bg
    }

    /// `hl_id`'s attributes, or `None` if nvim has not defined that id.
    #[must_use]
    pub fn attr(&self, hl_id: u64) -> Option<HlAttr> {
        self.attrs.get(&hl_id).copied()
    }

    /// Every id nvim has defined, with its attributes, in no order.
    pub(crate) fn attrs(&self) -> impl Iterator<Item = (u64, HlAttr)> + '_ {
        self.attrs.iter().map(|(id, attr)| (*id, *attr))
    }

    /// The `hl_id` a builtin UI element name currently resolves to, or
    /// `None` before nvim has associated one.
    #[must_use]
    pub fn group(&self, name: &str) -> Option<u64> {
        self.groups.get(name).copied()
    }

    /// The generation the next probe reply must carry to be accepted.
    #[must_use]
    pub fn probe_generation(&self) -> u64 {
        self.probe_generation
    }

    /// The most recent accepted probe reply, current only when its
    /// `generation` equals [`HlTable::probe_generation`].
    #[must_use]
    pub fn confirmed(&self) -> Option<ProbedDefaults> {
        self.confirmed
    }

    /// Records new default colors and opens a fresh probe generation for
    /// them, returning the generation the emitted `nvim_get_hl` probe must
    /// carry. The two are one operation because they are one fact: new
    /// defaults make any earlier probe reply answer a question that is no
    /// longer being asked, and leaving the generation behind would let a
    /// stale `confirmed` keep painting the previous colorscheme's
    /// disambiguated background.
    ///
    /// Dropping the returned generation leaves the new defaults with no
    /// probe to disambiguate them, so it is never correct to ignore it
    /// silently.
    #[must_use]
    pub fn set_default_colors(&mut self, fg: Option<u32>, bg: Option<u32>) -> u64 {
        self.default_fg = fg;
        self.default_bg = bg;
        self.probe_generation = self.probe_generation.wrapping_add(1);
        // the generation moves on every call, and touching unconditionally
        // is what re-derives the theme whenever that invalidates a
        // previously matching confirmed reply
        self.touch();
        self.probe_generation
    }

    /// Defines (or redefines) one highlight id's attributes.
    pub fn define_attr(&mut self, hl_id: u64, attr: HlAttr) {
        if self.attrs.get(&hl_id) == Some(&attr) {
            // a redefinition to the identical value resolves every cell to
            // the same style, so it is not a repaint. This is a defensive
            // guard: instrumenting the pinned engine across four plugin
            // sessions saw 0 identical resends in 498 definitions (it
            // allocates a fresh id per distinct attribute set, even across
            // colorscheme reloads), but the table must not depend on that,
            // since an engine that did resend would turn every resend into
            // a whole-frame repaint, giving back the frames the damage clip
            // exists to save
            return;
        }
        self.attrs.insert(hl_id, attr);
        self.touch();
    }

    /// Associates a builtin UI element name with the `hl_id` it resolves
    /// through.
    pub fn set_group(&mut self, name: String, hl_id: u64) {
        if self.groups.get(&name) == Some(&hl_id) {
            return;
        }
        self.groups.insert(name, hl_id);
        self.touch();
    }

    /// Accepts one probe reply as the confirmed disambiguation of the
    /// current defaults. The caller checks the reply's generation against
    /// [`HlTable::probe_generation`] first: a reordered stale reply must be
    /// dropped rather than overwrite a newer, already-correct answer.
    pub fn confirm_defaults(&mut self, probe: ProbedDefaults) {
        if self.confirmed == Some(probe) {
            return;
        }
        self.confirmed = Some(probe);
        self.touch();
    }

    /// Accepts the bridge's reading of a scheme that just loaded as the
    /// answer to every probe at once.
    ///
    /// It opens a generation of its own and confirms it, so a probe reply
    /// still in flight from before the switch is dropped as stale, and a
    /// `default_colors_set` nvim sends after the reading opens the next one
    /// as usual. The groups the probes read change here with `Normal`, in
    /// the same batch as the highlight definitions they belong with.
    ///
    /// Returns the generation it opened, which the probes are sent on: a
    /// handler that runs after the reading, or a scheme that flushed its
    /// defaults ahead of it, changes what the reading holds, and the
    /// probes' replies are read inside nvim after it was. Dropping the
    /// generation leaves such a change unread, as
    /// [`HlTable::set_default_colors`] says of its own.
    #[must_use]
    pub fn confirm_scheme(&mut self, reading: SchemeReading) -> u64 {
        self.probe_generation = self.probe_generation.wrapping_add(1);
        self.confirmed = Some(ProbedDefaults {
            generation: self.probe_generation,
            fg: reading.fg,
            bg: reading.bg,
        });
        self.accent.function_fg = reading.function_fg;
        self.accent.statement_fg = reading.statement_fg;
        self.levels = reading.levels;
        self.syntax = reading.syntax;
        self.touch();
        self.probe_generation
    }

    /// What the accent role resolves through right now.
    #[must_use]
    pub fn accent(&self) -> AccentInputs {
        self.accent
    }

    /// Records the colour the user named for the accent role.
    pub fn set_accent_token(&mut self, token: Option<u32>) {
        if self.accent.token == token {
            return;
        }
        self.accent.token = token;
        self.touch();
    }

    /// Records the two probed syntax foregrounds the accent falls back to.
    pub fn confirm_accent(&mut self, function_fg: Option<u32>, statement_fg: Option<u32>) {
        if (self.accent.function_fg, self.accent.statement_fg) == (function_fg, statement_fg) {
            return;
        }
        self.accent.function_fg = function_fg;
        self.accent.statement_fg = statement_fg;
        self.touch();
    }

    /// The probed diagnostic-level foregrounds a toast's frame takes.
    #[must_use]
    pub fn levels(&self) -> LevelColors {
        self.levels
    }

    /// Records the probed diagnostic-level foregrounds.
    pub fn confirm_levels(&mut self, levels: LevelColors) {
        if self.levels == levels {
            return;
        }
        self.levels = levels;
        self.touch();
    }

    /// The probed syntax foregrounds a tree row's git glyphs take.
    #[must_use]
    pub fn syntax(&self) -> SyntaxColors {
        self.syntax
    }

    /// Records the probed syntax foregrounds.
    pub fn confirm_syntax(&mut self, syntax: SyntaxColors) {
        if self.syntax == syntax {
            return;
        }
        self.syntax = syntax;
        self.touch();
    }

    /// Records that the resolved styles moved for a reason no single
    /// mutator above saw: a whole-table replacement, where the incoming
    /// table's own flag describes its construction rather than the swap.
    pub(crate) fn mark_dirty(&mut self) {
        self.touch();
    }

    fn touch(&mut self) {
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }

    /// A number that moves on every change to what this table resolves,
    /// and is never drained, so a copy built from this table can tell
    /// whether it is stale however many frames have taken the dirty flag.
    #[must_use]
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Drains whether anything here changed since the last call. Called once
    /// per frame by [`crate::model::Model::take_paint_damage`], which turns
    /// a `true` into whole-frame damage: a style change has no rows of its
    /// own, since it can restyle every cell on screen at once.
    ///
    /// Crate-private for the same reason [`crate::grid::Grid::take_dirty`]
    /// is: the highlight table is one of two paint inputs, and whoever
    /// drains it in isolation clips the next frame against a subset of what
    /// that frame paints from. Draining it here would leave the grid's own
    /// rows as the whole of the damage, which is exactly the one restyled
    /// stripe on an otherwise stale screen the fold exists to prevent.
    #[must_use]
    pub(crate) fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }
}

impl Default for HlTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scheme that moves only the probed groups sends no other highlight
    /// event, so the reading alone has to damage the whole frame, or the
    /// accent changes on no cell until something else repaints it.
    #[test]
    fn a_reading_damages_the_whole_frame() {
        let mut hl = HlTable::new();
        let _ = hl.take_dirty();
        let _ = hl.confirm_scheme(SchemeReading {
            function_fg: Some(0x87_afaf),
            ..SchemeReading::default()
        });
        assert!(hl.take_dirty(), "the reading left the frame undamaged");
    }
}
