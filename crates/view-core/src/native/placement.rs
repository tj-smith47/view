//! Where each of view's own surfaces sits this session, and the counter
//! that tells one window-open from the next.
//!
//! The layouts are config, read once at startup and re-read when a user
//! changes one mid-session. They live in a table of their own beside the
//! model, because every surface reads the same table, and a field per
//! surface would be one fact per surface that has to agree.

use crate::events::WinHandle;
use crate::grid::registry::GridId;
use crate::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};

/// The placement of every surface, and the generation the next window-open
/// carries.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceState {
    layouts: [SurfaceLayout; NativeSurface::COUNT],
    /// What `view.toml` (its layers already applied) put each surface at,
    /// captured once by [`Self::set_layouts`] and never touched by a resize
    /// or a cycle step -- the `config` stop [`Self::advance_ring`]'s ring
    /// always returns to, whatever the ring has done to
    /// [`Self::layouts`] since.
    configured: [SurfacePlacement; NativeSurface::COUNT],
    /// The anchor `view.toml` put each surface at, captured alongside
    /// [`Self::configured`] and read by [`Self::advance_ring`] to resolve
    /// the anchor a ring step lands a surface on: a config anchor is only
    /// ever valid for the one placement it was written for (a corner is
    /// not a tile edge, a tile edge is not a float position), so the stop
    /// that placement was not configured for needs its own answer, and the
    /// stop it was falls straight back to this. A generic default could
    /// silently replace a real config value equal to it.
    configured_anchor: [Anchor; NativeSurface::COUNT],
    /// Whether each surface's size was written in `view.toml` or set by a
    /// resize. An unwritten size is resolved per placement on every ring
    /// step or toggle, the way [`Self::configured_anchor`] resolves the
    /// anchor, since the picture viewer's float share would leave the
    /// buffer a few columns beside a window that wide.
    sized: [bool; NativeSurface::COUNT],
    /// The shared three-position ring's own position: 0 is `config`, 1 is
    /// `windowed`, 2 is `overlay`. Starts at 0 -- every surface begins at
    /// its configured placement, so the first `cycle_surfaces` press has
    /// somewhere to advance *from* that is not itself.
    ring: u8,
    /// One counter per surface, never one shared by all of them: a ring step
    /// that carries two surfaces to `windowed` in the same fold issues two
    /// `OpenNativeWindow` calls before either reply lands, and a shared
    /// counter would answer for whichever call went last, dropping the
    /// other's handle and leaving nvim holding a scratch window view never
    /// claims.
    generation: [u64; NativeSurface::COUNT],
    /// Whether `generation`'s own open is still awaiting its reply. Nvim's
    /// `cmdline_show` can arrive twice in the one redraw batch one `update`
    /// call folds, and the palette's own open guard reads
    /// `grids().native_window`, which stays `None` until that reply is
    /// *applied* -- a step this same `update` call has not reached yet when
    /// it sees the batch's second `cmdline_show`. Without this, that second
    /// event read the guard as "not open yet" and issued a second
    /// `OpenNativeWindow`, opening two windows in nvim for one surface and
    /// leaving the first orphaned once the second's reply overwrote the
    /// claim.
    pending: [bool; NativeSurface::COUNT],
    /// The surfaces an engine restart closed out of their windows, which
    /// the replacement's `VimEnter` opens again.
    reopen: [bool; NativeSurface::COUNT],
    /// The cells view last asked nvim to size each surface's window to,
    /// and the generation of that request, until a placement reports those
    /// cells or comes after nvim reported that generation. A placement
    /// reported earlier predates the request, so its cells are no width the
    /// user chose. A placement at other cells after the report is the size
    /// nvim settled on, which is how a request nvim clamps is answered.
    /// The flag marks a request a terminal resize spread over the row or
    /// column, which nvim answers at the cells that row had room for.
    asked: [Option<(u16, u64, bool)>; NativeSurface::COUNT],
    /// The generation the last request view sent that changes a window's
    /// size carried. nvim reports it back with the layout once it has run
    /// that request.
    layout_generation: u64,
    /// The highest generation nvim has reported back.
    reported: u64,
    /// Each zoom the `window zoom` verb made. One per tabpage at most,
    /// since a zoom fills its tabpage. Every record is read at each layout
    /// nvim reports, and a record for another tabpage is left as it is.
    pub(crate) zooms: Vec<ZoomRecord>,
    /// [`Self::zoom_windows`] as the last frame's damage read it.
    painted_zooms: Vec<u64>,
    /// The last layout nvim reported, which the next one is read against
    /// for a size the person gave a surface in nvim.
    pub(crate) last_report: Option<LayoutReport>,
    /// The windowed surfaces whose window a terminal resize found on a
    /// tabpage nvim was not showing, or whose open it found unanswered,
    /// sized again from their share once nvim reports their tabpage or view
    /// knows the window.
    pub(crate) reshare: Vec<NativeSurface>,
}

