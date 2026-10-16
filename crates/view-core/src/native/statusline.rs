//! The native statusline's segment state and its truncation policy.
//!
//! Every segment source is an event or a bridge callback -- see
//! `docs/statusline-wire-capture.md` -- so [`StatuslineState`] only ever
//! applies already-decoded text or counts; it does no RPC and reads no
//! buffer state itself. [`StatuslineState::view`] composes the current
//! segments into the three-zone [`StatuslineView`] `view-surface` already
//! knows how to lay out and paint.

use crate::native::views::{Span, StatuslineView, StyleRole};

/// Which zone of the bar a segment's text lands in once
/// [`StatuslineState::view`] assembles the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Zone {
    Left,
    Center,
    Right,
}

/// The mode word while the resize mode holds the keyboard.
pub const RESIZE_WORD: &str = "RESIZE";

/// The statusline's current segment text, one field per source in
/// [`SegmentUpdate`]. All fields start empty/absent -- an empty segment is
/// simply not rendered, matching the wire's own "empty content hides the
/// segment" convention (see `docs/statusline-wire-capture.md`).
#[non_exhaustive]
#[derive(Debug, Clone, Default)]
pub struct StatuslineState {
    /// `msg_showmode`'s content verbatim: mode text and macro-recording
    /// text arrive from nvim already fused with no separator (the spec
    /// requires macro recording stay visible), so this is never split or
    /// re-derived.
    mode: String,
    /// `msg_showcmd`'s content verbatim: pending count/operator/keys.
    showcmd: String,
    /// `msg_ruler`'s content verbatim: cursor position, only emitted while
    /// `laststatus=0` (the statusline feature's own supersession setting).
    ruler: String,
    /// The `search_count` `msg_show` kind's content verbatim.
    search_count: String,
    /// The current buffer's tail name, from the bridge's `buffer` trigger.
    file: String,
    /// The current buffer's modified flag, from the same trigger.
    modified: bool,
    /// `vim.diagnostic.count(0)` totals from the bridge's `DiagnosticChanged`
    /// callback. `None` until the first callback fires (distinct from
    /// `Some((0, 0))`, a buffer confirmed clean); both render as hidden, so
    /// the distinction only matters to a future consumer that cares whether
    /// diagnostics have been checked yet at all.
    diagnostics: Option<(u32, u32)>,
    /// The current git branch, from the bridge's git trigger group's
    /// `vim.system()` lookup. Empty means no repo or a failed lookup.
    git_branch: String,
    /// The current buffer's `filetype`, from the `buffer` trigger. Empty
    /// for a buffer nvim detected none for, which hides the segment.
    filetype: String,
    /// Whether the resize mode holds the keyboard, which the mode word
    /// shows in place of nvim's own.
    resizing: bool,
    /// Set by every update, drained by
    /// [`Model::take_paint_damage`](crate::model::Model::take_paint_damage).
    ///
    /// Under tiles these segments are painted in each frame's own edge
    /// rows, which lie outside every window's grid, so nvim raises no
    /// damage for them and a frame clipped to its damage would keep the
    /// reading before the update.
    dirty: bool,
}

/// One segment source updating [`StatuslineState`]. Seven variants though
/// the statusline feature row (spec's native-features table) names six
/// segments: mode, showcmd, file, diagnostics, git branch, ruler/position.
/// `Buffer` is added because "file, modified flag from Model's existing
/// buffer state" does not exist anywhere in the codebase (confirmed by
/// search) -- nothing tracks buffer identity today, so the statusline's
/// file segment needs its own bridge-sourced update like every other
/// segment. Additive over the row's six, `#[non_exhaustive]` so a future
/// segment can grow the same way without a breaking change.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SegmentUpdate {
    Mode(String),
    Showcmd(String),
    Ruler(String),
    SearchCount(String),
    Diagnostics {
        errors: u32,
        warnings: u32,
    },
    GitBranch(String),
    Buffer {
        name: String,
        modified: bool,
        filetype: String,
    },
}