/// nvim's report of the tiled windows on its current tabpage. Each request
/// of view's that changes a window's size sends one ahead of the redraw
/// that shows the request. Every other resize nvim makes sends one too,
/// ahead of its redraw, except while the command line is open, where the
/// report follows the redraw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutReport {
    /// The tabpage, as nvim addresses it.
    pub tab: u64,
    /// The generation of the last such request nvim has run.
    pub generation: u64,
    /// The window the zoom nvim keeps for the tabpage was made around, or
    /// 0 when it keeps none.
    pub zoom: u64,
    /// The current window.
    pub current: u64,
    /// `winwidth` and `winheight`, the size nvim grows a window the cursor
    /// enters to.
    pub focus: (u16, u16),
    /// Every tiled window on the tabpage.
    pub windows: Vec<WindowReport>,
}

/// One tiled window in a [`LayoutReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowReport {
    /// The window, as nvim addresses it.
    pub win: u64,
    /// Its columns.
    pub width: u16,
    /// Its rows, the winbar's included.
    pub height: u16,
    /// Its top row on the screen nvim lays out.
    pub row: u16,
    /// Its left column on the screen nvim lays out.
    pub col: u16,
    /// Whether it sits at the smallest width nvim's layout allows it.
    pub narrowest: bool,
    /// Whether it sits at the smallest height nvim's layout allows it.
    pub shortest: bool,
    /// The frame `winlayout()` holds it in, `None` for a window alone on
    /// its tabpage.
    pub frame: Option<Frame>,
}

/// The way a frame of nvim's layout lays its windows out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// Side by side, so a close in it hands columns.
    Row,
    /// Stacked, so a close in it hands rows.
    Column,
}

/// One zoom the `window zoom` verb made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoomRecord {
    /// The grid of the window the zoom fills the tabpage with.
    pub grid: GridId,
    /// That window, as nvim addresses it.
    pub win: WinHandle,
    /// Where the zoom stands.
    pub stage: Zoom,
    /// The tabpage, from nvim's answer to the press that zoomed.
    pub tab: Option<u64>,
    /// The generation the last press carried.
    pub generation: u64,
    /// Every laid-out window, its columns and its rows at the press that
    /// zoomed.
    pub before: Vec<(u64, u16, u16)>,
    /// Every tiled window, its columns and its rows in nvim's answer to
    /// that press, empty until it comes.
    pub shown: Vec<(u64, u16, u16)>,
    /// The windows of `shown` the cursor has entered since, the zoomed
    /// window excepted.
    pub entered: Vec<u64>,
    /// Each window nvim's answer to the press made smaller than in
    /// `before`, and whether it made it narrower and whether shorter, as
    /// that first answer gave it: `shown` moves to every later screen the
    /// zoom stands on.
    pub squeezed: Vec<(u64, bool, bool)>,
    /// The columns and rows the tiled windows of `shown` cover.
    pub screen: (u32, u32),
    /// [`screen`](Self::screen) as nvim's answer to the press that zoomed
    /// gave it, which a later screen leaves as it is.
    pub zoomed_on: (u32, u32),
    /// The windows of `before` that view opened for its own surfaces.
    pub surfaces: Vec<u64>,
}