impl StatuslineState {
    /// Applies one decoded segment update in place.
    pub fn apply(&mut self, update: SegmentUpdate) {
        self.dirty = true;
        match update {
            SegmentUpdate::Mode(text) => self.mode = text,
            SegmentUpdate::Showcmd(text) => self.showcmd = text,
            SegmentUpdate::Ruler(text) => self.ruler = text,
            SegmentUpdate::SearchCount(text) => self.search_count = text,
            SegmentUpdate::Diagnostics { errors, warnings } => {
                self.diagnostics = Some((errors, warnings));
            }
            SegmentUpdate::GitBranch(branch) => self.git_branch = branch,
            SegmentUpdate::Buffer {
                name,
                modified,
                filetype,
            } => {
                self.file = name;
                self.modified = modified;
                self.filetype = filetype;
            }
        }
    }

    /// Shows or takes down the resize mode's word.
    pub(crate) fn set_resizing(&mut self, on: bool) {
        self.dirty |= self.resizing != on;
        self.resizing = on;
    }

    /// The mode word: `RESIZE` while the resize mode holds the keyboard,
    /// nvim's own `msg_showmode` text otherwise.
    fn mode_word(&self) -> &str {
        if self.resizing {
            RESIZE_WORD
        } else {
            &self.mode
        }
    }

    /// Whether a segment changed since the last call.
    pub(crate) fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Clears the segments the engine both raises and retracts, for a
    /// connection being replaced.
    ///
    /// [`Self::mode`], [`Self::showcmd`], [`Self::ruler`] and
    /// [`Self::search_count`] arrive as `msg_showmode`/`msg_showcmd`/
    /// `msg_ruler`/`search_count` and are taken back by the same events
    /// carrying empty content -- which an engine that was killed mid-`d2` or
    /// mid-macro never sends, so the pending operator stays painted on the
    /// replacement's own bar. The replacement re-raises whatever is true of
    /// it, so clearing costs a frame of nothing.
    ///
    /// The other five ([`Self::file`], [`Self::modified`],
    /// [`Self::filetype`], [`Self::diagnostics`], [`Self::git_branch`]) are
    /// kept: they come from view's own bridge with no redraw event behind
    /// them, they still describe the buffers a restart recovers, and the
    /// replacement's bridge install re-fires them.
    ///
    /// [`Self::resizing`] is kept as well: it follows view's own resize
    /// mode, which a restart leaves standing.
    ///
    /// [`Self::dirty`] is set here, because this clears four segments the
    /// next frame has to repaint.
    pub fn forget_engine_segments(&mut self) {
        self.dirty = true;
        self.mode.clear();
        self.showcmd.clear();
        self.ruler.clear();
        self.search_count.clear();
    }