/// Where a zoom the `window zoom` verb made stands, as nvim's reports after
/// the press show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zoom {
    /// Asked for, and nvim has not answered yet.
    Asked,
    /// nvim answered with the zoom made.
    Shown,
    /// The second press asked for the layout back, and nvim has not
    /// answered yet.
    Restoring,
}

impl Default for SurfaceState {
    fn default() -> Self {
        let layouts = SurfaceLayout::defaults();
        Self {
            configured: layouts.map(|layout| layout.placement),
            configured_anchor: layouts.map(|layout| layout.anchor),
            sized: [false; NativeSurface::COUNT],
            layouts,
            ring: 0,
            generation: [0; NativeSurface::COUNT],
            pending: [false; NativeSurface::COUNT],
            reopen: [false; NativeSurface::COUNT],
            asked: [None; NativeSurface::COUNT],
            layout_generation: 0,
            reported: 0,
            zooms: Vec::new(),
            painted_zooms: Vec::new(),
            last_report: None,
            reshare: Vec::new(),
        }
    }
}

impl SurfaceState {
    /// One surface's layout.
    #[must_use]
    pub fn layout(&self, surface: NativeSurface) -> SurfaceLayout {
        self.layouts
            .get(surface.index())
            .copied()
            .unwrap_or_else(|| SurfaceLayout::default_for(surface))
    }

    /// Whether `surface` takes a window in nvim's layout. A surface that
    /// does not floats over the buffer.
    #[must_use]
    pub fn windowed(&self, surface: NativeSurface) -> bool {
        matches!(self.layout(surface).placement, SurfacePlacement::Windowed)
    }

    /// Replaces every layout, which is what a config read answers with, and
    /// re-captures `Self::configured` from it -- a config reload (`:View`
    /// has none today, but a session that gains one owes the ring the new
    /// file's own answer) moves the ring's `config` stop along with
    /// everything else. `sized` says which surfaces had their `size`
    /// written; the others take each placement's default size as they move.
    pub fn set_layouts(
        &mut self,
        layouts: [SurfaceLayout; NativeSurface::COUNT],
        sized: [bool; NativeSurface::COUNT],
    ) {
        self.configured = layouts.map(|layout| layout.placement);
        self.configured_anchor = layouts.map(|layout| layout.anchor);
        self.sized = sized;
        self.layouts = layouts;
    }

    /// Replaces one surface's layout. Leaves `Self::configured` alone: a
    /// resize or a cycle step is runtime drift from the file's own answer,
    /// never a new one. A size other than the current one is kept across
    /// later ring steps and toggles.
    pub fn set_layout(&mut self, surface: NativeSurface, layout: SurfaceLayout) {
        let index = surface.index();
        if let Some(slot) = self.layouts.get_mut(index) {
            if slot.size != layout.size {
                if let Some(sized) = self.sized.get_mut(index) {
                    *sized = true;
                }
            }
            *slot = layout;
        }
    }

    /// Steps the shared ring to its next position and reports every
    /// surface's placement there, together with whether that is a change
    /// from the placement it had a moment ago -- what a caller needs to
    /// know whether anything open under it has to move.
    ///
    /// The ring runs `config -> windowed -> overlay -> config`, every
    /// surface at the one shared position: a per-surface ring would let
    /// two surfaces drift out of step with a press that names no surface at
    /// all to aim it at.
    ///
    /// The anchor moves with the placement: `view.toml` wrote one anchor
    /// for the one placement it configured, and that word is not always in
    /// the other placement's own vocabulary (a corner is not a tile edge,
    /// a tile edge is not a float position -- see
    /// [`SurfaceLayout::accepted_anchors`]). The stop this surface was
    /// configured for gets `configured_anchor` back exactly; either other
    /// stop gets that anchor when the vocabulary there already accepts it
    /// (a sidebar's edge holds across both), and its own placement default
    /// otherwise. Left unresolved, a ring step landing a surface on an
    /// anchor its own placement refuses reached `WinSplit::for_anchor` with
    /// a corner or `Center`, both of which resolve to `Left`, and opened a
    /// window at the left edge no config or ring position asked for.
    pub fn advance_ring(
        &mut self,
    ) -> [(NativeSurface, SurfacePlacement, bool); NativeSurface::COUNT] {
        self.ring = (self.ring + 1) % 3;
        let ring = self.ring;
        NativeSurface::ALL.map(|surface| {
            let index = surface.index();
            let target = match ring {
                1 => SurfacePlacement::Windowed,
                2 => SurfacePlacement::Overlay,
                _ => self.configured[index],
            };
            let changed = self.layouts[index].placement != target;
            self.layouts[index].placement = target;
            self.layouts[index].anchor =
                resolved_anchor(surface, target, self.configured_anchor[index]);
            if !self.sized[index] {
                self.layouts[index].size = SurfaceLayout::default_size_at(surface, target);
            }
            (surface, target, changed)
        })
    }

    /// The generation `surface`'s next window-open carries. Monotonic per
    /// surface, so a handle answering a call that surface's own open has
    /// since superseded is told from a live one by its number alone, and a
    /// second surface's own open in the same fold never touches this one's
    /// counter.
    pub fn next_generation(&mut self, surface: NativeSurface) -> u64 {
        let slot = &mut self.generation[surface.index()];
        *slot = slot.wrapping_add(1);
        self.pending[surface.index()] = true;
        // the open sizes the window from the share itself
        self.asked[surface.index()] = None;
        *slot
    }

    /// The generation the next request view sends that changes a window's
    /// size carries.
    pub fn next_layout_generation(&mut self) -> u64 {
        self.layout_generation = self.layout_generation.wrapping_add(1);
        self.layout_generation
    }

    /// The generation the last request that changes a window's size
    /// carried.
    #[cfg(test)]
    pub(crate) fn layout_generation(&self) -> u64 {
        self.layout_generation
    }

    /// Notes that view asked nvim to size `surface`'s window to `cells` in
    /// the request carrying `generation`, `spread` over its row or column
    /// for a terminal resize.
    pub fn ask_size(&mut self, surface: NativeSurface, cells: u16, generation: u64, spread: bool) {
        self.asked[surface.index()] = Some((cells, generation, spread));
    }

    /// Notes that nvim has run every request up to `generation`.
    pub fn note_report(&mut self, generation: u64) {
        self.reported = self.reported.max(generation);
    }

    /// Notes a placement of `surface`'s window at `cells`, which answers
    /// the request for that size, or any request nvim has reported.
    /// Whether it answers a request a terminal resize spread, whose cells
    /// are the room its row or column had and no width the user set.
    pub fn placed_at(&mut self, surface: NativeSurface, cells: u16) -> bool {
        let reported = self.reported;
        let asked = &mut self.asked[surface.index()];
        let answered = asked
            .filter(|&(want, generation, _)| want == cells || reported >= generation)
            .map(|(_, _, spread)| spread);
        if answered.is_some() {
            *asked = None;
        }
        answered == Some(true)
    }

    /// Whether a size view asked for `surface`'s window has not been
    /// reported yet.
    #[must_use]
    pub fn awaits_size(&self, surface: NativeSurface) -> bool {
        self.asked[surface.index()].is_some()
    }

    /// The window of each zoom the `window zoom` verb made that nvim has
    /// shown and that stands.
    #[must_use]
    pub fn zoomed_windows(&self) -> Vec<u64> {
        self.zooms
            .iter()
            .filter(|record| record.stage == Zoom::Shown)
            .map(|record| record.win.0)
            .collect()
    }

    /// The window of each zoom the `window zoom` verb asked for, from the
    /// press until nvim puts the layout back or answers with no zoom.
    #[must_use]
    pub fn zoom_windows(&self) -> Vec<u64> {
        self.zooms.iter().map(|record| record.win.0).collect()
    }