    /// Composes the current segments into a [`StatuslineView`] that fits
    /// `width` columns.
    ///
    /// Truncation drops whole segments, least-important first, rather than
    /// clipping any one segment's characters -- clipping a segment to
    /// illegible fragments would be worse than omitting it outright. Ranked
    /// most to least important: mode/macro (never dropped -- the spec
    /// requires macro recording stay visible even at the narrowest width),
    /// ruler, search count, file/modified, pending keys, diagnostics, git
    /// branch. `view-surface::overlay`'s own character-level `clip()` is
    /// still the last-resort fallback for whatever this leaves too long
    /// (e.g. a single segment's text alone exceeding `width`).
    ///
    /// Each segment carries the [`StyleRole`] a painter resolves through
    /// the active colorscheme -- see `StyleRole::chrome_group` -- rather
    /// than one flat style for the whole bar, so an error count and a
    /// warning count read as visibly distinct at a glance instead of both
    /// landing in plain text.
    #[must_use]
    pub fn view(&self, width: u16) -> StatuslineView {
        let mode = self.mode_word().to_string();

        // most to least important, matching the ranking documented above;
        // popping from the end below therefore drops least-important first
        let mut candidates: Vec<(Zone, Vec<Span>)> = Vec::new();
        if !self.ruler.is_empty() {
            candidates.push((
                Zone::Right,
                vec![Span::new(self.ruler.clone(), StyleRole::Ruler)],
            ));
        }
        if !self.search_count.is_empty() {
            candidates.push((
                Zone::Right,
                vec![Span::new(self.search_count.clone(), StyleRole::Ruler)],
            ));
        }
        if !self.file.is_empty() {
            let mut spans = vec![Span::new(self.file.clone(), StyleRole::File)];
            if self.modified {
                spans.push(Span::new(" [+]", StyleRole::Modified));
            }
            // inside the file's own candidate: a filetype with no file name
            // in front of it names nothing, so the two are dropped together
            // when the row runs out of room
            if !self.filetype.is_empty() {
                spans.push(Span::plain(format!(" {}", self.filetype)));
            }
            candidates.push((Zone::Center, spans));
        }
        if !self.showcmd.is_empty() {
            candidates.push((Zone::Left, vec![Span::plain(self.showcmd.clone())]));
        }
        if let Some((errors, warnings)) = self.diagnostics {
            if errors > 0 || warnings > 0 {
                let mut spans = Vec::new();
                if errors > 0 {
                    spans.push(Span::new(
                        format!("\u{25cf} {errors}"),
                        StyleRole::DiagnosticError,
                    ));
                }
                if warnings > 0 {
                    if !spans.is_empty() {
                        spans.push(Span::plain("  "));
                    }
                    spans.push(Span::new(
                        format!("\u{25b2} {warnings}"),
                        StyleRole::DiagnosticWarning,
                    ));
                }
                candidates.push((Zone::Center, spans));
            }
        }
        if !self.git_branch.is_empty() {
            candidates.push((
                Zone::Center,
                vec![Span::new(self.git_branch.clone(), StyleRole::GitBranch)],
            ));
        }

        while assembled_len(&mode, &candidates) > usize::from(width) && !candidates.is_empty() {
            candidates.pop();
        }

        let mut left = if mode.is_empty() {
            Vec::new()
        } else {
            vec![Span::new(mode, StyleRole::Mode)]
        };
        let mut center: Vec<Span> = Vec::new();
        let mut right: Vec<Span> = Vec::new();
        for (zone, spans) in candidates {
            match zone {
                Zone::Left => {
                    if !left.is_empty() {
                        left.push(Span::plain(" "));
                    }
                    left.extend(spans);
                }
                Zone::Center => {
                    if !center.is_empty() {
                        center.push(Span::plain("  "));
                    }
                    center.extend(spans);
                }
                Zone::Right => {
                    if !right.is_empty() {
                        right.push(Span::plain("  "));
                    }
                    right.extend(spans);
                }
            }
        }

        StatuslineView::from_spans(left, center, right)
    }