    /// Whether [`Self::zoom_windows`] changed since the last frame's damage
    /// was read. The frame painter draws a window too narrow for a frame
    /// differently inside a zoom, and a zoom can start or end with no
    /// window moving.
    pub(crate) fn zoom_changed(&self) -> bool {
        self.zooms
            .iter()
            .map(|record| record.win.0)
            .ne(self.painted_zooms.iter().copied())
    }

    /// [`Self::zoom_changed`], and records the zooms as painted.
    pub(crate) fn take_zoom_change(&mut self) -> bool {
        let changed = self.zoom_changed();
        if changed {
            self.painted_zooms = self.zoom_windows();
        }
        changed
    }

    /// The generation `surface`'s last window-open carried.
    #[must_use]
    pub fn generation(&self, surface: NativeSurface) -> u64 {
        self.generation[surface.index()]
    }

    /// Whether `surface`'s current generation is still waiting on its
    /// `OpenNativeWindow` reply -- the guard a caller that reacts to a
    /// redraw event (where a keystroke would come once) must add to "is there
    /// a window already", since the latter stays false until the reply is
    /// applied, several steps after the request that answers it was sent.
    #[must_use]
    pub fn pending_open(&self, surface: NativeSurface) -> bool {
        self.pending[surface.index()]
    }

    /// Marks `surface`'s current generation as answered, whether or not the
    /// reply's window handle was ultimately claimed.
    pub fn clear_pending(&mut self, surface: NativeSurface) {
        self.pending[surface.index()] = false;
    }

    /// Flips `surface` alone between [`SurfacePlacement::Windowed`] and
    /// [`SurfacePlacement::Overlay`], leaving the shared ring position and
    /// every other surface untouched -- `window float`'s own step, distinct
    /// from [`Self::advance_ring`], which moves every surface together.
    ///
    /// Answers with the placement `surface` now has and whether that is a
    /// change, on [`Self::advance_ring`]'s own terms, so a caller can reuse
    /// the same `retile_open_surface` a ring step already drives through.
    pub fn toggle_placement(&mut self, surface: NativeSurface) -> (SurfacePlacement, bool) {
        let index = surface.index();
        let target = match self.layouts[index].placement {
            SurfacePlacement::Windowed => SurfacePlacement::Overlay,
            SurfacePlacement::Overlay => SurfacePlacement::Windowed,
        };
        let changed = self.layouts[index].placement != target;
        self.layouts[index].placement = target;
        self.layouts[index].anchor =
            resolved_anchor(surface, target, self.configured_anchor[index]);
        if !self.sized[index] {
            self.layouts[index].size = SurfaceLayout::default_size_at(surface, target);
        }
        (target, changed)
    }

    /// Retires `surface`'s in-flight open without starting a new one: a
    /// close or a retile moved the surface on before the open's own reply
    /// landed. Bumps the generation so that reply reads as stale when it
    /// arrives (`native_window_opened` closes the window it names and
    /// claims nothing) and clears `pending`, since nothing here is waiting
    /// on the retired call's outcome any more.
    pub fn cancel_pending_open(&mut self, surface: NativeSurface) {
        let slot = &mut self.generation[surface.index()];
        *slot = slot.wrapping_add(1);
        self.pending[surface.index()] = false;
    }

    /// Records that an engine restart closed `surface` out of its window,
    /// so the replacement's `VimEnter` opens it again.
    pub fn mark_reopen(&mut self, surface: NativeSurface) {
        self.reopen[surface.index()] = true;
    }

    /// The surfaces [`Self::mark_reopen`] recorded, clearing the record.
    pub fn take_reopen(&mut self) -> Vec<NativeSurface> {
        let taken = std::mem::take(&mut self.reopen);
        NativeSurface::ALL
            .into_iter()
            .filter(|surface| taken[surface.index()])
            .collect()
    }
}