    /// The segments one tile's own frame edge carries, left to right, in
    /// the groups the painter separates with one space.
    ///
    /// Two sources, because two scopes: the mode and the pending keys are
    /// the session's and belong only to the tile the user is working in,
    /// while the position and the diagnostic counts are the window's own
    /// and come from the bridge's `window` trigger. The git branch is the
    /// session's lookup and reads the same on every tile.
    ///
    /// The position comes from `status`: nvim stops emitting `msg_ruler` the
    /// moment `laststatus` is 2, which is what tiles mode holds it at, so
    /// under tiles that segment has no other source.
    ///
    /// Which of them a tile carries is `kind`'s
    /// [`segments`](crate::model::TileKind::segments): the status's own, or
    /// the view surface's that took its window. The branch is read
    /// after startup, so a tile drawn before it lands carries none.
    ///
    /// No truncation here. A frame edge is as wide as its tile and the
    /// painter is what knows how many cells are left, so it drops whole
    /// groups off the end. This composer would have to be told the width. A
    /// group is what has to arrive whole: half a diagnostic count reads as
    /// the other half being zero.
    #[must_use]
    pub fn tile_segments(
        &self,
        kind: &crate::model::TileKind,
        status: &crate::model::WindowStatus,
        active: bool,
    ) -> Vec<Vec<Span>> {
        let shown = kind.segments();
        let mut groups: Vec<Vec<Span>> = Vec::new();
        // the resize mode's word shows on every kind of tile, since a
        // sidebar's own tile carries no mode and is the one being resized
        if active && (self.resizing || (shown.mode && !self.mode.is_empty())) {
            groups.push(vec![Span::new(self.mode_word(), StyleRole::Mode)]);
        }
        if shown.branch && !self.git_branch.is_empty() {
            groups.push(vec![Span::new(
                self.git_branch.clone(),
                StyleRole::GitBranch,
            )]);
        }
        if shown.diagnostics {
            groups.extend(tile_diagnostics(status));
        }
        if shown.position {
            groups.push(vec![Span::new(
                format!("{}:{}", status.row, status.col),
                StyleRole::Ruler,
            )]);
        }
        if shown.count {
            groups.push(vec![Span::new(
                format!("{}/{}", status.row, status.lines),
                StyleRole::Ruler,
            )]);
        }
        if shown.showcmd && active && !self.showcmd.is_empty() {
            groups.push(vec![Span::plain(self.showcmd.clone())]);
        }
        groups
    }
}

/// A tile's error and warning counts as one group, or none where both are
/// zero.
fn tile_diagnostics(status: &crate::model::WindowStatus) -> Option<Vec<Span>> {
    let mut diagnostics = Vec::new();
    if status.errors > 0 {
        diagnostics.push(Span::new(
            format!("E {}", status.errors),
            StyleRole::DiagnosticError,
        ));
    }
    if status.warnings > 0 {
        if !diagnostics.is_empty() {
            diagnostics.push(Span::plain(" "));
        }
        diagnostics.push(Span::new(
            format!("W {}", status.warnings),
            StyleRole::DiagnosticWarning,
        ));
    }
    (!diagnostics.is_empty()).then_some(diagnostics)
}