/// The anchor a ring step lands `surface` on at `target`: `configured`
/// (the anchor `view.toml`, or [`SurfaceLayout::defaults`] with nothing
/// configured, put it at) when `target`'s own vocabulary still accepts it,
/// that placement's own default otherwise. See [`SurfaceState::advance_ring`]'s
/// doc for why a stale anchor cannot simply carry over.
fn resolved_anchor(surface: NativeSurface, target: SurfacePlacement, configured: Anchor) -> Anchor {
    if SurfaceLayout::accepted_anchors(surface, target).contains(&configured) {
        return configured;
    }
    match target {
        SurfacePlacement::Windowed => SurfaceLayout::default_windowed_anchor(surface),
        _ => SurfaceLayout::default_for(surface).anchor,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::native::geometry::Anchor;

    #[test]
    fn a_surface_answers_its_own_layout_and_no_neighbours() {
        let mut state = SurfaceState::default();
        assert!(!state.windowed(NativeSurface::Tree));
        state.set_layout(
            NativeSurface::Tree,
            SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 25),
        );
        assert!(state.windowed(NativeSurface::Tree));
        assert_eq!(state.layout(NativeSurface::Tree).size, 25);
        assert!(!state.windowed(NativeSurface::Agent));
    }

    #[test]
    fn every_open_carries_a_generation_of_its_own() {
        let mut state = SurfaceState::default();
        let first = state.next_generation(NativeSurface::Tree);
        assert_eq!(state.generation(NativeSurface::Tree), first);
        assert_ne!(state.next_generation(NativeSurface::Tree), first);
    }

    // A ring step opening the tree and the agent panel in the same
    // fold issues one `next_generation` call per surface before either
    // reply lands -- a shared counter answers only the last call, and the
    // other surface's reply is dropped as stale, orphaning its window.
    #[test]
    fn two_surfaces_opened_in_one_step_keep_their_own_generation() {
        let mut state = SurfaceState::default();
        let tree_gen = state.next_generation(NativeSurface::Tree);
        let agent_gen = state.next_generation(NativeSurface::Agent);
        assert_eq!(state.generation(NativeSurface::Tree), tree_gen);
        assert_eq!(state.generation(NativeSurface::Agent), agent_gen);
        assert_eq!(
            state.generation(NativeSurface::Notifications),
            0,
            "a third surface's own counter must not move"
        );
    }

    // a single redraw batch can carry two `cmdline_show` events before
    // either one's `OpenNativeWindow` reply has been applied -- a guard
    // reading only `generation`/the grid registry sees both as "no window
    // yet" and opens the surface twice; `pending_open` is what a second
    // request within the same batch has to check.
    #[test]
    fn a_second_open_of_the_same_surface_reads_pending_until_its_reply_lands() {
        let mut state = SurfaceState::default();
        assert!(!state.pending_open(NativeSurface::Palette));
        let generation = state.next_generation(NativeSurface::Palette);
        assert!(
            state.pending_open(NativeSurface::Palette),
            "a request just issued must read pending until its reply lands"
        );
        state.clear_pending(NativeSurface::Palette);
        assert!(!state.pending_open(NativeSurface::Palette));
        assert_eq!(state.generation(NativeSurface::Palette), generation);
    }

    // an error reply clears `pending` too (there is no window to claim,
    // but the flag still has to let a later open through) -- the same
    // `clear_pending` call `native_window_open_failed` makes.
    #[test]
    fn a_failed_open_still_clears_pending_for_a_later_request() {
        let mut state = SurfaceState::default();
        state.next_generation(NativeSurface::Tree);
        assert!(state.pending_open(NativeSurface::Tree));
        state.clear_pending(NativeSurface::Tree);
        assert!(
            !state.pending_open(NativeSurface::Tree),
            "an error reply must not leave the surface refusing every \
             later open for the rest of the session"
        );
    }

    #[test]
    fn the_ring_runs_config_then_windowed_then_overlay_then_config() {
        let mut state = SurfaceState::default();
        state.set_layouts(
            [
                SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Left, 30),
                SurfaceLayout::new(SurfacePlacement::Overlay, Anchor::Right, 30),
                SurfaceLayout::new(SurfacePlacement::Overlay, Anchor::Center, 30),
                SurfaceLayout::new(SurfacePlacement::Overlay, Anchor::TopRight, 30),
                SurfaceLayout::new(SurfacePlacement::Overlay, Anchor::Center, 70),
                SurfaceLayout::new(SurfacePlacement::Windowed, Anchor::Right, 50),
                SurfaceLayout::new(SurfacePlacement::Overlay, Anchor::Center, 70),
            ],
            [true; NativeSurface::COUNT],
        );
        // windowed, every surface, whatever it was configured at
        for (_, placement, _) in state.advance_ring() {
            assert_eq!(placement, SurfacePlacement::Windowed);
        }
        // overlay, every surface
        for (_, placement, _) in state.advance_ring() {
            assert_eq!(placement, SurfacePlacement::Overlay);
        }
        // back to what `view.toml` named, per surface
        let back = state.advance_ring();
        assert_eq!(
            back[NativeSurface::Tree.index()].1,
            SurfacePlacement::Windowed
        );
        assert_eq!(
            back[NativeSurface::Agent.index()].1,
            SurfacePlacement::Overlay
        );
        assert_eq!(
            back[NativeSurface::Media.index()].1,
            SurfacePlacement::Windowed
        );
        // windowed again: the ring wraps past `config`
        for (_, placement, _) in state.advance_ring() {
            assert_eq!(placement, SurfacePlacement::Windowed);
        }
    }

    #[test]
    fn every_surface_round_trips_its_id() {
        assert_eq!(NativeSurface::ALL.len(), 7);
        for surface in NativeSurface::ALL {
            assert_eq!(NativeSurface::ALL[surface.index()], surface);
            assert_eq!(NativeSurface::from_id(surface.id()), Some(surface));
            assert_eq!(
                NativeSurface::from_scratch_name(&format!(
                    "{}{}",
                    crate::native::geometry::SCRATCH_NAME_PREFIX,
                    surface.id()
                )),
                Some(surface)
            );
            assert_eq!(
                surface.dotted_table(),
                format!("ui.surfaces.{}", surface.id())
            );
        }
        assert_eq!(NativeSurface::Media.id(), "media");
        assert_eq!(NativeSurface::Media.title(), "Media");
        assert_eq!(NativeSurface::Browser.id(), "browser");
        assert_eq!(NativeSurface::Browser.title(), "Browser");
    }

    #[test]
    fn media_and_the_browser_take_the_right_edge_windowed_by_default() {
        for surface in [NativeSurface::Media, NativeSurface::Browser] {
            let mut state = SurfaceState::default();
            assert_eq!(
                state.layout(surface).placement,
                SurfacePlacement::Overlay,
                "{surface:?}"
            );
            let (placement, changed) = state.toggle_placement(surface);
            assert_eq!((placement, changed), (SurfacePlacement::Windowed, true));
            let layout = state.layout(surface);
            assert_eq!((layout.anchor, layout.size), (Anchor::Right, 50));
            let windowed = state.advance_ring();
            let (_, placement, _) = windowed[surface.index()];
            assert_eq!(placement, SurfacePlacement::Windowed);
            assert_eq!(state.layout(surface).anchor, Anchor::Right);
        }
    }

    #[test]
    fn a_ring_step_reports_no_change_for_a_surface_already_there() {
        let mut state = SurfaceState::default();
        // Every surface starts at `Overlay` (the shipped default), so
        // `config` and `overlay` are the same placement here: the step from
        // `windowed` onto `overlay` is a real move, but the step from
        // `overlay` back onto `config` never moves anything -- only the
        // `changed` bit can tell those two arrivals apart, since the
        // placement value alone reads the same either way.
        state.advance_ring(); // windowed
        state.advance_ring(); // overlay (changed = true, from windowed)
        let unchanged = state.advance_ring(); // config, which is Overlay too
        for (_, placement, changed) in unchanged {
            assert_eq!(placement, SurfacePlacement::Overlay);
            assert!(
                !changed,
                "config and overlay are the same placement with nothing \
                 configured, so this step must report no change"
            );
        }
    }
}