/// The row's approximate assembled width: `mode` plus every candidate's
/// spans, each group with a one-column separator budgeted in. An
/// approximation (real zone joins use two-column separators in `view`),
/// deliberately biased toward dropping a hair early rather than late --
/// `clip()` downstream is a hard character truncation, and a segment
/// surviving into that is worse than one dropped a column before it was
/// strictly required.
fn assembled_len(mode: &str, candidates: &[(Zone, Vec<Span>)]) -> usize {
    mode.chars().count()
        + candidates
            .iter()
            .map(|(_, spans)| spans.iter().map(|s| s.text.chars().count()).sum::<usize>() + 1)
            .sum::<usize>()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A zone's rendered text, ignoring which spans it is built from: most
    /// of this module's assertions are about which segments survive and in
    /// what order, not about role assignment, which the dedicated `_roles`
    /// tests below cover instead.
    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn recording_a_macro_is_always_visible() {
        // macro recording must stay visible; `msg_showmode`'s content is
        // rendered verbatim, per docs/statusline-wire-capture.md.
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Mode("recording @q".to_string()));
        let view = state.view(80);
        assert_eq!(text(&view.left), "recording @q");
    }

    #[test]
    fn mode_survives_even_at_the_narrowest_width() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Mode("recording @q".to_string()));
        state.apply(SegmentUpdate::Ruler("0,0-1         All".to_string()));
        state.apply(SegmentUpdate::GitBranch(
            "dev/p4-native-features".to_string(),
        ));
        let view = state.view(1);
        assert_eq!(text(&view.left), "recording @q");
    }

    #[test]
    fn showcmd_renders_pending_keys() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Showcmd("12".to_string()));
        let view = state.view(80);
        assert_eq!(text(&view.left), "12");
    }

    #[test]
    fn mode_and_showcmd_share_the_left_zone() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
        state.apply(SegmentUpdate::Showcmd("12".to_string()));
        let view = state.view(80);
        assert_eq!(text(&view.left), "-- INSERT -- 12");
    }

    #[test]
    fn ruler_renders_in_the_right_zone() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Ruler("1,26          All".to_string()));
        let view = state.view(80);
        assert_eq!(text(&view.right), "1,26          All");
    }

    #[test]
    fn search_count_renders_alongside_ruler() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Ruler("1,5           All".to_string()));
        state.apply(SegmentUpdate::SearchCount(
            "/cat            [2/2]".to_string(),
        ));
        let view = state.view(80);
        assert_eq!(
            text(&view.right),
            "1,5           All  /cat            [2/2]"
        );
    }

    #[test]
    fn diagnostics_hide_when_clean() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Diagnostics {
            errors: 0,
            warnings: 0,
        });
        let view = state.view(80);
        assert_eq!(text(&view.center), "");
    }

    #[test]
    fn diagnostics_render_counts_when_nonzero() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Diagnostics {
            errors: 2,
            warnings: 1,
        });
        let view = state.view(80);
        assert_eq!(text(&view.center), "\u{25cf} 2  \u{25b2} 1");
    }

    /// The mock-up in the task brief shows the error glyph and the warning
    /// glyph carrying visibly distinct styling; this is the assertion that
    /// they actually do, not just that the text reads right.
    #[test]
    fn diagnostic_glyphs_carry_distinct_error_and_warning_roles() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Diagnostics {
            errors: 2,
            warnings: 1,
        });
        let view = state.view(80);
        let error = view
            .center
            .iter()
            .find(|s| s.text.contains('2'))
            .expect("the error count span is present");
        let warning = view
            .center
            .iter()
            .find(|s| s.text.contains('1'))
            .expect("the warning count span is present");
        assert_eq!(error.role, StyleRole::DiagnosticError);
        assert_eq!(warning.role, StyleRole::DiagnosticWarning);
        assert_ne!(error.role, warning.role);
    }

    /// Mode, file, the modified marker, and git branch each resolve to
    /// their own role rather than one flat style for the whole bar.
    #[test]
    fn mode_file_modified_and_branch_carry_their_own_roles() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
        state.apply(SegmentUpdate::Buffer {
            name: "statusline.rs".to_string(),
            modified: true,
            filetype: String::new(),
        });
        state.apply(SegmentUpdate::GitBranch("main".to_string()));
        let view = state.view(80);

        assert_eq!(view.left, vec![Span::new("-- INSERT --", StyleRole::Mode)]);
        assert_eq!(
            view.center,
            vec![
                Span::new("statusline.rs", StyleRole::File),
                Span::new(" [+]", StyleRole::Modified),
                Span::plain("  "),
                Span::new("main", StyleRole::GitBranch),
            ]
        );
    }

    #[test]
    fn git_branch_renders_in_the_center_zone() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::GitBranch("main".to_string()));
        let view = state.view(80);
        assert_eq!(text(&view.center), "main");
    }

    #[test]
    fn buffer_renders_file_and_modified_marker() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Buffer {
            name: "statusline.rs".to_string(),
            modified: true,
            filetype: String::new(),
        });
        let view = state.view(80);
        assert_eq!(text(&view.center), "statusline.rs [+]");
    }

    #[test]
    fn unmodified_buffer_renders_without_a_marker() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Buffer {
            name: "statusline.rs".to_string(),
            modified: false,
            filetype: String::new(),
        });
        let view = state.view(80);
        assert_eq!(text(&view.center), "statusline.rs");
    }

    /// A fully populated bar at 200 columns: every segment present, nothing
    /// dropped.
    #[test]
    fn wide_width_keeps_every_segment() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
        state.apply(SegmentUpdate::Showcmd("12".to_string()));
        state.apply(SegmentUpdate::Ruler("1,26          All".to_string()));
        state.apply(SegmentUpdate::SearchCount("/cat [2/2]".to_string()));
        state.apply(SegmentUpdate::Buffer {
            name: "statusline.rs".to_string(),
            modified: true,
            filetype: String::new(),
        });
        state.apply(SegmentUpdate::Diagnostics {
            errors: 1,
            warnings: 2,
        });
        state.apply(SegmentUpdate::GitBranch(
            "dev/p4-native-features".to_string(),
        ));

        let view = state.view(200);
        assert_eq!(text(&view.left), "-- INSERT -- 12");
        assert_eq!(text(&view.right), "1,26          All  /cat [2/2]");
        assert_eq!(
            text(&view.center),
            "statusline.rs [+]  \u{25cf} 1  \u{25b2} 2  dev/p4-native-features"
        );
    }

    /// The same fully populated bar at a width that fits everything except
    /// the two least-important segments: git branch and diagnostics drop
    /// whole, rather than any segment's text being chopped mid-word, and
    /// every more-important segment survives intact.
    #[test]
    fn narrow_width_drops_least_important_segments_first() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
        state.apply(SegmentUpdate::Showcmd("12".to_string()));
        state.apply(SegmentUpdate::Ruler("1,26          All".to_string()));
        state.apply(SegmentUpdate::SearchCount("/cat [2/2]".to_string()));
        state.apply(SegmentUpdate::Buffer {
            name: "statusline.rs".to_string(),
            modified: true,
            filetype: String::new(),
        });
        state.apply(SegmentUpdate::Diagnostics {
            errors: 1,
            warnings: 2,
        });
        state.apply(SegmentUpdate::GitBranch(
            "dev/p4-native-features".to_string(),
        ));

        let view = state.view(64);
        assert_eq!(text(&view.left), "-- INSERT -- 12");
        assert_eq!(text(&view.right), "1,26          All  /cat [2/2]");
        assert_eq!(text(&view.center), "statusline.rs [+]");
    }

    /// At the narrowest realistic width, every segment but mode drops --
    /// dropped whole, never chopped mid-word.
    #[test]
    fn extremely_narrow_width_drops_every_segment_but_mode() {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
        state.apply(SegmentUpdate::Showcmd("12".to_string()));
        state.apply(SegmentUpdate::Ruler("1,26          All".to_string()));
        state.apply(SegmentUpdate::SearchCount("/cat [2/2]".to_string()));
        state.apply(SegmentUpdate::Buffer {
            name: "statusline.rs".to_string(),
            modified: true,
            filetype: String::new(),
        });
        state.apply(SegmentUpdate::Diagnostics {
            errors: 1,
            warnings: 2,
        });
        state.apply(SegmentUpdate::GitBranch(
            "dev/p4-native-features".to_string(),
        ));

        let view = state.view(12);
        assert_eq!(text(&view.left), "-- INSERT --");
        assert_eq!(text(&view.center), "");
        assert_eq!(text(&view.right), "");
    }

    #[test]
    fn empty_state_renders_an_empty_bar() {
        let state = StatuslineState::default();
        let view = state.view(80);
        assert_eq!(view, StatuslineView::new("", "", ""));
    }

    #[test]
    fn the_resize_mode_shows_its_word_where_the_mode_stands() {
        use crate::model::TileKind;
        use crate::native::geometry::NativeSurface;
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
        let _ = state.take_dirty();
        state.set_resizing(true);
        assert!(state.take_dirty(), "the word has to repaint");
        assert_eq!(text(&state.view(80).left), RESIZE_WORD);
        let tree = crate::model::WindowStatus {
            kind: TileKind::Native(NativeSurface::Tree),
            ..Default::default()
        };
        let first = |active| {
            state
                .tile_segments(&tree.kind, &tree, active)
                .first()
                .map(|group| text(group))
        };
        assert_eq!(
            first(true).as_deref(),
            Some(RESIZE_WORD),
            "on a sidebar's tile"
        );
        assert_eq!(first(false), None, "the word stays on the active tile");
        state.set_resizing(false);
        assert_eq!(text(&state.view(80).left), "-- INSERT --");
    }

    /// One state, one window: the fixture both position tests read, with a
    /// ruler that disagrees with the window's own numbers so whichever
    /// source a composer took is visible in its output.
    fn positioned() -> (StatuslineState, crate::model::WindowStatus) {
        let mut state = StatuslineState::default();
        state.apply(SegmentUpdate::Ruler("99,99".to_string()));
        let status = crate::model::WindowStatus {
            row: 42,
            col: 13,
            ..Default::default()
        };
        (state, status)
    }

    /// Every segment a kind's table row names is drawn and nothing else,
    /// and a branch not yet read leaves the tree panel's edge empty.
    #[test]
    fn a_tile_draws_the_segments_its_kind_names_and_no_other() {
        use crate::model::TileKind;
        use crate::native::geometry::NativeSurface;
        let (mut state, mut status) = positioned();
        state.apply(SegmentUpdate::Mode("-- INSERT --".to_string()));
        state.apply(SegmentUpdate::Showcmd("2d".to_string()));
        status.errors = 1;
        status.lines = 90;
        let drawn = |state: &StatuslineState, status: &crate::model::WindowStatus| {
            state
                .tile_segments(&status.kind, status, true)
                .iter()
                .map(|group| text(group))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            drawn(&state, &status),
            ["-- INSERT --", "E 1", "42:13", "2d"]
        );
        state.apply(SegmentUpdate::GitBranch("main".to_string()));
        for (kind, expected) in [
            (
                TileKind::File,
                vec!["-- INSERT --", "main", "E 1", "42:13", "2d"],
            ),
            (TileKind::Help, vec!["42:13"]),
            (TileKind::Quickfix, vec!["42/90"]),
            (TileKind::LocationList, vec!["42/90"]),
            (TileKind::Terminal, vec!["-- INSERT --"]),
            (TileKind::Native(NativeSurface::Tree), vec!["main"]),
            (
                TileKind::Sidebar {
                    filetype: String::new(),
                },
                vec!["main"],
            ),
            (TileKind::Native(NativeSurface::Agent), vec![]),
            (
                TileKind::Scratch {
                    filetype: String::new(),
                },
                vec!["E 1"],
            ),
        ] {
            status.kind = kind;
            assert_eq!(drawn(&state, &status), expected, "{:?}", status.kind);
        }
        state.apply(SegmentUpdate::GitBranch(String::new()));
        status.kind = TileKind::Native(NativeSurface::Tree);
        assert!(drawn(&state, &status).is_empty());
    }

    /// nvim stops sending `msg_ruler` the moment `laststatus` is 2, which
    /// is what tiles hold it at, so a tile that read the ruler would show
    /// the position frozen at the frame before the hold went in.
    #[test]
    fn the_position_segment_reads_the_window_trigger_under_tiles() {
        let (state, status) = positioned();
        let segments = text(&state.tile_segments(&status.kind, &status, true).concat());
        assert!(
            segments.contains("42:13"),
            "the window's own position is missing: {segments:?}"
        );
        assert!(
            !segments.contains("99,99"),
            "a tile took the session's ruler: {segments:?}"
        );
    }

    /// `"nvim"` mode holds `laststatus` at 0, which is the one setting nvim
    /// sends `msg_ruler` under, so the bar reads it and never the trigger.
    #[test]
    fn the_position_segment_reads_msg_ruler_under_nvim_mode() {
        let (state, _) = positioned();
        let view = state.view(80);
        assert_eq!(text(&view.right), "99,99");
    }
}
