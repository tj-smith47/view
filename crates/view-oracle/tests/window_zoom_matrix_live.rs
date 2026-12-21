//! Against real nvim: the `window zoom` verb in every layout shape a person
//! builds, against every way a zoom goes on or ends.
//!
//! The population is every setup a person runs ([`SETUPS`]: options and
//! config) by every layout ([`SHAPES`]) by every action that layout takes
//! ([`actions`]). A cell is one setup, one layout and one action from a
//! fresh session, and each setup and layout is a test of its own, named
//! `sNN::lMM`, so they run side by side. A cell nvim gives no reference
//! for is left out with its reason ([`pruned`]). `task test` runs two
//! cells of each action and at least one of each setup and each layout
//! ([`gated`]); `task zoom:matrix` runs every cell,
//! which takes over an hour on twelve cores, and `AXES_ONLY` narrows that
//! run to the actions it lists, separated by `;`. A cell that lays out other
//! than nvim does is listed in `window_zoom_matrix_known.tsv` with its
//! cause group and the checks it fails ([`reasons`]), and a run fails on a
//! listed cell that passes or fails other checks as well as on an unlisted
//! cell that fails. The gate runs no listed cell, so a listed cell that
//! passes is seen only by `task zoom:matrix`. Every cell checks the outcome
//! a person expects:
//!
//! - the second press puts the layout back exactly;
//! - a zoom the person makes of another window by hand is left as nvim
//!   made it, and the press after it either zooms that window as it does
//!   after the same hand zoom alone, or evens the windows out as nvim's
//!   `<C-w>=` after the same hand zoom does;
//! - the person's own `<C-w>=` lays the windows out as nvim's `<C-w>=` does
//!   on the layout before the zoom;
//! - a split while zoomed lays out as the same split on that layout does;
//! - closing the zoomed window lays the rest out as closing it without the
//!   zoom does, and closing another window and then pressing again lays
//!   the rest out as nvim's `<C-w>=` after the same close;
//! - a zoom stands through a row the command line takes and gives back,
//!   through a `:resize` of the zoomed window, which nvim fills again with
//!   the command line at its height, and through a global status line or
//!   a global winbar;
//! - a zoom stands through a terminal that shrinks or grows, and the press
//!   after it puts the layout from before the zoom back at the new size,
//!   the tree at its share of it; where the person's config evens the
//!   windows out on a resize, at once or from a callback it schedules, the
//!   zoom ends with that resize and the windows lay out as nvim's `<C-w>=`
//!   lays them out at the new size;
//! - a terminal resize with no zoom puts the tree at its share, the windows
//!   beside it sharing the rest of the resize in proportion to their
//!   widths before it, and where the config evens the windows out the
//!   layout is nvim's `<C-w>=` at the new size;
//! - a shrink and a resize back with no zoom return the layout exactly,
//!   and a window moved in between makes the widths it was moved to the
//!   proportions the resize back shares by;
//! - a shrink of windows as wide as each other lays them out as nvim's
//!   `<C-w>=` with the tree held lays them out at the new size, and a
//!   person's own `<C-w>=` after a shrink is left as nvim made it;
//!   a window at its minimum width and one holding `winfixwidth` come
//!   back exactly through 98, 80 and 98 columns and through 160, 80 and
//!   160, the tree at its share of 80; rows moved between two resizes
//!   leave the columns the resize back gives as they were;
//! - a resize while another tabpage is shown lays out the tree's tabpage,
//!   once it is shown again, as the same resize on it does, and a resize
//!   back returns the layout exactly;
//! - a window holding its width that a config's `VimResized` handler sets
//!   stands at the width the handler set it to, and one nvim moves to make
//!   room for the handler's set of another window comes back at its width;
//!   on a tabpage another was shown over during a resize, the held window
//!   stands at the width the handler last set it to there;
//! - a `<C-w>|` with no zoom, in the tree or in the window beside it, is a
//!   zoom by hand, and once the cursor has moved into the window it
//!   squeezed, and after a small resize of that window, the tree still
//!   reopens at the share it had;
//! - the tree closed and opened again while zoomed, once or twice, over a
//!   trip to another tabpage, or opened in the same burst as the press,
//!   leaves the layout from before or the one the same toggles leave with
//!   no zoom once the zoom ends; the press after the tree closed while
//!   zoomed lays the rest out as the same close with no zoom, and the
//!   press after a trip to a new tabpage lays out as the same trip with no
//!   zoom;
//! - with the agent panel windowed too, both surfaces closed while zoomed
//!   and one of them opened again, or the tree closed and the agent opened
//!   where it stood, leaves the layout the same toggles leave with no zoom;
//! - the command line keeps its height, the tree keeps its share, and nvim
//!   and view agree on whether a zoom stands, after every action.
//!
//! Every check reads the whole layout ([`read`]): `&cmdheight`, then each
//! tiled window's id, columns and rows in window number order, the tree
//! marked `T` and a quickfix list `Q`, floats left out, then the window
//! nvim keeps the zoom around (`z=`) and the window of the zoom view holds
//! (`v=`), 0 for none.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt;
use std::sync::OnceLock;
use std::time::Duration;

use view_core::hash::{fnv1a_extend, FNV_OFFSET};
use view_core::msg::Msg;
use view_core::native::geometry::{Anchor, NativeSurface, SurfaceLayout, SurfacePlacement};
use view_oracle::{EngineSession, UI_EXT_OPTIONS_MULTIGRID};

const COLS: u16 = 160;
const ROWS: u16 = 30;
const SHARE: u16 = 30;
const QUIESCE_SILENCE: Duration = Duration::from_millis(200);
const QUIESCE_DEADLINE: Duration = Duration::from_secs(10);

/// Set where a later step of the same CI job runs this binary on its own,
/// with more test threads than the host has cores: each cell spends most
/// of its time waiting for nvim to fall silent, so the one thread per core
/// a whole-workspace run gives it leaves the cores idle. The cells stand
/// down here unless [`REQUIRE`] is set.
const OWN_STEP: &str = "VIEW_ZOOM_TEST_OWN_STEP";

/// Set by the step that runs this binary on its own, so its cells run
/// whatever [`OWN_STEP`] says.
const REQUIRE: &str = "VIEW_ZOOM_TEST_REQUIRE";

const LAYOUT: &str = "luaeval(\"(function() \
    local o = { vim.o.cmdheight } \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
      if vim.api.nvim_win_get_config(w).relative == '' then \
        local ft = vim.bo[vim.api.nvim_win_get_buf(w)].filetype \
        local t = ft == 'view-tree' and 'T' or (ft == 'qf' and 'Q' or '') \
        o[#o + 1] = w .. ':' .. t .. vim.api.nvim_win_get_width(w) .. 'x' \
          .. vim.api.nvim_win_get_height(w) \
      end \
    end \
    local z = vim.t.view_zoom \
    o[#o + 1] = type(z) == 'table' and z.win or 0 \
    return table.concat(o, ' ') \
  end)()\")";

/// The number of the first window after the cursor's that is neither the
/// tree nor a float.
const OTHER: &str = "luaeval(\"(function() \
    local cur = vim.fn.winnr() \
    for n = 1, vim.fn.winnr('$') do \
      local w = vim.fn.win_getid(n) \
      if n ~= cur and vim.api.nvim_win_get_config(w).relative == '' \
        and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' then \
        return n \
      end \
    end \
    return cur \
  end)()\")";

/// The `VimResized` handler LazyVim ships, which evens out the windows of
/// every tabpage on a terminal resize.
const EQUALIZER: &str = ":lua vim.api.nvim_create_autocmd('VimResized', { callback = \
    function() local t = vim.fn.tabpagenr() vim.cmd('tabdo wincmd =') \
    vim.cmd('tabnext ' .. t) end })<CR>";

/// A `WinClosed` handler that evens out the windows before nvim hands the
/// closed window's cells on, so the close and the evening reach view in
/// one layout report.
const CLOSE_EQUALIZER: &str = ":lua vim.api.nvim_create_autocmd('WinClosed', { callback = \
    function() vim.cmd('wincmd =') end })<CR>";

/// [`EQUALIZER`]'s `wincmd =`, run from a callback the handler schedules,
/// which runs after view's own check of the resize.
const SCHEDULED_EQUALIZER: &str = ":lua vim.api.nvim_create_autocmd('VimResized', { callback = \
    function() vim.schedule(function() vim.cmd('wincmd =') end) end })<CR>";

/// [`EQUALIZER`]'s `wincmd =`, run from a timer the handler starts, late
/// enough on a loaded host to follow view's own spread of the resize. It
/// counts the timers still to fire in `g:view_timers`, which [`settle`]
/// waits on.
const TIMED_EQUALIZER: &str = ":lua vim.api.nvim_create_autocmd('VimResized', { callback = \
    function() vim.g.view_timers = (vim.g.view_timers or 0) + 1 \
    vim.defer_fn(function() vim.cmd('wincmd =') \
    vim.g.view_timers = vim.g.view_timers - 1 end, 300) end })<CR>";

/// A `VimResized` handler that sets every window holding `winfixwidth`,
/// the tree aside, to 30 columns, the width the layouts build such a
/// window at, less one for each 8 columns the terminal has lost since the
/// handler was made: the width [`held_width`] gives.
const HELD_SIZER: &str = ":lua _G.vstart = vim.o.columns \
    vim.api.nvim_create_autocmd('VimResized', { callback = function() \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if vim.wo[w].winfixwidth and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' \
    then vim.api.nvim_win_set_width(w, 30 - math.floor((vstart - vim.o.columns) / 8)) end \
    end end })<CR>";

/// A `VimResized` handler that sets the first window beside the tree that
/// holds no width to 40 columns, which nvim makes room for by moving the
/// windows beside it, one holding its width among them.
const FREE_SIZER: &str = ":lua vim.api.nvim_create_autocmd('VimResized', { callback = function() \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if not vim.wo[w].winfixwidth and vim.api.nvim_win_get_config(w).relative == '' \
    and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' \
    then vim.api.nvim_win_set_width(w, 40) return end \
    end end })<CR>";

/// [`HELD_SIZER`] spelled as an Ex command, which calls no API function.
const HELD_SIZER_EX: &str = ":lua _G.vstart = vim.o.columns \
    vim.api.nvim_create_autocmd('VimResized', { callback = function() \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if vim.wo[w].winfixwidth and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' \
    then vim.fn.win_execute(w, 'vertical resize ' .. (30 - math.floor((vstart - vim.o.columns) / 8))) end \
    end end })<CR>";

/// [`FREE_SIZER`] spelled as an Ex command, which calls no API function.
const FREE_SIZER_EX: &str =
    ":lua vim.api.nvim_create_autocmd('VimResized', { callback = function() \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if not vim.wo[w].winfixwidth and vim.api.nvim_win_get_config(w).relative == '' \
    and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' \
    then vim.fn.win_execute(w, 'vertical resize 40') return end \
    end end })<CR>";

/// [`FREE_SIZER`] spelled as an Ex command through `vim.cmd`, naming the
/// window by its number.
const FREE_SIZER_CMD: &str =
    ":lua vim.api.nvim_create_autocmd('VimResized', { callback = function() \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if not vim.wo[w].winfixwidth and vim.api.nvim_win_get_config(w).relative == '' \
    and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' \
    then vim.cmd('vertical ' .. vim.fn.win_id2win(w) .. 'resize 40') return end \
    end end })<CR>";

/// [`FREE_SIZER`] written in Vimscript, through its own `win_execute()`.
const FREE_SIZER_VIM: &str = ":autocmd VimResized * for w in range(1, winnr('$')) \
    | if !getwinvar(w, '&winfixwidth') && win_gettype(w) == '' \
    && getbufvar(winbufnr(w), '&filetype') != 'view-tree' \
    | call win_execute(win_getid(w), 'vertical resize 40') | break | endif | endfor<CR>";

/// [`FREE_SIZER`] through the API, with every window holding its width set
/// to [`held_width`] by Vimscript's own `win_execute()`, run through
/// `vim.cmd`.
const FREE_SIZER_MIXED: &str = ":lua _G.vstart = vim.o.columns \
    vim.api.nvim_create_autocmd('VimResized', { callback = function() \
    local a, held = nil, {} for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if vim.api.nvim_win_get_config(w).relative == '' \
    and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' then \
    if vim.wo[w].winfixwidth then held[#held + 1] = w elseif not a then a = w end end end \
    if a then vim.api.nvim_win_set_width(a, 40) end \
    for _, f in ipairs(held) do vim.cmd('call win_execute(' .. f .. ', \"vertical resize ' \
    .. (30 - math.floor((vstart - vim.o.columns) / 8)) .. '\")') end \
    end })<CR>";

/// Counts the runs of a config's own `VimResized` and `WinResized`
/// handlers, made after every other.
const HANDLER_COUNTER: &str = ":lua _G.vcount = { 0, 0 } \
    vim.api.nvim_create_autocmd('VimResized', { callback = function() \
    vcount[1] = vcount[1] + 1 end }) \
    vim.api.nvim_create_autocmd('WinResized', { callback = function() \
    vcount[2] = vcount[2] + 1 end })<CR>";

/// The runs [`HANDLER_COUNTER`] counted, `VimResized` then `WinResized`.
const HANDLER_COUNTS: &str = "luaeval(\"vcount[1] .. ' ' .. vcount[2]\")";

/// The action that counts a config's handlers through a shrink and a resize
/// back.
const COUNTED: &str = "unzoomed round trip, the config's handlers counted";

/// The width [`HELD_SIZER`] sets a window holding its width to once the
/// terminal stands `columns` wide.
const fn held_width(columns: u16) -> u16 {
    30 - COLS.saturating_sub(columns) / 8
}

/// The windows holding `winfixwidth`, the tree aside.
const HELD_IDS: &str = "luaeval(\"(function() local o = {} \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
      if vim.wo[w].winfixwidth \
        and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' then \
        o[#o + 1] = w \
      end \
    end \
    return table.concat(o, ' ') \
  end)()\")";

/// Waits for the session to fall silent with no [`TIMED_EQUALIZER`] timer
/// left to fire: on a loaded host a timer can fire after the silence a
/// quiesce waits for.
fn settle(engine: &mut EngineSession, step: &str) {
    let deadline = std::time::Instant::now() + view_test_support::host_deadline(QUIESCE_DEADLINE);
    loop {
        assert!(
            engine.quiesce(QUIESCE_SILENCE, QUIESCE_DEADLINE).unwrap(),
            "{step}: the session never settled"
        );
        let pending = engine.eval_str("get(g:, 'view_timers', 0)").unwrap();
        if pending == "0" {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{step}: the config's timer never fired"
        );
    }
}

fn keys(engine: &mut EngineSession, notation: &str) {
    engine.arm_and_input(notation).unwrap();
    settle(engine, notation);
}

fn invoke(engine: &mut EngineSession, feature: &str, verb: &str) {
    engine
        .feed(Msg::FeatureInvoke {
            generation: None,
            feature: feature.to_string(),
            verb: verb.to_string(),
        })
        .unwrap();
    settle(engine, verb);
}

fn press(engine: &mut EngineSession) {
    invoke(engine, "window", "zoom");
}

/// The terminal resized to 130x26 when `grow` is false, 200x34 when true.
fn resize(engine: &mut EngineSession, grow: bool) {
    let (width, height) = if grow { (200, 34) } else { (130, 26) };
    resize_to(engine, width, height);
}

/// The terminal resized to `width` columns and `height` rows.
fn resize_to(engine: &mut EngineSession, width: u16, height: u16) {
    engine.feed(Msg::Resized { width, height }).unwrap();
    settle(engine, "terminal resize");
}

/// One tiled window: its id, `T` for the tree, `Q` for a quickfix list or
/// a space, its columns and its rows.
#[derive(Clone, PartialEq)]
struct Window {
    id: u64,
    kind: char,
    width: u16,
    height: u16,
}

/// The whole layout of the current tabpage, as [`read`] takes it.
#[derive(Clone, PartialEq)]
struct Layout {
    cmdheight: u16,
    windows: Vec<Window>,
    zoom: u64,
    record: u64,
}

impl Layout {
    fn tree(&self) -> &Window {
        self.windows
            .iter()
            .find(|window| window.kind == 'T')
            .unwrap_or_else(|| panic!("no tree in {self}"))
    }

    fn ids(&self) -> Vec<u64> {
        self.windows.iter().map(|window| window.id).collect()
    }
}

impl fmt::Display for Layout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ch={}", self.cmdheight)?;
        for window in &self.windows {
            let kind = if window.kind == ' ' {
                String::new()
            } else {
                window.kind.to_string()
            };
            write!(f, " {}:{kind}{}x{}", window.id, window.width, window.height)?;
        }
        write!(f, " z={} v={}", self.zoom, self.record)
    }
}

/// The whole layout nvim shows on the current tabpage, and the window of
/// the zoom view holds there.
fn read(engine: &mut EngineSession) -> Layout {
    let line = engine.eval_str(LAYOUT).unwrap();
    let mut fields: Vec<&str> = line.split(' ').collect();
    let zoom = fields.pop().unwrap().parse().unwrap();
    let cmdheight = fields.remove(0).parse().unwrap();
    let windows = fields
        .into_iter()
        .map(|field| {
            let (id, size) = field.split_once(':').unwrap();
            let kind = size.chars().next().filter(|c| c.is_alphabetic());
            let size = size.trim_start_matches(['T', 'Q']);
            let (width, height) = size.split_once('x').unwrap();
            Window {
                id: id.parse().unwrap(),
                kind: kind.unwrap_or(' '),
                width: width.parse().unwrap(),
                height: height.parse().unwrap(),
            }
        })
        .collect::<Vec<_>>();
    let ids: Vec<u64> = windows.iter().map(|window| window.id).collect();
    let record = engine
        .model()
        .surfaces
        .zoomed_windows()
        .into_iter()
        .find(|win| ids.contains(win))
        .unwrap_or(0);
    Layout {
        cmdheight,
        windows,
        zoom,
        record,
    }
}

/// One configuration every layout runs under: keys typed before the tree
/// opens, where the tree is anchored, `[ui] fit_active`, and whether view
/// takes the tabline.
struct Setup {
    id: &'static str,
    name: &'static str,
    prefix: &'static str,
    anchor: Anchor,
    fit_active: bool,
    tabline: bool,
    /// The config sizes the windows holding their width on a terminal
    /// resize ([`HELD_SIZER`]). It runs only the width round trips, on the
    /// layouts with such a window.
    sizes_held: bool,
    /// The config sizes a window holding no width on a terminal resize
    /// ([`FREE_SIZER`]). It runs only the width round trips, on the layouts
    /// with a window holding its width.
    sizes_free: bool,
    /// The config evens the windows out when one closes
    /// ([`CLOSE_EQUALIZER`]). It runs only the tree's closes.
    evens_closes: bool,
    /// View's agent panel is windowed on that side at that share. Open, it
    /// runs only the surface toggles of [`AGENT_CYCLES`]; closed, only
    /// [`AGENT_REPLACES`] and the tree's close.
    agent: Option<(Anchor, u16)>,
    /// The agent panel opens beside the tree before every cell.
    agent_open: bool,
    /// The config evens the windows out on a terminal resize.
    equalizes: bool,
    /// The tree is resized by hand to this many columns before the zoom. It
    /// runs only [`BY_HAND`] on [`BY_HAND_SHAPES`].
    tree_by_hand: Option<u16>,
}

/// `vnth(k)` gives the number of the `k`th window that is neither the tree
/// nor a float, `vtree()` the tree's, so a step names a window the same
/// way whichever side the tree stands on.
const HELPERS: &str = ":lua _G.vnth = function(k) local n = 0 \
    for i = 1, vim.fn.winnr('$') do local w = vim.fn.win_getid(i) \
    if vim.api.nvim_win_get_config(w).relative == '' \
    and vim.bo[vim.api.nvim_win_get_buf(w)].filetype ~= 'view-tree' then \
    n = n + 1 if n == k then return i end end end return vim.fn.winnr() end \
    _G.vtree = function() for i = 1, vim.fn.winnr('$') do \
    if vim.bo[vim.fn.winbufnr(i)].filetype == 'view-tree' then return i end end \
    return 1 end<CR>";

const TREE_GO: &str = ":exe v:lua.vtree() .. 'wincmd w'<CR>";

/// nvim's `<C-w>=` with the tree holding its width, run from the tree's
/// window without entering it, so no `'winwidth'` widens it first.
const EVEN_HOLDING_TREE: &str = ":let g:vww = &winwidth | let g:vwh = &winheight \
    | set winwidth=1 | let &winheight = &winminheight \
    | call win_execute(win_getid(v:lua.vtree()), 'setlocal winfixwidth | wincmd =')<CR>";

/// The `'winwidth'` and `'winheight'` [`EVEN_HOLDING_TREE`] lowers, lowered
/// alone.
const EVEN_LOWERED: &str = ":let g:vww = &winwidth | let g:vwh = &winheight \
    | set winwidth=1 | let &winheight = &winminheight<CR>";

/// Every window but the tree giving up `winfixwidth`.
const FREE_ALL_BUT_TREE: &str = ":lua local tree = vim.fn.win_getid(vtree()) \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if w ~= tree then vim.wo[w].winfixwidth = false end end<CR>";

/// Notes the columns of every window but the tree holding its width,
/// which nvim's own resize leaves them at.
const NOTE_HELD: &str = ":lua _G.vheld = {} local tree = vim.fn.win_getid(vtree()) \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if w ~= tree and vim.wo[w].winfixwidth then \
    vheld[w] = vim.api.nvim_win_get_width(w) end end<CR>";

/// Notes the rows of every window but the tree holding its height, which
/// nvim's own resize leaves them at.
const NOTE_HELD_ROWS: &str = ":lua _G.vheldh = {} local tree = vim.fn.win_getid(vtree()) \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    if w ~= tree and vim.wo[w].winfixheight then \
    vheldh[w] = vim.api.nvim_win_get_height(w) end end<CR>";

/// nvim's `<C-w>=` on the rows from the cursor's window with every window
/// holding its height back at the rows [`NOTE_HELD_ROWS`] noted and the
/// tree held at `share` rows, all set together twice over as
/// `winrestcmd()` sets them.
fn even_rows_holding_share(share: u16) -> String {
    format!(
        ":lua local tree = vim.fn.win_getid(vtree()) \
         vim.wo[tree].winfixheight = true for _ = 1, 2 do \
         for w, n in pairs(vheldh) do vim.api.nvim_win_set_height(w, n) end \
         vim.api.nvim_win_set_height(tree, {share}) end<CR>:vertical wincmd =<CR>"
    )
}

/// nvim's `<C-w>=` from the cursor's window with every window holding its
/// width back at the columns [`NOTE_HELD`] noted and the tree held at
/// `share` columns, all set together twice over as `winrestcmd()` sets
/// them, under a `'winheight'` of 1, which moves no column and leaves a
/// layout under `'winheight'` 999 one that settles.
fn even_holding_share(share: u16) -> String {
    format!(
        ":set winheight=1 | lua local tree = vim.fn.win_getid(vtree()) \
         vim.wo[tree].winfixwidth = true for _ = 1, 2 do \
         for w, n in pairs(vheld) do vim.api.nvim_win_set_width(w, n) end \
         vim.api.nvim_win_set_width(tree, {share}) end<CR>:wincmd =<CR>"
    )
}

/// [`even_holding_share`] on the columns alone, as `:horizontal wincmd =`
/// evens them, the rows left as nvim's own resize leaves them, as view's
/// spread of a terminal resize leaves them.
fn even_columns_holding_share(share: u16) -> String {
    even_holding_share(share).replace(":wincmd =<CR>", ":horizontal wincmd =<CR>")
}

/// nvim's `<C-w>=` with the tree holding its width, run from the cursor's
/// window as the person's own `<C-w>=` runs there.
const EVEN_FROM_CURSOR: &str =
    ":call win_execute(win_getid(v:lua.vtree()), 'setlocal winfixwidth') | wincmd =<CR>";

/// Puts back the `'winwidth'` and `'winheight'` [`EVEN_HOLDING_TREE`] lowered,
/// which widens the window the cursor stands in at once.
const EVEN_RESTORE: &str = ":let &winwidth = g:vww | let &winheight = g:vwh<CR>";

/// The layout nvim's `<C-w>=` gives with the tree holding its width, run
/// from the cursor's window as the person's own `<C-w>=` runs, since the
/// window nvim evens from takes the cell an even split leaves over. From
/// the tree's own window it runs with `'winwidth'` lowered, which would
/// widen the tree first.
fn evened_as_the_person(engine: &mut EngineSession) -> Layout {
    if engine.eval_str("v:lua.vtree() == winnr()").unwrap() == "1" {
        keys(engine, EVEN_HOLDING_TREE);
        let even = read(engine);
        keys(engine, EVEN_RESTORE);
        even
    } else {
        keys(engine, EVEN_FROM_CURSOR);
        read(engine)
    }
}

fn nth(k: usize) -> String {
    format!(":exe v:lua.vnth({k}) .. 'wincmd w'<CR>")
}

/// The keys that put the cursor in the window an action names after
/// ` from `, where it names one. `vnth` counts the windows in the order the
/// shape's name writes their letters.
fn from_window(shape: &Shape, action: &str) -> Option<String> {
    let (_, letter) = action.split_once(" from ")?;
    let k = shape
        .name
        .chars()
        .filter(char::is_ascii_uppercase)
        .position(|c| letter.starts_with(c))
        .expect("the shape names the window");
    Some(nth(k + 1))
}

const FLOAT_OPEN: &str = ":lua vim.api.nvim_open_win(vim.api.nvim_create_buf(false, true), \
    false, {relative = 'editor', row = 2, col = 60, width = 30, height = 5})<CR>";
const FLOAT_CLOSE: &str = ":lua for _, w in ipairs(vim.api.nvim_list_wins()) do \
    if vim.api.nvim_win_get_config(w).relative ~= '' then vim.api.nvim_win_close(w, true) end \
    end<CR>";

/// View's own tree windowed at its share on the setup's side, beside the
/// windows `build` types from the first window that is not the tree, the
/// cursor where `build` leaves it.
fn session_in(setup: &Setup, build: &str) -> EngineSession {
    let ext: Vec<&str> = UI_EXT_OPTIONS_MULTIGRID
        .iter()
        .copied()
        .filter(|ext| setup.tabline || *ext != "ext_tabline")
        .collect();
    let mut engine =
        EngineSession::spawn_with_ext(COLS, ROWS, &ext).expect("EngineSession against real nvim");
    settle(&mut engine, "attach");
    engine.set_panes("tiles").unwrap();
    settle(&mut engine, "tiles");
    if setup.fit_active {
        engine.set_fit_active(true).unwrap();
        settle(&mut engine, "fit_active");
    }
    keys(&mut engine, HELPERS);
    if !setup.prefix.is_empty() {
        keys(&mut engine, setup.prefix);
    }
    engine.set_surface(
        NativeSurface::Tree,
        SurfaceLayout::new(SurfacePlacement::Windowed, setup.anchor, SHARE),
    );
    invoke(&mut engine, "tree", "toggle");
    if let Some((anchor, size)) = setup.agent {
        engine.trust_ai();
        engine.set_surface(
            NativeSurface::Agent,
            SurfaceLayout::new(SurfacePlacement::Windowed, anchor, size),
        );
        if setup.agent_open {
            let windows = read(&mut engine).windows.len();
            invoke(&mut engine, "ai", "open");
            assert_eq!(
                read(&mut engine).windows.len(),
                windows + 1,
                "{}: the agent panel opened in a window of its own",
                setup.name
            );
        }
    }
    keys(&mut engine, &nth(1));
    if !build.is_empty() {
        keys(&mut engine, build);
    }
    if let Some(cols) = setup.tree_by_hand {
        keys(
            &mut engine,
            &format!(":call win_execute(win_getid(v:lua.vtree()), 'vertical resize {cols}')<CR>"),
        );
    }
    engine
}

/// Whether each window of `after` stands within two cells of its size in
/// `before`, the tree's columns aside, scaled on each axis from the terminal
/// [`session_in`] opens at to `columns` by `rows`. nvim settles the rounding
/// of the scaled sizes against one another.
fn scaled_to(before: &Layout, after: &Layout, columns: f64, rows: f64) -> bool {
    before.windows.iter().zip(&after.windows).all(|(was, now)| {
        let near =
            |old: u16, new: u16, ratio: f64| (f64::from(old) * ratio - f64::from(new)).abs() <= 2.0;
        (was.kind == 'T' || near(was.width, now.width, columns / f64::from(COLS)))
            && near(was.height, now.height, rows / f64::from(ROWS))
    })
}

/// [`scaled_to`] the terminal [`resize`] leaves (`grow`).
fn scaled(before: &Layout, after: &Layout, grow: bool) -> bool {
    let (columns, rows) = if grow { (200.0, 34.0) } else { (130.0, 26.0) };
    scaled_to(before, after, columns, rows)
}

/// Whether `after` holds the windows of `expected` at the same sizes under
/// the same command line, whatever zoom either records.
fn same_windows(after: &Layout, expected: &Layout) -> bool {
    after.cmdheight == expected.cmdheight && after.windows == expected.windows
}

/// The windows of `layout` that are not the tree.
fn beside(layout: &Layout) -> Vec<Window> {
    layout
        .windows
        .iter()
        .filter(|window| window.kind != 'T')
        .cloned()
        .collect()
}

/// Each window beside the tree in `before` and the columns it takes when
/// they share the columns the resize to `after` added or took, less the
/// ones the tree moved by, in proportion to their columns. Read on a
/// layout of one row.
fn proportional(before: &Layout, after: &Layout) -> Vec<(u64, f64)> {
    let rest = beside(before);
    let total: f64 = rest.iter().map(|w| f64::from(w.width)).sum();
    let moved = f64::from(after.tree().width) - f64::from(before.tree().width);
    let room = f64::from(after.windows.iter().map(|w| w.width + 1).sum::<u16>())
        - f64::from(before.windows.iter().map(|w| w.width + 1).sum::<u16>());
    rest.iter()
        .map(|was| {
            let width = f64::from(was.width);
            (was.id, width + (room - moved) * width / total)
        })
        .collect()
}

/// Whether the windows beside the tree in `after` stand at their
/// [`proportional`] share of the resize from `before`, give or take one
/// column each.
fn spread(before: &Layout, after: &Layout) -> bool {
    let (want, now) = (proportional(before, after), beside(after));
    now.len() == want.len()
        && now
            .iter()
            .zip(&want)
            .all(|(now, (_, want))| (f64::from(now.width) - want).abs() <= 1.0)
}

/// Whether the [`proportional`] share of the resize from `before` to
/// `after` leaves the cursor's window under its 'winwidth', a share nvim's
/// <C-w>= from that window never gives.
fn cramped(engine: &mut EngineSession, before: &Layout, after: &Layout) -> bool {
    let cursor: u64 = engine.eval_str("win_getid()").unwrap().parse().unwrap();
    let wanted: f64 = engine.eval_str("&winwidth").unwrap().parse().unwrap();
    proportional(before, after)
        .iter()
        .any(|(id, width)| *id == cursor && *width < wanted)
}

/// One cell's outcome: what went wrong in it, if anything.
struct Cell {
    name: String,
    trace: String,
    wrong: Vec<String>,
}

impl Cell {
    fn check(&mut self, ok: bool, what: &str) {
        if !ok {
            self.wrong.push(what.to_string());
        }
    }

    /// Notes `layout` at `step`, and checks what holds after every step:
    /// the command line kept the height it had before the zoom, and nvim
    /// and view agree on the zoom.
    fn note(&mut self, step: &str, layout: &Layout, before: &Layout) {
        self.trace += &format!("\n    {step:<8} {layout}");
        self.check(
            layout.cmdheight == before.cmdheight,
            &format!("{step}: the command line changed height"),
        );
        self.check(
            layout.zoom == layout.record,
            &format!("{step}: nvim and view disagree on the zoom"),
        );
    }

    /// Checks `layout` is `expected`, the layout nvim's own action gives.
    fn same(&mut self, layout: &Layout, expected: &Layout, what: &str) {
        self.check(layout == expected, &format!("{what}: {expected}"));
    }
}

/// The keys of a hand zoom of another window.
fn hand_keys(action: &str) -> Option<&'static str> {
    match action {
        "hand|" => Some(":{other}wincmd w<CR><C-w>|"),
        "hand_" => Some(":{other}wincmd w<CR><C-w>_"),
        "hand|_" => Some(":{other}wincmd w<CR><C-w>|<C-w>_"),
        _ => None,
    }
}

/// The keys of an action whose outcome while zoomed is the outcome of the
/// same keys on the layout before the zoom.
fn as_unzoomed(action: &str) -> Option<&'static str> {
    match action {
        "hand=" => Some("<C-w>="),
        "2<C-w>=" => Some("2<C-w>="),
        "vsplit" => Some(":vsplit<CR>"),
        "split" => Some(":split<CR>"),
        "only" => Some(":only<CR>"),
        "close" => Some(":close<CR>"),
        "enter, then =" => Some(":{other}wincmd w<CR><C-w>="),
        "enter, then vsplit" => Some(":{other}wincmd w<CR>:vsplit<CR>"),
        "enter, then split" => Some(":{other}wincmd w<CR>:split<CR>"),
        "float, then vsplit" => Some(
            ":lua vim.api.nvim_open_win(vim.api.nvim_create_buf(false, true), false, \
             { relative = 'editor', row = 1, col = 1, width = 5, height = 2 })<CR>:vsplit<CR>",
        ),
        _ => None,
    }
}

/// The keys of a change to the rows the windows share, which the zoom
/// stands through, the press after it laying out as the same change on
/// the layout before the zoom.
fn row_keys(action: &str, cmdheight: u16) -> Option<String> {
    let keys = match action {
        "command line row" => format!(
            ":set cmdheight={}<CR>:set cmdheight={cmdheight}<CR>",
            cmdheight + 1
        ),
        "command line rows" => format!(
            ":set cmdheight={}<CR>:set cmdheight={cmdheight}<CR>",
            cmdheight + 2
        ),
        "laststatus=3" => ":set laststatus=3<CR>".into(),
        "laststatus=2" => ":set laststatus=2<CR>".into(),
        "laststatus=0" => ":set laststatus=0<CR>".into(),
        "global winbar" => ":setglobal winbar=%f<CR>".into(),
        "local winbar" => ":setlocal winbar=%f<CR>".into(),
        "no winbar" => ":set winbar=<CR>".into(),
        "showtabline=0" => ":set showtabline=0<CR>".into(),
        "showtabline=2" => ":set showtabline=2<CR>".into(),
        _ => return None,
    };
    Some(keys)
}

/// The keys of a move by hand while zoomed that is not a zoom of its own.
fn move_keys(action: &str) -> Option<String> {
    let keys = match action {
        "A to 60" => ":vertical resize 60<CR>".into(),
        ":resize 3" => ":resize 3<CR>".into(),
        "5<C-w>>" => "5<C-w>>".into(),
        "other to 1" => ":{other}wincmd w<CR>:vertical resize 1<CR>".into(),
        "<C-w>x" => "<C-w>x".into(),
        "<C-w>K" => "<C-w>K".into(),
        "<C-w>H" => "<C-w>H".into(),
        "tree|" => format!("{TREE_GO}<C-w>|"),
        _ => return None,
    };
    Some(keys)
}

/// The keys of a move by hand with no zoom standing, which leaves the
/// cursor in the first window beside the tree.
fn unzoomed_move_keys(action: &str) -> Option<String> {
    let keys = match action {
        "unzoomed tree to 1" => format!("{TREE_GO}:vertical resize 1<CR>{}", nth(1)),
        "unzoomed A to 1" => ":vertical resize 1<CR>".into(),
        "unzoomed A to 60" => ":vertical resize 60<CR>".into(),
        "unzoomed A to 150" => ":vertical resize 150<CR>".into(),
        "unzoomed 5<C-w>>" => "5<C-w>>".into(),
        _ => return None,
    };
    Some(keys)
}

/// The keys of an action the zoom stands through, the press after it
/// putting the layout back exactly.
fn standing_keys(action: &str) -> Option<String> {
    let keys = match action {
        "enter" => ":{other}wincmd w<CR>".into(),
        "tabclose" => ":tabnew<CR>:tabclose<CR>".into(),
        "f<C-w>==" => "f<C-w>==".into(),
        "g'<C-w>==" => "g'<C-w>==".into(),
        "g`<C-w>==" => "g`<C-w>==".into(),
        "float opened" => FLOAT_OPEN.into(),
        "float closed" => FLOAT_CLOSE.into(),
        "enter B" => nth(2),
        "enter D" => nth(3),
        "enter C" => nth(4),
        _ => return None,
    };
    Some(keys)
}

/// The keys of an `=` nvim runs where view sees no key, which either
/// leaves the zoom standing or lays out as nvim's `<C-w>=`.
fn residual_keys(action: &str) -> Option<&'static str> {
    match action {
        ":wincmd =" => Some(":wincmd =<CR>"),
        "<Cmd>wincmd =" => Some("<Cmd>wincmd =<CR>"),
        "<C-o><C-w>=" => Some("i<C-o><C-w>=<Esc>"),
        _ => None,
    }
}

/// The terminal sizes a resize action passes through, ending where it
/// started, while zoomed.
fn trip(action: &str) -> Option<&'static [(u16, u16)]> {
    match action {
        "round trip" => Some(&[(98, 26), (COLS, ROWS)]),
        "round trip at 79" => Some(&[(79, 24), (COLS, ROWS)]),
        "stepped" => Some(&[(150, 30), (140, 30), (130, 28), (120, 26), (COLS, ROWS)]),
        _ => None,
    }
}

/// The keys of a move made after a resize and back on another tabpage.
fn after_tab_trip(action: &str) -> Option<String> {
    let keys = match action {
        "unzoomed tab trip, then hand|" => ":{other}wincmd w<CR><C-w>|".into(),
        "unzoomed tab trip, then tree to 1" => format!("{TREE_GO}:vertical resize 1<CR>"),
        "unzoomed tab trip, then A to 150" => ":vertical resize 150<CR>".into(),
        _ => return None,
    };
    Some(keys)
}

/// Runs every action against `shape` under `setup`, each from a fresh
/// session, and fails naming each cell whose outcome is wrong and is not
/// [`KNOWN`], and each known cell that passes. An action named
/// `unzoomed ...` runs without the press ahead of it.
#[allow(clippy::too_many_lines)]
fn matrix_in(setup: &Setup, shape: &Shape, actions: &[&str]) {
    let name = format!("{} / {}", setup.name, shape.name);
    let build = &(shape.build)();
    let row = shape.row;
    let fresh = |more: &str| {
        let mut engine = session_in(setup, build);
        let other = engine.eval_str(OTHER).unwrap();
        let more = more.replace("{other}", &other);
        if !more.is_empty() {
            keys(&mut engine, &more);
        }
        engine
    };
    let reference = |more: &str| read(&mut fresh(more));
    // a reference that never settles is reported by every cell it grades
    let evened_once = std::cell::OnceCell::new();
    let evened = || {
        evened_once
            .get_or_init(|| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reference("<C-w>=")))
                    .unwrap_or_else(|_| Layout {
                        cmdheight: u16::MAX,
                        windows: Vec::new(),
                        zoom: 0,
                        record: 0,
                    })
            })
            .clone()
    };
    let resized = |grow: bool| {
        let mut engine = session_in(setup, build);
        resize(&mut engine, grow);
        read(&mut engine)
    };
    let wants = |word: &str| actions.iter().any(|action| action.contains(word));
    let (shrunk, grown) = if wants("shrink") || wants("grow") {
        (Some(resized(false)), Some(resized(true)))
    } else {
        (None, None)
    };
    // the press puts every window back scaled, so no window holding its
    // width stands ahead of the tree at its width from before the zoom
    let resized_free = |grow: bool| {
        let mut engine = session_in(setup, build);
        keys(&mut engine, FREE_ALL_BUT_TREE);
        resize(&mut engine, grow);
        read(&mut engine)
    };
    let (shrunk_free, grown_free) = if wants("shrink") || wants("grow") {
        (Some(resized_free(false)), Some(resized_free(true)))
    } else {
        (None, None)
    };
    let equalizes = setup.equalizes;
    let evened_resized = |grow: bool| {
        let mut engine = session_in(setup, build);
        resize(&mut engine, grow);
        keys(&mut engine, "<C-w>=");
        read(&mut engine)
    };
    let (shrunk_evened, grown_evened) = if equalizes && (wants("shrink") || wants("grow")) {
        (Some(evened_resized(false)), Some(evened_resized(true)))
    } else {
        (None, None)
    };
    let tabs = build.contains(":tabnew");
    let tab_closed = tabs.then(|| reference(":tabclose<CR>"));
    let closed_there = wants("close other").then(|| reference(":{other}close<CR><C-w>="));
    let entered_closed =
        wants("enter, then close").then(|| reference(":{other}wincmd w<CR>:close<CR><C-w>="));
    let entered_closed_fitted = (wants("enter, then close") && setup.fit_active)
        .then(|| reference(":{other}wincmd w<CR>:close<CR><C-w>=:doautocmd WinEnter<CR>"));
    // one window beside the tree, under a 'winwidth' of 1, shows the share
    // the terminal gives it, and nvim's <C-w>= from the cursor's window with
    // the tree held at that share gives what the row has room for
    let narrowed_to = |width: u16, height: u16| {
        let mut engine = session_in(setup, "");
        keys(&mut engine, ":set winwidth=1<CR>");
        resize_to(&mut engine, width, height);
        let share = read(&mut engine).tree().width;
        let mut engine = session_in(setup, build);
        keys(&mut engine, NOTE_HELD);
        resize_to(&mut engine, width, height);
        keys(&mut engine, &even_holding_share(share));
        read(&mut engine)
    };
    let narrow_tree =
        wants("narrow").then(|| [("98", narrowed_to(98, 26)), ("80", narrowed_to(80, 24))]);
    let shrunk_here = (wants("other tab") || wants("tab shrink")).then(|| {
        let mut engine = session_in(setup, build);
        resize_to(&mut engine, 98, 26);
        read(&mut engine)
    });
    let mut cells = Vec::new();
    for action in actions {
        let run = std::panic::AssertUnwindSafe(|| {
            let from = from_window(shape, action);
            let build = &format!("{build}{}", from.as_deref().unwrap_or_default());
            let mut engine = session_in(setup, build);
            let before = read(&mut engine);
            let held: Vec<u64> = engine
                .eval_str(HELD_IDS)
                .unwrap()
                .split_whitespace()
                .map(|id| id.parse().unwrap())
                .collect();
            let mut share = engine.surface_layout(NativeSurface::Tree).size;
            // the columns nvim's own <C-w>| leaves the windows beside the zoom
            let narrowest: u16 = engine.eval_str("&winminwidth").unwrap().parse().unwrap();
            let mut cell = Cell {
                name: format!("{name} / {action}"),
                trace: String::new(),
                wrong: Vec::new(),
            };
            cell.note("before", &before, &before);
            let zooms = !action.starts_with("unzoomed") && *action != "race";
            let mut shown = before.clone();
            if zooms {
                press(&mut engine);
                shown = read(&mut engine);
                cell.note("zoomed", &shown, &before);
                cell.check(
                    shown.zoom != 0
                        && shown.ids() == before.ids()
                        && shown.tree().width == narrowest,
                    "the press zoomed nothing",
                );
            }
            let other = engine.eval_str(OTHER).unwrap();
            let typed = |keys: &str| keys.replace("{other}", &other);
            let mut moved = None;
            let mut counted = None;
            let mut current = 0;
            let mut steps: Vec<(String, Layout)> = Vec::new();
            let mut step = |engine: &mut EngineSession, cell: &mut Cell, name: &str| {
                let layout = read(engine);
                cell.note(name, &layout, &before);
                steps.push((name.to_string(), layout));
            };
            let row_change = row_keys(action, before.cmdheight);
            let width_trip = action
                .strip_prefix("unzoomed round trip at ")
                .map(|rest| rest.split(" from ").next().unwrap().parse::<u16>().unwrap());
            match *action {
                "zoom" => {}
                "second" => press(&mut engine),
                "third" => {
                    press(&mut engine);
                    press(&mut engine);
                }
                "race" => {
                    engine
                        .arm_and_input(&format!(":{other}wincmd w<CR>"))
                        .unwrap();
                    press(&mut engine);
                    current = engine.eval_str("win_getid()").unwrap().parse().unwrap();
                }
                "tree toggled" => {
                    invoke(&mut engine, "tree", "toggle");
                    step(&mut engine, &mut cell, "closed");
                    invoke(&mut engine, "tree", "toggle");
                }
                "tree toggled twice" => {
                    invoke(&mut engine, "tree", "toggle");
                    step(&mut engine, &mut cell, "closed");
                    invoke(&mut engine, "tree", "toggle");
                    step(&mut engine, &mut cell, "opened");
                    invoke(&mut engine, "tree", "toggle");
                    step(&mut engine, &mut cell, "closed again");
                    invoke(&mut engine, "tree", "toggle");
                }
                "tree opened and pressed at once" => {
                    invoke(&mut engine, "tree", "toggle");
                    step(&mut engine, &mut cell, "closed");
                    for (feature, verb) in [("tree", "toggle"), ("window", "zoom")] {
                        engine
                            .feed(Msg::FeatureInvoke {
                                generation: None,
                                feature: feature.to_string(),
                                verb: verb.to_string(),
                            })
                            .unwrap();
                    }
                    settle(&mut engine, "open and press");
                }
                "tree toggled over a tab trip" => {
                    invoke(&mut engine, "tree", "toggle");
                    step(&mut engine, &mut cell, "closed");
                    keys(&mut engine, TAB_TRIP);
                    step(&mut engine, &mut cell, "back");
                    invoke(&mut engine, "tree", "toggle");
                }
                "tree closed, then pressed" => {
                    invoke(&mut engine, "tree", "toggle");
                    step(&mut engine, &mut cell, "closed");
                    press(&mut engine);
                }
                "tab trip, then pressed" => {
                    keys(&mut engine, TAB_TRIP);
                    step(&mut engine, &mut cell, "back");
                    press(&mut engine);
                }
                _ if AGENT_CYCLES.contains(action) || *action == AGENT_REPLACES => {
                    agent_cycle(&mut engine, action);
                }
                "unzoomed hand|" => {
                    keys(&mut engine, &format!(":{other}wincmd w<CR><C-w>|{TREE_GO}"));
                }
                "unzoomed tree|" => keys(&mut engine, &format!("{TREE_GO}<C-w>|{}", nth(1))),
                "unzoomed tree| nudge" => keys(
                    &mut engine,
                    &format!("{TREE_GO}<C-w>|{}:vertical resize +5<CR>", nth(1)),
                ),
                "shrink" | "grow" => resize(&mut engine, *action == "grow"),
                "unzoomed shrink, then <C-w>=" => {
                    resize_to(&mut engine, 98, 26);
                    // nvim records its own layout in the same input as the key,
                    // before view hears of either
                    keys(
                        &mut engine,
                        &format!("<C-w>=:let g:view_evened = {LAYOUT}<CR>"),
                    );
                }
                "unzoomed shrink" | "unzoomed grow" => {
                    resize(&mut engine, *action == "unzoomed grow")
                }
                COUNTED => {
                    keys(&mut engine, HANDLER_COUNTER);
                    for (width, height) in [(97, 26), (COLS, ROWS)] {
                        resize_to(&mut engine, width, height);
                    }
                    let counts = engine.eval_str(HANDLER_COUNTS).unwrap();
                    cell.trace += &format!("\n    counted  {counts}");
                    counted = Some(counts);
                }
                "unzoomed stepped round trip" => {
                    for (width, height) in
                        [(150, 30), (140, 30), (130, 28), (120, 26), (COLS, ROWS)]
                    {
                        resize_to(&mut engine, width, height);
                    }
                }
                _ if width_trip.is_some() => {
                    let width = width_trip.unwrap();
                    resize_to(&mut engine, width, 26);
                    step(&mut engine, &mut cell, "narrow");
                    resize_to(&mut engine, COLS, ROWS);
                    step(&mut engine, &mut cell, "back");
                    resize_to(&mut engine, width, 26);
                    step(&mut engine, &mut cell, "again");
                    keys(&mut engine, EVEN_HOLDING_TREE);
                    step(&mut engine, &mut cell, "evened");
                    resize_to(&mut engine, COLS, ROWS);
                    keys(&mut engine, EVEN_RESTORE);
                }
                "unzoomed narrow round trips" | "unzoomed narrow round trips, B narrowest" => {
                    if action.ends_with("narrowest") {
                        keys(
                            &mut engine,
                            &format!("{}:vertical resize 1<CR>{}", nth(2), nth(1)),
                        );
                        step(&mut engine, &mut cell, "start");
                    }
                    for (width, height, name) in [
                        (98, 26, "98"),
                        (80, 24, "80"),
                        (98, 26, "98 again"),
                        (COLS, ROWS, "160"),
                        (80, 24, "80 again"),
                    ] {
                        resize_to(&mut engine, width, height);
                        step(&mut engine, &mut cell, name);
                    }
                    resize_to(&mut engine, COLS, ROWS);
                }
                "unzoomed height move round trip" => {
                    // uneven widths, which the columns at 98 alone round away
                    keys(&mut engine, ":vertical resize 80<CR>");
                    step(&mut engine, &mut cell, "start");
                    resize_to(&mut engine, 98, 26);
                    // a window the cursor enters widens to 'winwidth', which is a move
                    // of columns
                    keys(&mut engine, ":exe v:lua.vnth(2) .. 'resize 5'<CR>");
                    step(&mut engine, &mut cell, "moved");
                    resize_to(&mut engine, COLS, ROWS);
                }
                "unzoomed round trip on the other tab" | "tab round trip" => {
                    keys(&mut engine, ":tabnext<CR>");
                    resize_to(&mut engine, 98, 26);
                    resize_to(&mut engine, COLS, ROWS);
                    keys(&mut engine, ":tabprevious<CR>");
                }
                "unzoomed shrink on the other tab" => {
                    keys(&mut engine, ":tabnext<CR>");
                    resize_to(&mut engine, 98, 26);
                    keys(&mut engine, ":tabprevious<CR>");
                    step(&mut engine, &mut cell, "back");
                    resize_to(&mut engine, COLS, ROWS);
                }
                "tab shrink" => {
                    keys(&mut engine, ":tabnext<CR>");
                    resize_to(&mut engine, 98, 26);
                    keys(&mut engine, ":tabprevious<CR>");
                }
                "unzoomed grow on the other tab" => {
                    resize_to(&mut engine, 98, 26);
                    keys(&mut engine, ":tabnext<CR>");
                    resize_to(&mut engine, COLS, ROWS);
                    keys(&mut engine, ":tabprevious<CR>");
                }
                "unzoomed moved round trip" => {
                    resize(&mut engine, false);
                    keys(&mut engine, ":vertical resize 30<CR>");
                    let layout = read(&mut engine);
                    cell.note("moved", &layout, &before);
                    moved = Some(layout);
                    resize_to(&mut engine, COLS, ROWS);
                }
                _ if trip(action).is_some() => {
                    for &(width, height) in trip(action).unwrap() {
                        resize_to(&mut engine, width, height);
                    }
                }
                _ if after_tab_trip(action).is_some() => {
                    keys(&mut engine, ":tabnext<CR>");
                    resize_to(&mut engine, 98, 26);
                    resize_to(&mut engine, COLS, ROWS);
                    keys(&mut engine, ":tabprevious<CR>");
                    keys(&mut engine, &typed(&after_tab_trip(action).unwrap()));
                }
                "tabclose" if tabs => keys(&mut engine, ":tabclose<CR>"),
                _ if narrowing(action).is_some() => {
                    let steps = narrowing(action).unwrap();
                    let mut shown_at = Vec::new();
                    for step in &steps {
                        match step {
                            Narrow::To(width) => resize_to(&mut engine, *width, 26),
                            Narrow::Rows(rows) => resize_to(&mut engine, COLS, *rows),
                            Narrow::Keys { view, .. } => keys(&mut engine, view),
                            Narrow::Press => press(&mut engine),
                        }
                        let layout = read(&mut engine);
                        cell.note(&step.to_string(), &layout, &before);
                        shown_at.push(layout);
                    }
                    let mut nvim = session_in(setup, build);
                    keys(&mut nvim, NOTE_HELD);
                    keys(&mut nvim, NOTE_HELD_ROWS);
                    for (step, shown) in steps.iter().zip(&shown_at) {
                        let share = shown.windows.iter().find(|window| window.kind == 'T');
                        match step {
                            Narrow::To(width) => {
                                resize_to(&mut nvim, *width, 26);
                                if let Some(tree) = share.filter(|_| shown.zoom == 0) {
                                    keys(&mut nvim, &even_columns_holding_share(tree.width));
                                }
                            }
                            Narrow::Rows(rows) => {
                                resize_to(&mut nvim, COLS, *rows);
                                if let Some(tree) = share.filter(|_| shown.zoom == 0) {
                                    keys(&mut nvim, &even_rows_holding_share(tree.height));
                                }
                            }
                            Narrow::Keys {
                                nvim: typed, even, ..
                            } => {
                                keys(&mut nvim, typed);
                                if let Some(tree) = share.filter(|_| *even) {
                                    keys(&mut nvim, &even_columns_holding_share(tree.width));
                                }
                                keys(&mut nvim, NOTE_HELD);
                            }
                            Narrow::Press => {
                                keys(&mut nvim, &set_widths(shown));
                                keys(&mut nvim, NOTE_HELD);
                                if let Some(tree) = share {
                                    keys(&mut nvim, &even_holding_share(tree.width));
                                }
                            }
                        }
                        let expected = read(&mut nvim);
                        cell.note(&format!("nvim {step}"), &expected, &before);
                        // where the widths nvim keeps overrun the row it draws
                        // past the screen's edge, so no person sees a layout there
                        if !matches!(step, Narrow::To(_) | Narrow::Rows(_))
                            || shown.zoom != 0
                            || drawn_past_the_edge(&mut nvim)
                        {
                            continue;
                        }
                        let unit = if matches!(step, Narrow::Rows(_)) {
                            ""
                        } else {
                            " columns"
                        };
                        cell.same(
                            shown,
                            &a_cell_each(&mut nvim, expected),
                            &format!(
                                "at {step}{unit} view laid out other than nvim's <C-w>= \
                                 held at each size in one session"
                            ),
                        );
                    }
                }
                _ => {
                    let keys_of = hand_keys(action)
                        .map(str::to_string)
                        .or_else(|| as_unzoomed(action).map(str::to_string))
                        .or_else(|| row_change.clone())
                        .or_else(|| move_keys(action))
                        .or_else(|| unzoomed_move_keys(action))
                        .or_else(|| standing_keys(action))
                        .or_else(|| residual_keys(action).map(str::to_string))
                        .or_else(|| (*action == "close other").then(|| ":{other}close<CR>".into()))
                        .or_else(|| {
                            (*action == "enter, then close")
                                .then(|| ":{other}wincmd w<CR>:close<CR>".into())
                        })
                        .unwrap_or_else(|| unreachable!("{action}"));
                    keys(&mut engine, &typed(&keys_of));
                }
            }
            let after = read(&mut engine);
            cell.note("after", &after, &before);
            settle(&mut engine, "after");
            let later = read(&mut engine);
            if later != after {
                cell.note("later", &later, &before);
            }
            cell.check(later == after, "the layout moved after nvim settled it");
            let at = |name: &str| {
                steps
                    .iter()
                    .find(|(step, _)| step == name)
                    .map(|(_, layout)| layout.clone())
                    .unwrap()
            };
            let resizes =
                trip(action).is_some() || matches!(*action, "tab round trip" | "tab shrink");
            match *action {
                "zoom" => {}
                "second" => cell.same(&after, &before, "the second press left another layout"),
                // nvim runs each once for each terminal resize
                COUNTED => cell.check(
                    counted.as_deref() == Some("2 2"),
                    "a config's VimResized or WinResized handler ran other than once a resize",
                ),
                "third" => cell.same(
                    &after,
                    &shown,
                    "the third press zoomed other than the first",
                ),
                "race" => {
                    cell.check(
                        after.zoom != 0 && after.zoom == current,
                        "the press after a switch in the same burst did not zoom the window the \
                     cursor ended in",
                    );
                    press(&mut engine);
                    let pressed = read(&mut engine);
                    cell.note("press", &pressed, &before);
                    // entering a window may widen it to 'winwidth' before the press
                    let switched = reference(":{other}wincmd w<CR>");
                    cell.check(
                        pressed == before || pressed == switched,
                        &format!(
                            "the press did not put back the layout from before it, nor the one the \
                         switch alone leaves: {switched}"
                        ),
                    );
                }
                "tab trip, then pressed" => {
                    let back = at("back");
                    if back.zoom == 0 && setup.equalizes {
                        // a config's VimResized handler evened the zoom away
                        // at the trip, so the press zoomed again
                        press(&mut engine);
                        let pressed = read(&mut engine);
                        cell.note("press", &pressed, &before);
                        cell.same(
                            &pressed,
                            &back,
                            "the press after a zoom made over the trip left another layout",
                        );
                    } else {
                        let tripped = reference(TAB_TRIP);
                        cell.note("unzoomed", &tripped, &before);
                        cell.same(
                            &after,
                            &tripped,
                            "the press after a tab trip laid out other than the same trip with no \
                             zoom",
                        );
                    }
                }
                _ if AGENT_CYCLES.contains(action) || *action == AGENT_REPLACES => {
                    let mut put_back = after.clone();
                    if after.zoom != 0 {
                        press(&mut engine);
                        put_back = read(&mut engine);
                        cell.note("press", &put_back, &before);
                    }
                    // the same toggles with no zoom move the tree's share too,
                    // so the share is graded against theirs
                    let unzoomed = {
                        let mut engine = session_in(setup, build);
                        agent_cycle(&mut engine, action);
                        share = engine.surface_layout(NativeSurface::Tree).size;
                        read(&mut engine)
                    };
                    cell.note("unzoomed", &unzoomed, &before);
                    cell.same(
                        &put_back,
                        &unzoomed,
                        "the surfaces closed and opened while zoomed, then the zoom ended, laid \
                         out other than the same toggles with no zoom",
                    );
                }
                "tree closed, then pressed" => {
                    let closed = at("closed");
                    if closed.zoom == 0 {
                        // the close ended the zoom, so the press zoomed again
                        press(&mut engine);
                        let pressed = read(&mut engine);
                        cell.note("press", &pressed, &before);
                        cell.same(
                            &pressed,
                            &closed,
                            "the press after a zoom made over the tree's close left another layout",
                        );
                    } else {
                        let unzoomed = {
                            let mut engine = session_in(setup, build);
                            invoke(&mut engine, "tree", "toggle");
                            read(&mut engine)
                        };
                        cell.note("unzoomed", &unzoomed, &before);
                        // the tree's close hands one axis, so a zoom that changed only
                        // that axis is gone from the layout while the record stands
                        let across = |layout: &Layout| {
                            beside(layout)
                                .iter()
                                .map(|w| {
                                    if setup.anchor == Anchor::Bottom {
                                        w.width
                                    } else {
                                        w.height
                                    }
                                })
                                .collect::<Vec<_>>()
                        };
                        cell.check(
                            across(&shown) == across(&before) || !same_windows(&closed, &unzoomed),
                            "closed: the zoom stood over the layout the same close with no zoom \
                             leaves",
                        );
                        cell.same(
                            &after,
                            &unzoomed,
                            "the press after the tree closed while zoomed laid out other than the \
                             same close with no zoom",
                        );
                    }
                }
                "tree toggled"
                | "tree toggled twice"
                | "tree opened and pressed at once"
                | "tree toggled over a tab trip" => {
                    let mut put_back = after.clone();
                    if after.zoom != 0 {
                        press(&mut engine);
                        put_back = read(&mut engine);
                        cell.note("press", &put_back, &before);
                    }
                    let as_before = |mut layout: Layout| {
                        for window in &mut layout.windows {
                            if window.kind == 'T' {
                                window.id = before.tree().id;
                            }
                        }
                        layout
                    };
                    put_back = as_before(put_back);
                    // A zoom the first reopen ended with the layout put back
                    // leaves the second toggle pair to nvim alone.
                    let cycles =
                        if *action == "tree toggled twice" && as_before(at("opened")) != before {
                            2
                        } else {
                            1
                        };
                    // the layout before, less the row the trip's tabline took
                    let tripped = (*action == "tree toggled over a tab trip")
                        .then(|| as_before(reference(TAB_TRIP)));
                    let unzoomed = {
                        let mut engine = session_in(setup, build);
                        invoke(&mut engine, "tree", "toggle");
                        if *action == "tree toggled over a tab trip" {
                            keys(&mut engine, TAB_TRIP);
                        }
                        invoke(&mut engine, "tree", "toggle");
                        if cycles == 2 {
                            invoke(&mut engine, "tree", "toggle");
                            invoke(&mut engine, "tree", "toggle");
                        }
                        as_before(read(&mut engine))
                    };
                    cell.note("unzoomed", &unzoomed, &before);
                    cell.check(
                        put_back == before
                            || put_back == unzoomed
                            || tripped.as_ref() == Some(&put_back),
                        &format!(
                            "the tree closed and reopened while zoomed, then the zoom ended, left \
                         neither the layout before nor the same toggles with no zoom: {unzoomed}"
                        ),
                    );
                }
                _ if hand_keys(action).is_some() => {
                    let key = hand_keys(action).unwrap();
                    cell.check(
                        after.ids() == before.ids() && after.tree().width == narrowest,
                        "the hand zoom was fought",
                    );
                    press(&mut engine);
                    let pressed = read(&mut engine);
                    cell.note("press", &pressed, &before);
                    if after.zoom != 0 {
                        cell.same(
                            &pressed,
                            &before,
                            "the press over a zoom that stood did not put the layout back",
                        );
                    } else {
                        let hand = {
                            let mut engine = fresh(key);
                            press(&mut engine);
                            read(&mut engine)
                        };
                        let evened = reference(&format!("{key}<C-w>="));
                        // a window the hand zoom squeezed to its minimum on one axis
                        // keeps whatever nvim left it on the other, which a verb
                        // zoom before it set
                        let squeezed_alike = pressed.ids() == hand.ids()
                            && pressed.zoom == hand.zoom
                            && pressed.windows.iter().zip(&hand.windows).all(|(a, e)| {
                                a == e
                                    || (a.height == e.height && a.height <= 3)
                                    || (a.width == e.width && a.width <= 1)
                            });
                        cell.check(
                            pressed == hand || squeezed_alike || pressed == evened,
                            &format!(
                                "the press after the hand zoom neither zoomed as after the same \
                             hand zoom alone ({hand}) nor evened out as nvim's <C-w>= after \
                             the same hand zoom ({evened})"
                            ),
                        );
                    }
                }
                _ if as_unzoomed(action).is_some() => {
                    let keys = as_unzoomed(action).unwrap();
                    // a split refused for want of room leaves the zoom standing,
                    // which nvim does under the same zoom made by hand
                    if after.zoom == shown.zoom && after.ids() == shown.ids() {
                        let hand = reference(&format!("<C-w>_<C-w>|{keys}"));
                        cell.check(
                            same_windows(&after, &hand),
                            &format!(
                                "the zoom stood where the same keys after the same zoom by \
                                 hand lay out other: {hand}"
                            ),
                        );
                    } else {
                        cell.same(
                            &after,
                            &reference(keys),
                            "the action laid out other than the same keys with no zoom",
                        );
                    }
                }
                _ if row_change.is_some() => {
                    let expected = reference(row_change.as_ref().unwrap());
                    cell.check(after.zoom == shown.zoom, "the zoom ended");
                    press(&mut engine);
                    let pressed = read(&mut engine);
                    cell.note("press", &pressed, &before);
                    let undone = matches!(
                        *action,
                        "command line row" | "command line rows" | "global winbar"
                    );
                    cell.check(
                        pressed == expected || undone && pressed == before,
                        &format!(
                            "the press laid out other than the same change with no zoom: {expected}"
                        ),
                    );
                }
                _ if move_keys(action).is_some() || unzoomed_move_keys(action).is_some() => {
                    let moves = move_keys(action)
                        .or_else(|| unzoomed_move_keys(action))
                        .unwrap();
                    press(&mut engine);
                    let pressed = read(&mut engine);
                    cell.note("press", &pressed, &before);
                    if zooms && after.zoom == shown.zoom && after.ids() == shown.ids() {
                        cell.same(
                            &pressed,
                            &before,
                            "the press over a zoom that stood did not put the layout back",
                        );
                    } else if after.zoom != 0 {
                        cell.check(
                            pressed.zoom == 0,
                            "the press over a zoom the move reshaped did not end it",
                        );
                    } else {
                        if pressed.zoom != 0 {
                            press(&mut engine);
                            let again = read(&mut engine);
                            cell.note("again", &again, &before);
                            cell.same(
                                &again,
                                &after,
                                "the second press did not return the layout the move left",
                            );
                        } else {
                            let in_tree =
                                engine.eval_str("v:lua.vtree() == winnr()").unwrap() == "1";
                            let winwidth: u16 =
                                engine.eval_str("&winwidth").unwrap().parse().unwrap();
                            let even = evened_as_the_person(&mut engine);
                            cell.note("even", &even, &before);
                            cell.check(
                                pressed == even
                                    && ({
                                        let mut a = after.ids();
                                        a.sort_unstable();
                                        let mut b = before.ids();
                                        b.sort_unstable();
                                        a != b
                                    }
                                    // a tree alone across the screen has no share
                                    || pressed.windows.iter().map(|w| w.width).max()
                                        == Some(pressed.tree().width)
                                    || pressed.tree().width == before.tree().width
                                    // 'winwidth' widens the window the cursor stands in
                                    || in_tree
                                        && pressed.tree().width > before.tree().width
                                        && pressed.tree().width <= winwidth),
                                &format!(
                                "the press after the move ({moves}) neither zoomed nor left the \
                                 tree at its share and the rest as nvim's <C-w>= with the tree \
                                 held lays them out: {even}"
                            ),
                            );
                        }
                    }
                }
                _ if residual_keys(action).is_some() => {
                    if after != evened() {
                        cell.check(after.zoom == shown.zoom, "the zoom ended off nvim's <C-w>=");
                        press(&mut engine);
                        let pressed = read(&mut engine);
                        cell.note("press", &pressed, &before);
                        cell.same(&pressed, &before, "the press did not put the layout back");
                    }
                }
                _ if resizes && equalizes => {
                    // the evened layout at the size the action leaves
                    let evened = if *action == "tab shrink" {
                        let mut engine = session_in(setup, build);
                        resize_to(&mut engine, 98, 26);
                        keys(&mut engine, "<C-w>=");
                        read(&mut engine)
                    } else {
                        evened()
                    };
                    if after.zoom == shown.zoom && after.zoom != 0 {
                        press(&mut engine);
                        let pressed = read(&mut engine);
                        cell.note("press", &pressed, &before);
                        cell.check(
                            pressed == before || same_windows(&pressed, &evened),
                            &format!(
                                "the press after resizes the config evens out left neither the \
                             layout before nor nvim's <C-w>=: {evened}"
                            ),
                        );
                    } else {
                        cell.check(
                            same_windows(&after, &evened),
                            &format!(
                                "resizes the config evens out left other than nvim's <C-w>=: \
                             {evened}"
                            ),
                        );
                    }
                }
                "tab shrink" => {
                    let here = shrunk_here.as_ref().unwrap();
                    cell.check(after.zoom == shown.zoom, "the zoom ended");
                    press(&mut engine);
                    let pressed = read(&mut engine);
                    cell.note("press", &pressed, &before);
                    cell.check(
                        pressed.ids() == before.ids()
                            && pressed.tree().width == here.tree().width
                            && scaled_to(&before, &pressed, 98.0, 26.0),
                        &format!(
                            "the press after a shrink on another tabpage put back other than the \
                         layout before the zoom at the new size: {here}"
                        ),
                    );
                }
                _ if after_tab_trip(action).is_some() => {
                    let expected = reference(&after_tab_trip(action).unwrap());
                    cell.same(
                        &after,
                        &expected,
                        "a move after a resize and back on another tabpage laid out other than \
                     the same move alone",
                    );
                }
                "close other" | "enter, then close" => {
                    let mut put_back = after.clone();
                    if after.zoom != 0 {
                        press(&mut engine);
                        put_back = read(&mut engine);
                        cell.note("press", &put_back, &before);
                    }
                    let closed = if *action == "close other" {
                        &closed_there
                    } else if after.zoom == 0 && entered_closed_fitted.is_some() {
                        &entered_closed_fitted
                    } else {
                        &entered_closed
                    };
                    cell.same(
                        &put_back,
                        closed.as_ref().unwrap(),
                        "closing another window put the layout back other than nvim's <C-w>= \
                     after the same close",
                    );
                }
                "tabclose" if tabs => cell.same(
                    &after,
                    tab_closed.as_ref().unwrap(),
                    "closing the zoomed tabpage laid out other than nvim's own close",
                ),
                "shrink" | "grow" if equalizes && after.zoom == 0 => {
                    let evened = if *action == "grow" {
                        &grown_evened
                    } else {
                        &shrunk_evened
                    };
                    cell.same(
                    &after,
                    evened.as_ref().unwrap(),
                    "the resize the config evens out left other than nvim's <C-w>= at that size",
                );
                }
                "shrink" | "grow" => {
                    let resized = if *action == "grow" {
                        &grown_free
                    } else {
                        &shrunk_free
                    };
                    let resized = resized.as_ref().unwrap();
                    cell.check(
                        after.zoom == shown.zoom
                            && after.ids() == shown.ids()
                            && after.tree().width == narrowest,
                        "the zoom no longer fills the resized terminal",
                    );
                    press(&mut engine);
                    let pressed = read(&mut engine);
                    cell.note("press", &pressed, &before);
                    cell.check(
                        pressed.ids() == before.ids()
                            && pressed.tree().width == resized.tree().width
                            && scaled(&before, &pressed, *action == "grow"),
                        &format!(
                            "the press after the resize put back other than the layout before \
                         the zoom at the new size, the tree as the resize alone: {resized}"
                        ),
                    );
                }
                "unzoomed shrink" | "unzoomed grow" => {
                    let grow = *action == "unzoomed grow";
                    let alone = if grow { &grown } else { &shrunk };
                    let alone = alone.as_ref().unwrap();
                    cell.check(
                        after.tree().width == alone.tree().width,
                        &format!("the tree is not at its share: {alone}"),
                    );
                    let cramped = cramped(&mut engine, &before, &after);
                    let even_held = |cell: &mut Cell, what: &str| {
                        let even = {
                            let mut engine = session_in(setup, build);
                            keys(&mut engine, NOTE_HELD);
                            resize(&mut engine, grow);
                            keys(&mut engine, &even_holding_share(after.tree().width));
                            read(&mut engine)
                        };
                        cell.same(&after, &even, what);
                    };
                    if !equalizes && row && before == evened() {
                        even_held(
                            &mut cell,
                            "the resize of a layout <C-w>= laid out from the cursor's window \
                             left other than nvim's <C-w>= there with the tree held",
                        );
                    } else if !equalizes && row && cramped {
                        even_held(
                            &mut cell,
                            "the resize a share in proportion leaves the cursor's window under \
                             its 'winwidth' in left other than nvim's <C-w>= from it with the \
                             tree held",
                        );
                    } else if !equalizes {
                        cell.check(
                            spread(&before, &after),
                            "the windows beside the tree did not share the resize in \
                         proportion to their widths",
                        );
                    } else {
                        let evened = if grow { &grown_evened } else { &shrunk_evened };
                        let evened = evened.as_ref().unwrap();
                        cell.check(
                            same_windows(&after, evened),
                            &format!(
                                "the resize the config evens out left other than nvim's <C-w>= \
                             at that size: {evened}"
                            ),
                        );
                    }
                }
                _ if equalizes
                    && (width_trip.is_some() || *action == "unzoomed stepped round trip") =>
                {
                    // the last resize back runs the config's even from the
                    // cursor's window under the lowered 'winwidth' and
                    // 'winheight' of EVEN_HOLDING_TREE
                    let evened = from.as_ref().map_or_else(evened, |keys| {
                        reference(&format!("{keys}{EVEN_LOWERED}<C-w>={EVEN_RESTORE}"))
                    });
                    cell.check(
                        same_windows(&after, &evened),
                        &format!(
                            "the resizes and back the config evens out left other than nvim's \
                         <C-w>=: {evened}"
                        ),
                    );
                    if let Some(keys) = &from {
                        let evened = reference(&format!("{keys}<C-w>="));
                        cell.same(
                            &at("back"),
                            &evened,
                            "back: the resize back the config evens out from the cursor's \
                             window left other than nvim's <C-w>= there",
                        );
                    }
                    if let Some(width) = width_trip {
                        let narrow_evened = {
                            let mut engine = session_in(setup, build);
                            resize_to(&mut engine, width, 26);
                            keys(&mut engine, "<C-w>=");
                            read(&mut engine)
                        };
                        for name in ["narrow", "again"] {
                            cell.same(
                                &at(name),
                                &narrow_evened,
                                &format!(
                                    "{name}: the shrink the config evens out left other than \
                                     nvim's <C-w>= at that size"
                                ),
                            );
                        }
                    }
                }
                "unzoomed stepped round trip" => {
                    cell.same(&after, &before, "resizes and back left another layout");
                }
                "unzoomed shrink, then <C-w>=" => {
                    let evened = engine.eval_str("g:view_evened").unwrap();
                    cell.check(
                        engine.eval_str(LAYOUT).unwrap() == evened,
                        "view moved windows after the person's <C-w>= following a shrink",
                    );
                }
                _ if width_trip.is_some() => {
                    cell.same(
                        &at("back"),
                        &before,
                        "a shrink and a resize back left another layout",
                    );
                    if setup.sizes_held {
                        let width = held_width(width_trip.unwrap());
                        for name in ["narrow", "again"] {
                            let layout = at(name);
                            cell.check(
                                held.iter().all(|id| {
                                    layout
                                        .windows
                                        .iter()
                                        .any(|w| w.id == *id && w.width == width)
                                }),
                                &format!(
                                    "{name}: a window holding its width is not at the {width} \
                                     columns the config's VimResized handler set it to"
                                ),
                            );
                        }
                    }
                    let (narrow, again) = (at("narrow"), at("again"));
                    cell.same(
                        &again,
                        &narrow,
                        "the same shrink twice laid out differently",
                    );
                    // a layout nvim's <C-w>= gives is one its <C-w>= gives at the
                    // new size as well
                    let equal = before == evened();
                    if row && (equal || cramped(&mut engine, &before, &narrow)) {
                        let width = width_trip.unwrap();
                        let even = {
                            let mut engine = session_in(setup, build);
                            keys(&mut engine, NOTE_HELD);
                            resize_to(&mut engine, width, 26);
                            keys(&mut engine, &even_holding_share(narrow.tree().width));
                            read(&mut engine)
                        };
                        cell.same(
                            &narrow,
                            &even,
                            if equal {
                                "the shrink of a layout <C-w>= laid out from the cursor's window \
                                 left other than nvim's <C-w>= there with the tree held"
                            } else {
                                "the shrink a share in proportion leaves the cursor's window \
                                 under its 'winwidth' in left other than nvim's <C-w>= from it \
                                 with the tree held"
                            },
                        );
                    } else if row {
                        cell.check(
                            spread(&before, &narrow),
                            "the windows beside the tree did not share the shrink in proportion \
                         to their widths",
                        );
                    }
                }
                "unzoomed narrow round trips" | "unzoomed narrow round trips, B narrowest" => {
                    let start = if action.ends_with("narrowest") {
                        at("start")
                    } else {
                        before.clone()
                    };
                    for (columns, reference) in narrow_tree.as_ref().unwrap() {
                        let tree = reference.tree().width;
                        let again = format!("{columns} again");
                        cell.check(
                            at(columns).tree().width == tree && at(&again).tree().width == tree,
                            &format!("the tree is not at its share of {columns} columns, {tree}"),
                        );
                        if (shape.wfw || row && before == evened())
                            && !action.ends_with("narrowest")
                        {
                            let widths = |layout: &Layout| -> Vec<u16> {
                                layout.windows.iter().map(|window| window.width).collect()
                            };
                            cell.check(
                                widths(&at(columns)) == widths(reference),
                                &format!(
                                    "at {columns} columns the windows stand other than nvim's \
                                     <C-w>= with the tree held at its share: {reference}"
                                ),
                            );
                        }
                    }
                    cell.same(
                        &at("98 again"),
                        &at("98"),
                        "98 to 80 and back left another layout",
                    );
                    cell.same(
                        &at("160"),
                        &start,
                        "the resizes back to 160 left another layout",
                    );
                    cell.same(&after, &start, "160 to 80 and back left another layout");
                }
                "unzoomed height move round trip" => {
                    let widths = |layout: &Layout| -> Vec<u16> {
                        layout.windows.iter().map(|window| window.width).collect()
                    };
                    let start = at("start");
                    cell.check(
                        widths(&after) == widths(&start),
                        &format!(
                        "a move of rows between the resizes changed the columns the resize back \
                         gave: {start}"
                    ),
                    );
                }
                // nvim gives no reference for a tabpage resized while another
                // was shown, so under a handler sizing the shown tabpage's held
                // windows these grade the held widths and the tree
                "unzoomed shrink on the other tab" | "unzoomed grow on the other tab"
                    if setup.sizes_held =>
                {
                    let (layout, width) = if *action == "unzoomed grow on the other tab" {
                        (after.clone(), held_width(98))
                    } else {
                        (at("back"), held_width(COLS))
                    };
                    cell.check(
                        held.iter().all(|id| {
                            layout
                                .windows
                                .iter()
                                .any(|w| w.id == *id && w.width == width)
                        }),
                        &format!(
                            "a window holding its width is not at the {width} columns the \
                             config's VimResized handler last set it to on this tabpage"
                        ),
                    );
                    cell.check(
                        after.tree() == before.tree(),
                        "a resize while another tabpage was shown moved the tree",
                    );
                    if *action == "unzoomed shrink on the other tab" {
                        cell.same(&after, &before, "the resize back left another layout");
                    }
                }
                "unzoomed shrink on the other tab" => {
                    let here = shrunk_here.as_ref().unwrap();
                    cell.same(
                        &at("back"),
                        here,
                        "a shrink while another tabpage was shown laid this one out other than \
                     a shrink on it",
                    );
                    cell.same(&after, &before, "the resize back left another layout");
                }
                "unzoomed round trip on the other tab" | "unzoomed grow on the other tab" => {
                    cell.same(
                        &after,
                        &before,
                        "a resize while another tabpage was shown left another layout",
                    );
                }
                "unzoomed moved round trip" => {
                    let moved = moved.as_ref().unwrap();
                    cell.check(
                        after.tree() == before.tree() && spread(moved, &after),
                        "the resize back after a window was moved did not share the cells in \
                     proportion to the widths it was moved to",
                    );
                }
                "unzoomed hand|" | "unzoomed tree|" | "unzoomed tree| nudge" => {
                    invoke(&mut engine, "tree", "toggle");
                    invoke(&mut engine, "tree", "toggle");
                    let mut reopened = read(&mut engine);
                    cell.note("reopen", &reopened, &before);
                    // the tree reopens in a window of its own
                    for window in &mut reopened.windows {
                        if window.kind == 'T' {
                            window.id = before.tree().id;
                        }
                    }
                    // a hand zoom of the window beside the tree reopens it exactly
                    // where that is the only window; anywhere else the windows
                    // beside it lay out as nvim's own close and split of the tree
                    let tree_only = *action != "unzoomed hand|" || before.windows.len() > 2;
                    cell.check(
                        reopened == before
                            || tree_only && reopened.tree().width == before.tree().width,
                        &format!("the tree reopened off its share after {action}: {before}"),
                    );
                }
                _ if narrowing(action).is_some() => {}
                _ => {
                    cell.check(after.zoom == shown.zoom, "the zoom ended");
                    press(&mut engine);
                    let pressed = read(&mut engine);
                    cell.note("press", &pressed, &before);
                    cell.same(&pressed, &before, "the press did not put the layout back");
                }
            }
            // a width the person gives a window beside the tree by hand is the
            // tree's share from then on
            let by_hand = unzoomed_move_keys(action).is_some()
                || *action == "unzoomed height move round trip";
            cell.check(
                by_hand || engine.surface_layout(NativeSurface::Tree).size == share,
                "the tree's share changed",
            );
            cell
        });
        match std::panic::catch_unwind(run) {
            Ok(cell) => cells.push((*action, cell)),
            Err(panic) => {
                let what = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_string()))
                    .unwrap_or_default();
                cells.push((
                    *action,
                    Cell {
                        name: format!("{name} / {action}"),
                        trace: String::new(),
                        wrong: vec![format!("the cell panicked: {what}")],
                    },
                ));
            }
        }
    }
    let mut wrong = Vec::new();
    for (action, cell) in &cells {
        let failed = reasons(&cell.wrong);
        let listed = known(setup, shape, action);
        let (verdict, fails) = verdict(&failed, listed);
        println!(
            "CELL {verdict} {} {} {action} :: {}{}",
            setup.id, shape.id, cell.name, cell.trace
        );
        if !failed.is_empty() {
            println!("REASONS\t{}\t{}\t{action}\t{failed}", setup.id, shape.id);
        }
        if fails {
            wrong.push(match verdict {
                "FIXED" => format!(
                    "{}: passes, so its line in window_zoom_matrix_known.tsv goes",
                    cell.name
                ),
                "CHANGED" => format!(
                    "{}: listed as failing `{}`, fails `{failed}`{}",
                    cell.name,
                    listed.unwrap_or_default(),
                    cell.trace
                ),
                _ => format!("{}: {}{}", cell.name, cell.wrong.join("; "), cell.trace),
            });
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The checks a cell failed, as its line in the known list states them:
/// each message with the layouts it quotes cut out, sorted, and joined by
/// `; `. A panic is its message's first line.
fn reasons(wrong: &[String]) -> String {
    let mut all: Vec<String> = wrong
        .iter()
        .map(|message| {
            let mut text = message.lines().next().unwrap_or_default().to_string();
            while let Some(start) = text.find("ch=") {
                let Some(v) = text[start..].find(" v=") else {
                    break;
                };
                let end = start + v + 3;
                let digits = text[end..]
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(text.len() - end);
                text.replace_range(start..end + digits, "<layout>");
            }
            text
        })
        .collect();
    all.sort();
    all.dedup();
    all.join("; ")
}

/// A cell's verdict from the checks it failed and the ones its line in the
/// known list states, and whether it fails the run: an unlisted cell that
/// fails, a listed cell that passes, and a listed cell that fails other
/// checks than its line states, so the list only shrinks and a listed
/// cell cannot hide a new failure.
fn verdict(failed: &str, listed: Option<&str>) -> (&'static str, bool) {
    match (failed.is_empty(), listed) {
        (true, None) => ("ok", false),
        (false, Some(stated)) if stated == failed => ("KNOWN", false),
        (false, Some(_)) => ("CHANGED", true),
        (false, None) => ("FAIL", true),
        (true, Some(_)) => ("FIXED", true),
    }
}

/// One layout every setup runs: the keys that build it from the first
/// window beside the tree, and what the actions it takes depend on.
struct Shape {
    id: &'static str,
    name: &'static str,
    build: fn() -> String,
    /// The windows beside the tree stand in one row.
    row: bool,
    /// How many windows stand beside the tree.
    beside: usize,
    stacked: bool,
    /// A window beside the tree holds `winfixwidth`.
    wfw: bool,
    tabs: bool,
    float: bool,
    extra: &'static [&'static str],
    /// The narrowing actions the layout runs under [`NARROWED_UNDER`].
    narrowing: &'static [&'static str],
    /// The layout runs only under a setup whose config sizes the windows
    /// holding their width ([`HELD_SIZER`]), with its tabpage trips.
    held_sized_only: bool,
    /// The layout runs only the actions that show or take the tabline or a
    /// status line row ([`ROW_TAKERS`]).
    rows_only: bool,
    /// The layout runs only `tree closed, then pressed`.
    closes_only: bool,
    /// The layout runs only its narrowing actions.
    narrowings_only: bool,
}

const SETUPS: [Setup; 39] = [
    Setup::new("s01", "base", ""),
    Setup::new("s02", "noequalalways", ":set noequalalways<CR>"),
    Setup::new("s03", "winwidth=60", ":set winwidth=60<CR>"),
    Setup::new("s04", "winheight=999", ":set winheight=999<CR>"),
    Setup::new("s05", "laststatus=3", ":set laststatus=3<CR>"),
    Setup::new("s06", "laststatus=0", ":set laststatus=0<CR>"),
    Setup::new("s07", "winbar", ":set winbar=%f<CR>"),
    Setup::new("s08", "cmdheight=1", ":set cmdheight=1<CR>"),
    Setup::new("s09", "cmdheight=2", ":set cmdheight=2<CR>"),
    Setup {
        equalizes: true,
        ..Setup::new("s10", "VimResized equalizer", EQUALIZER)
    },
    Setup {
        equalizes: true,
        ..Setup::new("s11", "scheduled VimResized equalizer", SCHEDULED_EQUALIZER)
    },
    Setup {
        equalizes: true,
        ..Setup::new("s12", "timed VimResized equalizer", TIMED_EQUALIZER)
    },
    Setup::new(
        "s13",
        "splitright splitbelow",
        ":set splitright splitbelow<CR>",
    ),
    Setup {
        fit_active: true,
        ..Setup::new("s14", "fit_active", "")
    },
    Setup {
        tabline: false,
        ..Setup::new("s15", "nvim's own tabline", "")
    },
    Setup {
        anchor: Anchor::Right,
        ..Setup::new("s16", "tree on the right", "")
    },
    Setup::new("s17", "winminheight=3", ":set winminheight=3<CR>"),
    Setup {
        sizes_held: true,
        ..Setup::new("s18", "VimResized handler sizing held windows", HELD_SIZER)
    },
    Setup {
        sizes_free: true,
        ..Setup::new("s19", "VimResized handler sizing A to 40", FREE_SIZER)
    },
    Setup {
        anchor: Anchor::Bottom,
        ..Setup::new(
            "s20",
            "tree at the bottom, splitkeep=screen",
            ":set splitkeep=screen<CR>",
        )
    },
    Setup {
        sizes_held: true,
        ..Setup::new(
            "s21",
            "VimResized handler sizing held windows by :vertical resize",
            HELD_SIZER_EX,
        )
    },
    Setup {
        sizes_free: true,
        ..Setup::new(
            "s22",
            "VimResized handler sizing A to 40 by :vertical resize",
            FREE_SIZER_EX,
        )
    },
    Setup::new("s23", "winminwidth=0", ":set winminwidth=0<CR>"),
    Setup {
        evens_closes: true,
        ..Setup::new("s24", "WinClosed equalizer", CLOSE_EQUALIZER)
    },
    Setup {
        sizes_free: true,
        ..Setup::new(
            "s25",
            "VimResized handler sizing A to 40 by vim.cmd",
            FREE_SIZER_CMD,
        )
    },
    Setup {
        sizes_free: true,
        ..Setup::new(
            "s26",
            "Vimscript VimResized handler sizing A to 40",
            FREE_SIZER_VIM,
        )
    },
    Setup {
        agent: Some((Anchor::Right, 20)),
        agent_open: true,
        ..Setup::new(
            "s27",
            "agent panel at 20 on the right, noequalalways",
            ":set noequalalways<CR>",
        )
    },
    Setup {
        agent: Some((Anchor::Left, 40)),
        ..Setup::new(
            "s28",
            "agent panel at 40 on the left, noequalalways, winwidth=60",
            ":set noequalalways winwidth=60<CR>",
        )
    },
    Setup {
        agent: Some((Anchor::Right, 20)),
        agent_open: true,
        ..Setup::new(
            "s29",
            "agent panel at 20 on the right, noequalalways, winwidth=60",
            ":set noequalalways winwidth=60<CR>",
        )
    },
    Setup::new("s30", "winminheight=0", ":set winminheight=0<CR>"),
    Setup {
        anchor: Anchor::Bottom,
        ..Setup::new(
            "s31",
            "tree at the bottom, winminheight=0",
            ":set winminheight=0<CR>",
        )
    },
    Setup {
        sizes_held: true,
        ..Setup::new(
            "s32",
            "VimResized handler sizing A to 40 and held windows by Vimscript's win_execute()",
            FREE_SIZER_MIXED,
        )
    },
    Setup {
        agent: Some((Anchor::Right, 20)),
        ..Setup::new(
            "s33",
            "agent panel at 20 on the right, closed, noequalalways",
            ":set noequalalways<CR>",
        )
    },
    Setup {
        agent: Some((Anchor::Right, 20)),
        agent_open: true,
        ..Setup::new("s34", "agent panel at 20 on the right, equalalways", "")
    },
    Setup {
        agent: Some((Anchor::Bottom, 10)),
        agent_open: true,
        ..Setup::new("s35", "agent panel at 10 at the bottom, equalalways", "")
    },
    Setup {
        agent: Some((Anchor::Left, 20)),
        ..Setup::new(
            "s36",
            "agent panel at 20 on the left, closed, equalalways",
            "",
        )
    },
    Setup {
        agent: Some((Anchor::Bottom, 10)),
        agent_open: true,
        ..Setup::new(
            "s37",
            "agent panel at 10 at the bottom, laststatus=3",
            ":set laststatus=3<CR>",
        )
    },
    Setup {
        tree_by_hand: Some(30),
        ..Setup::new("s38", "the tree resized by hand to 30", "")
    },
    Setup {
        tree_by_hand: Some(30),
        ..Setup::new(
            "s39",
            "the tree resized by hand to 30, noequalalways",
            ":set noequalalways<CR>",
        )
    },
];

impl Setup {
    const fn new(id: &'static str, name: &'static str, prefix: &'static str) -> Self {
        Self {
            id,
            name,
            prefix,
            anchor: Anchor::Left,
            fit_active: false,
            tabline: true,
            sizes_held: false,
            sizes_free: false,
            evens_closes: false,
            agent: None,
            agent_open: false,
            equalizes: false,
            tree_by_hand: None,
        }
    }
}

impl Shape {
    const fn new(id: &'static str, name: &'static str, build: fn() -> String) -> Self {
        Self {
            id,
            name,
            build,
            row: false,
            beside: 2,
            stacked: false,
            wfw: false,
            tabs: false,
            float: false,
            extra: &[],
            narrowing: &[],
            held_sized_only: false,
            rows_only: false,
            closes_only: false,
            narrowings_only: false,
        }
    }

    const fn row(self, beside: usize) -> Self {
        Self {
            row: true,
            beside,
            ..self
        }
    }
}

const SHAPES: [Shape; 27] = [
    Shape::new("l01", "tree | A", String::new).row(1),
    Shape::new("l02", "tree | A | B", || ":vsplit<CR>".into()).row(2),
    Shape::new("l03", "tree | A | B | C", || {
        ":vsplit<CR>:vsplit<CR>".into()
    })
    .row(3),
    Shape::new("l04", "tree | A | B | C | D | E", || {
        ":vsplit<CR>:vsplit<CR>:vsplit<CR>:vsplit<CR>".into()
    })
    .row(5),
    Shape::new("l05", "tree | A 80 | B", || {
        ":vsplit<CR>:vertical resize 80<CR>".into()
    })
    .row(2),
    Shape {
        wfw: true,
        narrowing: TREE_FIRST,
        ..Shape::new("l06", "tree | A | F, F holds its width", || {
            ":belowright 30vsplit<CR>:setlocal winfixwidth<CR><C-w>h".into()
        })
    },
    Shape {
        stacked: true,
        ..Shape::new("l07", "tree | (A over F), F holds its height", || {
            ":belowright 10split<CR>:setlocal winfixheight<CR><C-w>k".into()
        })
    },
    Shape {
        stacked: true,
        ..Shape::new("l08", "tree | (A over B)", || ":split<CR>".into())
    },
    Shape {
        stacked: true,
        beside: 3,
        ..Shape::new("l09", "tree | A | (B over C)", || {
            ":vsplit<CR><C-w>l:split<CR><C-w>h".into()
        })
    },
    Shape {
        stacked: true,
        beside: 4,
        extra: &[
            "enter B",
            "enter D",
            "enter C",
            "unzoomed round trip at 79 from B",
            "unzoomed round trip at 97 from B",
            "unzoomed round trip at 119 from B",
            "unzoomed round trip at 79 from D",
            "unzoomed round trip at 97 from D",
            "unzoomed round trip at 119 from D",
            "unzoomed round trip at 79 from C",
            "unzoomed round trip at 97 from C",
            "unzoomed round trip at 119 from C",
        ],
        ..Shape::new("l10", "tree | A | ((B | D) over C)", || {
            format!(":vsplit<CR><C-w>l:split<CR>:vsplit<CR>{}", nth(1))
        })
    },
    Shape {
        stacked: true,
        beside: 4,
        extra: &[
            "unzoomed round trip at 79 from B",
            "unzoomed round trip at 97 from B",
            "unzoomed round trip at 119 from B",
            "unzoomed round trip at 79 from C",
            "unzoomed round trip at 97 from C",
            "unzoomed round trip at 119 from C",
            "unzoomed round trip at 79 from D",
            "unzoomed round trip at 97 from D",
            "unzoomed round trip at 119 from D",
        ],
        ..Shape::new("l11", "tree | A | (B over (C | D))", || {
            format!(":vsplit<CR><C-w>l:split<CR><C-w>j:vsplit<CR>{}", nth(1))
        })
    },
    Shape {
        stacked: true,
        ..Shape::new("l12", "tree | A, list below", || {
            format!(":botright copen<CR>{}", nth(1))
        })
    },
    Shape {
        tabs: true,
        ..Shape::new("l13", "two tabpages", || {
            ":vsplit<CR>:tabnew<CR>:vsplit<CR>:tabprevious<CR>".into()
        })
        .row(2)
    },
    Shape {
        tabs: true,
        ..Shape::new("l14", "three tabpages", || {
            ":vsplit<CR>:tabnew<CR>:vsplit<CR>:tabnew<CR>:tabfirst<CR>".into()
        })
        .row(2)
    },
    Shape {
        float: true,
        ..Shape::new("l15", "tree | A | B, a float", || {
            format!(":vsplit<CR>{FLOAT_OPEN}")
        })
        .row(2)
    },
    Shape {
        wfw: true,
        narrowing: NARROWINGS,
        ..Shape::new(
            "l16",
            "sidebar | tree | A, the sidebar holds its width",
            || ":topleft 30vsplit<CR>:setlocal winfixwidth<CR><C-w>p".into(),
        )
    },
    Shape {
        wfw: true,
        stacked: true,
        narrowing: TREE_FIRST,
        ..Shape::new(
            "l17",
            "tree | A | (F over G), F and G hold their width",
            || {
                ":belowright 30vsplit<CR>:setlocal winfixwidth<CR>:split<CR>\
                 :setlocal winfixwidth<CR><C-w>h"
                    .into()
            },
        )
    },
    Shape {
        wfw: true,
        tabs: true,
        held_sized_only: true,
        ..Shape::new(
            "l18",
            "tree | A | F, F holds its width, a second tabpage holding one too",
            || {
                ":belowright 30vsplit<CR>:setlocal winfixwidth<CR><C-w>h:tabnew<CR>\
                 :belowright 30vsplit<CR>:setlocal winfixwidth<CR>:tabprevious<CR>"
                    .into()
            },
        )
    },
    Shape {
        wfw: true,
        stacked: true,
        ..Shape::new(
            "l19",
            "tree | A | (F over G over H), all three hold their width",
            || {
                ":belowright 30vsplit<CR>:setlocal winfixwidth<CR>:split<CR>\
                 :setlocal winfixwidth<CR>:split<CR>:setlocal winfixwidth<CR><C-w>h"
                    .into()
            },
        )
    },
    Shape {
        wfw: true,
        stacked: true,
        ..Shape::new(
            "l20",
            "tree | A | (F over G) | (H over I), each column holds its width",
            || {
                ":belowright 30vsplit<CR>:setlocal winfixwidth<CR>:split<CR>\
                 :setlocal winfixwidth<CR><C-w>h:belowright 30vsplit<CR>:setlocal winfixwidth<CR>\
                 :split<CR>:setlocal winfixwidth<CR><C-w>h"
                    .into()
            },
        )
    },
    Shape {
        wfw: true,
        stacked: true,
        ..Shape::new(
            "l21",
            "(F over G) at the far edge, F and G hold their width",
            || {
                ":let g:va = win_getid()<CR>:topleft 30vsplit<CR>:setlocal winfixwidth<CR>\
                 :split<CR>:setlocal winfixwidth<CR>:call win_gotoid(g:va)<CR>"
                    .into()
            },
        )
    },
    Shape {
        stacked: true,
        beside: 4,
        rows_only: true,
        extra: &["tab trip, then pressed"],
        ..Shape::new(
            "l22",
            "tree | (A over B) | (C over D), B, C and D hold their height",
            || {
                format!(
                    ":vsplit<CR>:split<CR><C-w>j:setlocal winfixheight<CR><C-w>l:split<CR>\
                     :setlocal winfixheight<CR><C-w>j:setlocal winfixheight<CR>{}",
                    nth(1)
                )
            },
        )
    },
    Shape {
        wfw: true,
        beside: 3,
        ..Shape::new("l23", "tree | F | G | A, F and G hold their width", || {
            ":leftabove 30vsplit<CR>:setlocal winfixwidth<CR><C-w>l\
             :leftabove 25vsplit<CR>:setlocal winfixwidth<CR><C-w>l"
                .into()
        })
    },
    Shape {
        stacked: true,
        beside: 3,
        closes_only: true,
        ..Shape::new("l24", "(tree | A) over (B | C), B one column wide", || {
            format!(":botright split<CR>:vsplit<CR>{LINE_UP}{}", nth(1))
        })
    },
    Shape {
        wfw: true,
        narrowing: TREE_FIRST,
        narrowings_only: true,
        ..Shape::new(
            "l25",
            "tree | A | F, F holds its width, the cursor in F",
            || ":belowright 30vsplit<CR>:setlocal winfixwidth<CR>".into(),
        )
    },
    Shape {
        narrowing: TREE_FIRST,
        narrowings_only: true,
        ..Shape::new("l26", "tree | A | B, the cursor in B", || {
            ":vsplit<CR><C-w>l".into()
        })
        .row(2)
    },
    Shape {
        stacked: true,
        ..Shape::new("l27", "tree | (A over B), A at 5 rows", || {
            ":split<CR>:resize 5<CR>".into()
        })
    },
];

/// The window below the tree nearest its side set to one column, which
/// lines its edges up with the tree's once a zoom squeezes the tree.
const LINE_UP: &str = ":lua local t = vim.fn.win_getid(vtree()) \
    local at, w = vim.api.nvim_win_get_position(t), vim.api.nvim_win_get_width(t) \
    local near, best = nil, math.huge for _, x in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
    local p = vim.api.nvim_win_get_position(x) local d = math.abs(p[2] - at[2]) \
    + math.abs(p[2] + vim.api.nvim_win_get_width(x) - at[2] - w) \
    if p[1] > at[1] and d < best then near, best = x, d end end \
    vim.api.nvim_win_set_width(near, 1)<CR>";

/// The actions that show or take the tabline or a status line row.
const ROW_TAKERS: &[&str] = &[
    "laststatus=3",
    "laststatus=2",
    "laststatus=0",
    "showtabline=0",
    "showtabline=2",
    "tab trip, then pressed",
];

/// The actions every layout takes from a zoom.
const ZOOMED: &[&str] = &[
    "zoom",
    "second",
    "third",
    "hand|",
    "hand_",
    "hand|_",
    "hand=",
    "2<C-w>=",
    "enter",
    "close",
    "close other",
    "vsplit",
    "split",
    "only",
    "tabclose",
    "command line row",
    "command line rows",
    "laststatus=3",
    "laststatus=2",
    "laststatus=0",
    "global winbar",
    "local winbar",
    "no winbar",
    "showtabline=0",
    "showtabline=2",
    ":resize 3",
    ":wincmd =",
    "<Cmd>wincmd =",
    "<C-o><C-w>=",
    "f<C-w>==",
    "g'<C-w>==",
    "g`<C-w>==",
    "A to 60",
    "5<C-w>>",
    "other to 1",
    "<C-w>x",
    "<C-w>K",
    "<C-w>H",
    "tree|",
    "tree toggled",
    "float opened",
    "race",
    "shrink",
    "grow",
    "stepped",
    "round trip",
    "round trip at 79",
];

/// The actions every layout takes with no zoom standing.
const UNZOOMED: &[&str] = &[
    "unzoomed round trip at 79",
    "unzoomed round trip at 81",
    "unzoomed round trip at 97",
    "unzoomed round trip at 98",
    "unzoomed round trip at 99",
    "unzoomed round trip at 119",
    "unzoomed round trip at 121",
    "unzoomed stepped round trip",
    "unzoomed hand|",
    "unzoomed tree|",
    "unzoomed tree| nudge",
    "unzoomed tree to 1",
    "unzoomed A to 1",
    "unzoomed A to 60",
    "unzoomed A to 150",
    "unzoomed 5<C-w>>",
    "unzoomed narrow round trips",
    "unzoomed shrink, then <C-w>=",
];

const TAB_ACTIONS: &[&str] = &[
    "tab round trip",
    "tab shrink",
    "unzoomed round trip on the other tab",
    "unzoomed shrink on the other tab",
    "unzoomed grow on the other tab",
    "unzoomed tab trip, then hand|",
    "unzoomed tab trip, then tree to 1",
    "unzoomed tab trip, then A to 150",
];

/// The tabpage trips a config sizing the windows holding their width runs:
/// its handler sizes the windows of the tabpage shown at the resize, so
/// the tree's tabpage comes back with its held windows at the widths the
/// handler last gave them there.
const HELD_TAB_TRIPS: &[&str] = &[
    "unzoomed round trip on the other tab",
    "unzoomed shrink on the other tab",
    "unzoomed grow on the other tab",
];

/// The actions that close and open the tree around a zoom, or take a
/// trip to a new tabpage that shows the tabline, beside the press.
const TREE_CYCLES: &[&str] = &[
    "tree toggled twice",
    "tree opened and pressed at once",
    "tree toggled over a tab trip",
    "tree closed, then pressed",
    "tab trip, then pressed",
];

/// The setups and the layouts [`TREE_CYCLES`] run on: each option nvim's
/// close and reopen of a window read (`equalalways`, `winwidth`,
/// `winheight`, the split sides, the tree's side, a config's own
/// `VimResized` handler), by each arrangement the tree's columns go to when
/// it closes.
const CYCLED_UNDER: &[&str] = &["s01", "s02", "s03", "s04", "s13", "s16", "s18", "s24"];
const CYCLED_SHAPES: &[&str] = &[
    "l02", "l05", "l06", "l07", "l08", "l12", "l13", "l16", "l17", "l24",
];

/// The surface toggles a setup with the agent panel open beside the tree
/// runs: both surfaces closed while zoomed, the tree first or the agent
/// panel first, and one opened again, from `A` and from `B`. A setup with
/// the agent panel closed runs [`AGENT_REPLACES`].
const AGENT_CYCLES: &[&str] = &[
    "both surfaces closed and the agent opened again",
    "both surfaces closed and the tree opened again",
    "both surfaces closed, the agent first, and the agent opened again",
    "both surfaces closed, the agent first, and the tree opened again",
    "both surfaces closed and the agent opened again from B",
    "both surfaces closed and the tree opened again from B",
];

/// The actions that enter another window, or open a float, while the zoom
/// stands and then act from there: an even-out or a split laid out as the
/// same keys with no zoom, and a close put back as the same close and
/// `<C-w>=` with no zoom, as a close of another window is.
const ENTERED: &[&str] = &[
    "enter, then =",
    "enter, then vsplit",
    "enter, then close",
    "enter, then split",
    "float, then vsplit",
];

/// The setups [`ENTERED`] runs under: the options nvim's entry of a window
/// reads (`equalalways`, `winwidth`, `winheight`, the tree's side) and
/// `[ui] fit_active`, which fits the window an action enters.
const ENTERED_UNDER: &[&str] = &["s01", "s02", "s03", "s04", "s14", "s16"];

/// The actions a setup with the tree resized by hand before the zoom runs.
const BY_HAND: &[&str] = &[
    "second",
    "third",
    "hand=",
    "2<C-w>=",
    "close",
    "close other",
    "vsplit",
    "split",
    "tree toggled",
    "shrink",
    "grow",
    "round trip",
];

/// The layouts a setup with the tree resized by hand before the zoom runs
/// on: the tree beside one buffer, beside a column, and beside a buffer over
/// a list.
const BY_HAND_SHAPES: &[&str] = &["l02", "l08", "l12"];

/// The tree closed while zoomed and the agent panel opened where it stood.
const AGENT_REPLACES: &str = "the tree closed and the agent opened";

/// The layouts a setup with the agent panel runs on.
const AGENT_SHAPES: &[&str] = &["l02", "l03", "l05", "l06", "l07", "l08", "l27"];

/// The layouts only a setup with the agent panel runs on: an uneven split
/// the surface toggles hand cells across.
const AGENT_ONLY_SHAPES: &[&str] = &["l27"];

/// The toggles of an [`AGENT_CYCLES`] action or of [`AGENT_REPLACES`].
fn agent_cycle(engine: &mut EngineSession, action: &str) {
    match action.split(" from ").next().unwrap() {
        "both surfaces closed and the agent opened again" => {
            invoke(engine, "tree", "toggle");
            invoke(engine, "ai", "close");
            invoke(engine, "ai", "open");
        }
        "both surfaces closed and the tree opened again" => {
            invoke(engine, "tree", "toggle");
            invoke(engine, "ai", "close");
            invoke(engine, "tree", "toggle");
        }
        "both surfaces closed, the agent first, and the agent opened again" => {
            invoke(engine, "ai", "close");
            invoke(engine, "tree", "toggle");
            invoke(engine, "ai", "open");
        }
        "both surfaces closed, the agent first, and the tree opened again" => {
            invoke(engine, "ai", "close");
            invoke(engine, "tree", "toggle");
            invoke(engine, "tree", "toggle");
        }
        AGENT_REPLACES => {
            invoke(engine, "tree", "toggle");
            invoke(engine, "ai", "open");
        }
        _ => unreachable!("{action}"),
    }
}

/// A trip to a new tabpage and back, which shows the tabline on a session
/// with one tabpage.
const TAB_TRIP: &str = ":tabnew<CR>:tabprevious<CR>";

/// One step of a narrowing action: a terminal resize to a width, keys
/// typed in view's session with the keys that do the same in nvim's (and
/// whether nvim's `<C-w>=` on the columns follows them there, as view's
/// spread follows a tabpage it shows again), or the press.
enum Narrow {
    To(u16),
    Rows(u16),
    Keys {
        view: &'static str,
        nvim: &'static str,
        even: bool,
    },
    Press,
}

impl fmt::Display for Narrow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Narrow::To(width) => write!(f, "{width}"),
            Narrow::Rows(rows) => write!(f, "{rows} rows"),
            Narrow::Keys { view, .. } => write!(f, "{}", view.chars().take(40).collect::<String>()),
            Narrow::Press => write!(f, "press"),
        }
    }
}

/// The sidebar, the first window, narrowed by hand.
const SIDE_NARROW: &str = ":call win_execute(win_getid(1), 'vertical resize 10')<CR>";
const SIDE_VSPLIT: &str = ":call win_execute(win_getid(1), 'vsplit')<CR>";
const SIDE_SPLIT: &str = ":call win_execute(win_getid(1), 'split')<CR>";
const SIDE_CLOSE: &str = ":call win_execute(win_getid(1), 'close')<CR>";

/// The steps a narrowing action takes in turn: terminal widths each resized
/// to from the one before, down a column or a few at a time or jumping
/// between roomy widths and ones too narrow for the cursor window's
/// `'winwidth'`, after the layout changed by hand, by a split, by a close,
/// by a tabpage trip or by a zoom.
fn narrowing(action: &str) -> Option<Vec<Narrow>> {
    use Narrow::{Press, To};
    let same = |keys: &'static str| Narrow::Keys {
        view: keys,
        nvim: keys,
        even: false,
    };
    if action == ROW_NARROWING {
        return Some(
            [24, 18, 14, 11, 9, 8, 7, 6, 5]
                .into_iter()
                .map(Narrow::Rows)
                .collect(),
        );
    }
    let (mut steps, short): (Vec<Narrow>, &[u16]) = match action {
        "unzoomed stepped narrowing" => (
            Vec::new(),
            &[
                120, 110, 100, 90, 80, 72, 68, 66, 65, 64, 63, 62, 60, 56, 50, 44, 36, 30, 27, 26,
                25, 24,
            ],
        ),
        "unzoomed jumping narrowing" => (Vec::new(), &[100, 60, 90, 50, 120, 25, 80, 24, 27, 22]),
        "unzoomed narrowing after the person's <C-w>=" => (
            vec![
                To(120),
                same(SIDE_NARROW),
                Narrow::Keys {
                    view: "<C-w>=",
                    nvim: EVEN_FROM_CURSOR,
                    even: false,
                },
            ],
            &[64, 63, 60, 59, 25, 24],
        ),
        "unzoomed narrowing after a hand resize" => {
            (vec![To(120), same(SIDE_NARROW)], &[64, 63, 60, 25, 24])
        }
        "unzoomed narrowing after a split by hand" => (
            vec![To(120), same(SIDE_NARROW), same(":vsplit<CR><C-w>p")],
            &[64, 63, 60, 25, 24],
        ),
        "unzoomed narrowing after a sidebar split" => {
            (vec![To(120), same(SIDE_VSPLIT)], &[60, 59, 25, 24])
        }
        "unzoomed narrowing after a split" => {
            (vec![To(120), same(":vsplit<CR>")], &[60, 59, 25, 24])
        }
        "unzoomed narrowing after a half closed" => (
            vec![To(120), same(SIDE_VSPLIT), To(100), same(SIDE_CLOSE)],
            &[60, 59, 25, 24],
        ),
        "unzoomed narrowing after a stack closed" => (
            vec![To(120), same(SIDE_SPLIT), To(100), same(SIDE_CLOSE)],
            &[60, 59, 25, 24],
        ),
        "unzoomed narrowing after a tab trip" => (
            vec![
                To(120),
                same(":tabnew<CR>"),
                To(100),
                Narrow::Keys {
                    view: ":tabprevious<CR>",
                    nvim: ":tabprevious<CR>",
                    even: true,
                },
            ],
            &[60, 59, 25, 24],
        ),
        "narrowing after a zoom" => (vec![To(120), Press], &[65, 64, 60, 25]),
        "narrowing after a hand resize and a zoom" => {
            (vec![To(120), same(SIDE_NARROW), Press], &[65, 64, 60, 25])
        }
        "unzoomed narrowing, cursor in the sidebar" => (
            vec![To(120), same(":1wincmd w<CR>")],
            &[100, 90, 64, 63, 60, 25, 24],
        ),
        _ => return None,
    };
    steps.extend(short.iter().map(|&width| To(width)));
    Some(steps)
}

/// The terminal stepped down in rows under a tree at the bottom, to rows
/// too few for every window to keep one.
const ROW_NARROWING: &str = "unzoomed stepped row narrowing";

/// The setups [`ROW_NARROWING`] runs under, on the [`BOTTOM_SHAPES`].
const ROWS_NARROWED_UNDER: &[&str] = &["s31"];

/// The narrowing actions, each run on the layouts under [`NARROWED_UNDER`].
const NARROWINGS: &[&str] = &[
    "unzoomed stepped narrowing",
    "unzoomed jumping narrowing",
    "unzoomed narrowing after the person's <C-w>=",
    "unzoomed narrowing after a hand resize",
    "unzoomed narrowing after a split by hand",
    "unzoomed narrowing after a sidebar split",
    "unzoomed narrowing after a split",
    "unzoomed narrowing after a half closed",
    "unzoomed narrowing after a stack closed",
    "unzoomed narrowing after a tab trip",
    "narrowing after a zoom",
    "narrowing after a hand resize and a zoom",
    "unzoomed narrowing, cursor in the sidebar",
];

/// The narrowing actions that leave the first window alone, for a layout
/// whose first window is the tree, which the others resize, split or
/// close.
const TREE_FIRST: &[&str] = &[
    "unzoomed stepped narrowing",
    "unzoomed jumping narrowing",
    "unzoomed narrowing after a split",
    "unzoomed narrowing after a tab trip",
    "narrowing after a zoom",
];

/// Whether any tiled window of the current tabpage runs past the screen's
/// last column, `1` or `0`.
const OVERRUNS: &str = "luaeval(\"(function() \
    for _, w in ipairs(vim.api.nvim_tabpage_list_wins(0)) do \
      local i = vim.fn.getwininfo(w)[1] \
      if vim.api.nvim_win_get_config(w).relative == '' \
        and i.wincol + i.width - 1 > vim.o.columns then \
        return 1 \
      end \
    end \
    return 0 \
  end)()\")";

/// Whether nvim draws a tiled window of the current tabpage past the
/// screen's last column.
fn drawn_past_the_edge(nvim: &mut EngineSession) -> bool {
    nvim.eval_str(OVERRUNS).unwrap() == "1"
}

/// Each window's columns once every frame of a row nvim lays out at no
/// columns is given one, taken from the widest frame of that row, as `id:width`
/// pairs. A column of windows is one frame, so its windows share one cell.
/// Under a `winminwidth` of 0 the widths stand as nvim lays them out.
const A_CELL_EACH: &str = "luaeval(\"(function() \
    local api, out = vim.api, {} \
    local function width(node) \
      if node[1] == 'leaf' then return out[node[2]] end \
      if node[1] == 'col' then return width(node[2][1]) end \
      local w = -1 \
      for _, kid in ipairs(node[2]) do w = w + width(kid) + 1 end \
      return w \
    end \
    local function shift(node, by) \
      if node[1] == 'leaf' then out[node[2]] = out[node[2]] + by \
      elseif node[1] == 'col' then \
        for _, kid in ipairs(node[2]) do shift(kid, by) end \
      else \
        local widest = node[2][1] \
        for _, kid in ipairs(node[2]) do \
          if width(kid) > width(widest) then widest = kid end \
        end \
        shift(widest, by) \
      end \
    end \
    local function walk(node) \
      if node[1] == 'leaf' then return end \
      if node[1] == 'row' then \
        for _, kid in ipairs(node[2]) do \
          if width(kid) == 0 then \
            local widest = node[2][1] \
            for _, other in ipairs(node[2]) do \
              if width(other) > width(widest) then widest = other end \
            end \
            shift(widest, -1) \
            shift(kid, 1) \
          end \
        end \
      end \
      for _, kid in ipairs(node[2]) do walk(kid) end \
    end \
    for _, w in ipairs(api.nvim_tabpage_list_wins(0)) do \
      out[w] = api.nvim_win_get_width(w) \
    end \
    if vim.o.winminwidth > 0 then walk(vim.fn.winlayout()) end \
    local o = {} \
    for w, n in pairs(out) do o[#o + 1] = w .. ':' .. n end \
    return table.concat(o, ' ') \
  end)()\")";

/// `layout`, the one `nvim` shows, with each frame nvim leaves at no column
/// given one ([`A_CELL_EACH`]), as view keeps every window a cell under a
/// `winminwidth` above 0.
fn a_cell_each(nvim: &mut EngineSession, mut layout: Layout) -> Layout {
    for pair in nvim.eval_str(A_CELL_EACH).unwrap().split_whitespace() {
        let (id, width) = pair.split_once(':').unwrap();
        let id: u64 = id.parse().unwrap();
        if let Some(window) = layout.windows.iter_mut().find(|w| w.id == id) {
            window.width = width.parse().unwrap();
        }
    }
    layout
}

/// The keys that set every window of the current tabpage to its width in
/// `layout`, twice over, as `winrestcmd()` does.
fn set_widths(layout: &Layout) -> String {
    let sets: Vec<String> = layout
        .windows
        .iter()
        .map(|window| {
            format!(
                "vim.api.nvim_win_set_width({}, {})",
                window.id, window.width
            )
        })
        .collect();
    format!(":lua for _ = 1, 2 do {} end<CR>", sets.join(" "))
}

/// The layouts a tree at the bottom runs the unzoomed actions on. The
/// zoomed actions squeeze the tree to one column, and a row of windows
/// sharing its cells over a tree at the bottom resizes as nvim alone
/// resizes it, which the width gradings do not read.
const BOTTOM_SHAPES: &[&str] = &["l01", "l06", "l07", "l08", "l12", "l17"];

/// The setups the narrowing actions run under: one for each `'winwidth'`
/// the setups carry, since the width the cursor's window takes decides
/// where the row runs short, `noequalalways`, and a `'winminwidth'` of 0,
/// where nvim lays a window out at no columns.
const NARROWED_UNDER: &[&str] = &["s01", "s02", "s03", "s23"];

/// Proportional relayouts a `VimResized` equalizer replaces with its own
/// `<C-w>=`.
const EQUALIZER_REPLACES: &[&str] = &[
    "unzoomed narrow round trips",
    "unzoomed narrow round trips, B narrowest",
    "unzoomed height move round trip",
    "unzoomed moved round trip",
    "unzoomed round trip on the other tab",
    "unzoomed shrink on the other tab",
    "unzoomed grow on the other tab",
    "unzoomed tab trip, then hand|",
    "unzoomed tab trip, then tree to 1",
    "unzoomed tab trip, then A to 150",
];

/// Why a cell has no reference to grade it by, if it has none.
fn pruned(setup: &Setup, shape: &Shape, action: &str) -> Option<&'static str> {
    match (setup.id, shape.id) {
        ("s04", "l12")
            if matches!(
                action,
                "hand="
                    | "2<C-w>="
                    | "close"
                    | "vsplit"
                    | ":wincmd ="
                    | "<Cmd>wincmd ="
                    | "<C-o><C-w>="
                    | "<C-w>x"
                    | "tree|"
                    | "unzoomed tree to 1"
                    | "unzoomed shrink, then <C-w>="
            ) =>
        {
            Some("'winheight' 999 over a list below never settles, bare nvim's own layout included")
        }
        ("s04", "l07") if action == "<C-w>x" => {
            Some("'winheight' 999 over a window holding its height never settles after <C-w>x")
        }
        _ => None,
    }
}

/// The actions `shape` takes under `setup`, the pruned ones left out.
fn actions(setup: &Setup, shape: &Shape) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = ZOOMED.iter().chain(UNZOOMED).copied().collect();
    if shape.row && !shape.wfw {
        out.extend(["unzoomed shrink", "unzoomed grow"]);
        if shape.beside >= 2 {
            out.extend([
                "unzoomed moved round trip",
                "unzoomed narrow round trips, B narrowest",
            ]);
        }
    }
    if shape.stacked {
        out.push("unzoomed height move round trip");
    }
    if shape.tabs {
        out.extend(TAB_ACTIONS);
    }
    if shape.float {
        out.push("float closed");
    }
    out.extend(shape.extra);
    if NARROWED_UNDER.contains(&setup.id) {
        out.extend(shape.narrowing);
    }
    if ROWS_NARROWED_UNDER.contains(&setup.id) && BOTTOM_SHAPES.contains(&shape.id) {
        out.push(ROW_NARROWING);
    }
    if CYCLED_UNDER.contains(&setup.id) && CYCLED_SHAPES.contains(&shape.id) {
        out.extend(TREE_CYCLES);
    }
    if ENTERED_UNDER.contains(&setup.id) {
        out.extend(ENTERED);
    }
    if setup.tree_by_hand.is_some() {
        out.retain(|action| BY_HAND.contains(action) && BY_HAND_SHAPES.contains(&shape.id));
    }
    if setup.equalizes {
        out.retain(|action| !EQUALIZER_REPLACES.contains(action));
    }
    if shape.held_sized_only && !setup.sizes_held {
        out.clear();
    }
    if shape.rows_only {
        out.retain(|action| ROW_TAKERS.contains(action));
    }
    if setup.evens_closes {
        out.retain(|action| *action == "tree toggled" || TREE_CYCLES.contains(action));
    }
    if shape.closes_only {
        out.retain(|action| *action == "tree closed, then pressed");
    }
    if shape.narrowings_only {
        out.retain(|action| shape.narrowing.contains(action));
    }
    if setup.agent.is_some() {
        out.clear();
        if AGENT_SHAPES.contains(&shape.id) && setup.agent_open {
            out.extend(
                AGENT_CYCLES
                    .iter()
                    .filter(|action| !action.ends_with(" from B") || shape.name.contains('B')),
            );
        } else if AGENT_SHAPES.contains(&shape.id) {
            out.extend([AGENT_REPLACES, "tree closed, then pressed"]);
        }
    } else if AGENT_ONLY_SHAPES.contains(&shape.id) {
        out.clear();
    }
    if setup.anchor == Anchor::Bottom {
        out.retain(|action| action.starts_with("unzoomed") && BOTTOM_SHAPES.contains(&shape.id));
        if shape.id == "l06" {
            out.push(COUNTED);
        }
    }
    if setup.sizes_held || setup.sizes_free {
        out.retain(|action| {
            shape.wfw
                && (action.starts_with("unzoomed round trip at ")
                    || setup.sizes_held && HELD_TAB_TRIPS.contains(action))
        });
        if shape.id == "l06" {
            out.push(COUNTED);
        }
    }
    out.retain(|action| pruned(setup, shape, action).is_none());
    out
}

/// The cells known to lay out other than nvim does, one per line: the
/// cause group, the setup, the layout, the action and the checks it fails
/// ([`reasons`]), tab separated. A full run fails on a listed cell that
/// passes or fails other checks, so the list only shrinks.
const KNOWN: &str = include_str!("window_zoom_matrix_known.tsv");

/// The checks the known list states `action` fails on `shape` under
/// `setup`, where it lists the cell.
fn known(setup: &Setup, shape: &Shape, action: &str) -> Option<&'static str> {
    KNOWN.lines().find_map(|line| {
        let mut fields = line.split('\t').skip(1);
        (fields.next() == Some(setup.id)
            && fields.next() == Some(shape.id)
            && fields.next() == Some(action))
        .then(|| fields.next().unwrap_or_default())
    })
}

/// One cell in this many is drawn by [`sample`]'s walk.
/// `VIEW_ZOOM_MATRIX=full` (`task zoom:matrix`) runs them all: the whole
/// population takes over an hour on twelve cores.
const DRAWN_ONE_IN: u64 = 600;

/// One setup in this many, by the hash of its id with an action, gives that
/// action a second cell in [`added`].
const SPREAD_ONE_IN: u64 = 16;

/// Cells gated by name, each the one cell of a grading the walk and
/// [`added`] draw none for: a split refused for want of room under a zoom
/// standing over a fitted window.
const PINNED: &[Gated] = &[("s02", "l06", "enter, then vsplit")];

/// One gated cell: a setup id, a layout id and an action.
type Gated = (&'static str, &'static str, &'static str);

/// Whether the gate runs `action` on `shape` under `setup`: the cells
/// [`sample`] draws.
fn gated(setup: &Setup, shape: &Shape, action: &str) -> bool {
    static SAMPLE: OnceLock<Vec<Gated>> = OnceLock::new();
    SAMPLE
        .get_or_init(|| sample(&SETUPS))
        .contains(&(setup.id, shape.id, action))
}

/// The cells of each of `setups` neither pruned nor known, setup by setup.
fn open_cells(setups: &[Setup]) -> Vec<Vec<Gated>> {
    setups
        .iter()
        .map(|s| {
            SHAPES
                .iter()
                .flat_map(|l| {
                    actions(s, l)
                        .into_iter()
                        .filter(move |a| known(s, l, a).is_none())
                        .map(move |a| (s.id, l.id, a))
                })
                .collect()
        })
        .collect()
}

/// The cells the gate runs from `setups`: those whose ids hash into one
/// bucket in [`DRAWN_ONE_IN`], the cells [`added`] gives and the
/// [`PINNED`] ones. A setup appended to `setups` adds its own cells and
/// moves none of the others'.
fn sample(setups: &[Setup]) -> Vec<Gated> {
    sample_in(setups, &open_cells(setups))
}

/// [`sample`] of `setups`, whose [`open_cells`] are `open`.
fn sample_in(setups: &[Setup], open: &[Vec<Gated>]) -> Vec<Gated> {
    let mut cells: Vec<Gated> = open
        .iter()
        .flatten()
        .filter(|c| drawn(c.0, c.1, c.2).is_multiple_of(DRAWN_ONE_IN))
        .copied()
        .collect();
    let pinned = PINNED
        .iter()
        .filter(|c| setups.iter().any(|s| s.id == c.0))
        .copied();
    for cell in added(open).into_iter().chain(pinned) {
        if !cells.contains(&cell) {
            cells.push(cell);
        }
    }
    cells
}

/// The FNV-1a hash of a cell's ids, the same on every build.
fn drawn(setup: &str, shape: &str, action: &str) -> u64 {
    [setup, shape, action]
        .iter()
        .fold(FNV_OFFSET, |hash, part| {
            fnv1a_extend(fnv1a_extend(hash, part.as_bytes()), &[0])
        })
}

/// The cell of `cells` with the lowest [`drawn`] hash.
fn lowest<'a>(cells: impl Iterator<Item = &'a Gated>) -> Option<Gated> {
    cells.min_by_key(|c| drawn(c.0, c.1, c.2)).copied()
}

/// Cells for each setup, each layout and each action of `open`
/// ([`open_cells`]), each the lowest [`drawn`] hash among the cells it is
/// taken from: one from each setup itself, one for each layout from the
/// first setup that runs it, and two for each action, from the first setup
/// that runs it and from the first whose hash with the action falls into
/// one bucket in [`SPREAD_ONE_IN`]. Each choice reads only the setups
/// before it, so a setup appended later moves none of them; and since the
/// first setup that runs an action holds a cell of it from the moment it
/// is the only one, the spread comes from the second cell.
fn added(open: &[Vec<Gated>]) -> Vec<Gated> {
    let mut cells = Vec::new();
    for setup in open {
        cells.extend(lowest(setup.iter()));
    }
    for l in &SHAPES {
        let first = open.iter().find(|s| s.iter().any(|c| c.1 == l.id));
        cells.extend(first.and_then(|s| lowest(s.iter().filter(|c| c.1 == l.id))));
    }
    let mut every: Vec<&str> = Vec::new();
    for cell in open.iter().flatten() {
        if !every.contains(&cell.2) {
            every.push(cell.2);
        }
    }
    for action in every {
        let runs = |s: &&Vec<Gated>| s.iter().any(|c| c.2 == action);
        let of = |s: &Vec<Gated>| lowest(s.iter().filter(|c| c.2 == action));
        cells.extend(open.iter().find(runs).and_then(of));
        let spread = open.iter().filter(runs).find(|s| {
            s.first()
                .is_some_and(|c| drawn(c.0, "", action).is_multiple_of(SPREAD_ONE_IN))
        });
        cells.extend(spread.and_then(of));
    }
    cells
}

fn run(setup_id: &str, shape_id: &str) {
    let setup = SETUPS.iter().find(|s| s.id == setup_id).unwrap();
    let shape = SHAPES.iter().find(|s| s.id == shape_id).unwrap();
    let full = std::env::var("VIEW_ZOOM_MATRIX").is_ok_and(|mode| mode == "full");
    let only: Option<Vec<String>> = std::env::var("AXES_ONLY")
        .ok()
        .filter(|_| full)
        .map(|list| list.split(';').map(str::to_string).collect());
    let chosen: Vec<&str> = actions(setup, shape)
        .into_iter()
        .filter(|action| full || gated(setup, shape, action))
        .filter(|action| {
            only.as_ref()
                .is_none_or(|only| only.iter().any(|a| a == action))
        })
        .collect();
    if chosen.is_empty() {
        // Most layouts draw no gated cell and some run no action at all, so
        // an empty choice here is ordinary; what has to hold is that the
        // run as a whole chooses cells. The answer reads the environment
        // alone and walks the whole population, so it is taken once.
        static UNCHOSEN: OnceLock<Vec<String>> = OnceLock::new();
        let unchosen = UNCHOSEN.get_or_init(|| unchosen_population(only.as_deref()));
        assert!(unchosen.is_empty(), "{}", unchosen.join("\n"));
        return;
    }
    if std::env::var_os(OWN_STEP).is_some() && std::env::var_os(REQUIRE).is_none() {
        eprintln!("skipped: {OWN_STEP} says a later step of this job runs these cells");
        return;
    }
    matrix_in(setup, shape, &chosen);
}

/// What leaves a run choosing fewer cells than it says it does: an
/// `AXES_ONLY` action no cell of the population takes, a [`PINNED`] cell
/// that is pruned, known or no cell at all, or a gate sample with no cell.
fn unchosen_population(only: Option<&[String]>) -> Vec<String> {
    let open: Vec<Gated> = open_cells(&SETUPS).into_iter().flatten().collect();
    let mut wrong = Vec::new();
    for action in only.unwrap_or_default() {
        let taken = SETUPS.iter().any(|s| {
            SHAPES
                .iter()
                .any(|l| actions(s, l).contains(&action.as_str()))
        });
        if !taken {
            wrong.push(format!("AXES_ONLY names {action:?}, which no cell takes"));
        }
    }
    for cell in PINNED {
        if !open.contains(cell) {
            wrong.push(format!("pinned {cell:?} is no open cell"));
        }
    }
    if sample(&SETUPS).is_empty() {
        wrong.push("the gate sample holds no cell".to_owned());
    }
    wrong
}

#[test]
fn the_gate_and_axes_only_choose_cells() {
    let unchosen = unchosen_population(Some(&["enter, then vsplit".to_owned()]));
    assert!(unchosen.is_empty(), "{}", unchosen.join("\n"));
    let typo = unchosen_population(Some(&["no such action".to_owned()]));
    assert_eq!(
        typo,
        ["AXES_ONLY names \"no such action\", which no cell takes"]
    );
}

/// Each setup appended in turn, from the first, adds its own cells to the
/// sample and moves none of the others'.
#[test]
fn a_setup_appended_moves_no_gated_cell_of_the_others() {
    let open = open_cells(&SETUPS);
    let mut moved = Vec::new();
    let mut before = sample_in(&SETUPS[..1], &open[..1]);
    for n in 2..=SETUPS.len() {
        let after = sample_in(&SETUPS[..n], &open[..n]);
        let last = SETUPS[n - 1].id;
        let kept: Vec<&Gated> = after.iter().filter(|c| c.0 != last).collect();
        moved.extend(
            before
                .iter()
                .filter(|c| !kept.contains(c))
                .chain(kept.iter().copied().filter(|c| !before.contains(c)))
                .map(|c| format!("appending {last} moved {c:?}")),
        );
        before = after;
    }
    assert!(moved.is_empty(), "{}", moved.join("\n"));
}

#[test]
fn every_known_cell_is_a_cell_of_the_population() {
    let mut seen = std::collections::HashSet::new();
    let stale: Vec<&str> = KNOWN
        .lines()
        .filter(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            let [group, setup, shape, action, failed] = fields[..] else {
                return true;
            };
            !group.starts_with('G')
                || failed.is_empty()
                || !seen.insert((setup, shape, action))
                || !SETUPS.iter().any(|s| {
                    s.id == setup
                        && SHAPES
                            .iter()
                            .any(|l| l.id == shape && actions(s, l).contains(&action))
                })
        })
        .collect();
    assert!(
        stale.is_empty(),
        "known lines naming no cell, no failed check, or a cell another line names:\n{}",
        stale.join("\n")
    );
}

/// A setup whose handler evens the windows out, in any of the spellings
/// nvim takes for it, says so: on a terminal resize with `equalizes`, on a
/// close with `evens_closes`. And a setup saying either carries such a
/// handler.
#[test]
fn every_setup_whose_handler_evens_says_so() {
    const SPELLINGS: &[&str] = &[
        "wincmd =",
        "wincmd('=')",
        "wincmd(\"=\")",
        "wincmd '='",
        "cmd = 'wincmd', args = { '=' }",
        "cmd = \"wincmd\", args = { \"=\" }",
        "<C-w>=",
        "<C-W>=",
        "normal! \\<C-w>=",
    ];
    for setup in &SETUPS {
        let evens = SPELLINGS
            .iter()
            .any(|spelling| setup.prefix.contains(spelling));
        assert_eq!(
            evens,
            setup.equalizes || setup.evens_closes,
            "{}: {}",
            setup.id,
            setup.name
        );
        assert!(!(setup.equalizes && setup.evens_closes), "{}", setup.id);
    }
}

#[test]
fn the_ids_number_the_tables_and_every_setup_layout_and_action_is_gated() {
    for (n, setup) in SETUPS.iter().enumerate() {
        assert_eq!(setup.id, format!("s{:02}", n + 1));
    }
    for (n, shape) in SHAPES.iter().enumerate() {
        assert_eq!(shape.id, format!("l{:02}", n + 1));
    }
    let mut ungated: Vec<&str> = Vec::new();
    for setup in &SETUPS {
        for shape in &SHAPES {
            for action in actions(setup, shape) {
                if !ungated.contains(&action) {
                    ungated.push(action);
                }
            }
        }
    }
    // an action whose every cell is known has none left to gate
    ungated.retain(|action| {
        let cells = || {
            SETUPS.iter().flat_map(|s| {
                SHAPES
                    .iter()
                    .filter(move |l| actions(s, l).contains(action))
                    .map(move |l| (s, l))
            })
        };
        cells().any(|(s, l)| known(s, l, action).is_none())
            && !cells().any(|(s, l)| gated(s, l, action))
    });
    assert!(
        ungated.is_empty(),
        "actions the gate never runs: {ungated:?}"
    );
    let reached = |setup: &Setup, shape: &Shape| {
        actions(setup, shape)
            .iter()
            .any(|action| gated(setup, shape, action))
    };
    let setups: Vec<&str> = SETUPS
        .iter()
        .filter(|s| !SHAPES.iter().any(|l| reached(s, l)))
        .map(|s| s.id)
        .collect();
    let shapes: Vec<&str> = SHAPES
        .iter()
        .filter(|l| !SETUPS.iter().any(|s| reached(s, l)))
        .map(|l| l.id)
        .collect();
    assert!(setups.is_empty(), "setups the gate never runs: {setups:?}");
    assert!(shapes.is_empty(), "layouts the gate never runs: {shapes:?}");
    let open = open_cells(&SETUPS);
    let stale: Vec<&Gated> = PINNED
        .iter()
        .filter(|c| !open.iter().flatten().any(|o| o == *c))
        .collect();
    assert!(
        stale.is_empty(),
        "pinned cells the gate cannot run: {stale:?}"
    );
}

#[test]
fn a_run_fails_on_an_unlisted_failure_a_listed_pass_and_a_listed_cell_failing_otherwise() {
    assert_eq!(verdict("", None), ("ok", false));
    assert_eq!(verdict("a", Some("a")), ("KNOWN", false));
    assert_eq!(verdict("a; b", Some("a")), ("CHANGED", true));
    assert_eq!(verdict("a", None), ("FAIL", true));
    assert_eq!(verdict("", Some("a")), ("FIXED", true));
    let quoted = |what: &str| format!("{what}: ch=1 1000:T30x28 1001:60x28 z=0 v=1001");
    assert_eq!(
        reasons(&[quoted("b"), "a\nmore".into(), quoted("b")]),
        "a; b: <layout>"
    );
}

/// The give each grading allows, at its edge: [`same_windows`] none and
/// the zoom aside, [`scaled_to`] two cells, [`spread`] one column.
#[test]
fn the_gradings_give_what_they_state_and_no_more() {
    let layout = |widths: &[u16]| Layout {
        cmdheight: 1,
        windows: (1000_u64..)
            .zip(widths)
            .map(|(id, &width)| Window {
                id,
                kind: if id == 1000 { 'T' } else { ' ' },
                width,
                height: 28,
            })
            .collect(),
        zoom: 0,
        record: 0,
    };
    let base = layout(&[30, 60, 60]);
    let zoomed = Layout {
        zoom: 1001,
        ..base.clone()
    };
    assert!(same_windows(&zoomed, &base));
    assert!(!same_windows(&layout(&[30, 61, 59]), &base));
    assert!(!same_windows(&layout(&[31, 60, 59]), &base));
    let (columns, rows) = (f64::from(COLS), f64::from(ROWS));
    assert!(scaled_to(&base, &layout(&[30, 62, 58]), columns, rows));
    assert!(!scaled_to(&base, &layout(&[30, 63, 57]), columns, rows));
    assert!(spread(&base, &layout(&[30, 91, 89])));
    assert!(!spread(&base, &layout(&[30, 92, 88])));
}

/// The press after a move is graded against the layout the person's own
/// `<C-w>=` gives from the cursor's window, under the person's
/// `'winwidth'`: on a layout `<C-w>=` already evened, that is the layout
/// itself, the window the cursor stands in holding the leftover cell.
#[test]
fn the_move_reference_evens_as_the_persons_own_c_w_equals() {
    let shape = SHAPES.iter().find(|s| s.id == "l04").unwrap();
    for id in ["s01", "s03"] {
        let setup = SETUPS.iter().find(|s| s.id == id).unwrap();
        let mut engine = session_in(setup, &(shape.build)());
        let before = read(&mut engine);
        let evened = evened_as_the_person(&mut engine);
        let mut own = session_in(setup, &(shape.build)());
        keys(&mut own, "<C-w>=");
        let own = read(&mut own);
        assert!(evened == own, "{id}: {evened}, the person's own {own}");
        assert!(evened == before, "{id}: {evened}, before {before}");
    }
}

/// A terminal resize no spread follows, on the rows beside a tree at the
/// side, with the tree closed or with the tree on a hidden tabpage, leaves
/// no resize record for the bridge's wraps to watch, and nor does a resize
/// a spread follows, a tabpage entered after a resize or one closed before
/// its resize settled.
#[test]
fn a_resize_no_spread_follows_leaves_no_record_standing() {
    const STANDING: &str = "luaeval('vim.tbl_count(_G.view_resize or {})')";
    let setup = SETUPS.iter().find(|s| s.id == "s01").unwrap();
    let shape = SHAPES.iter().find(|s| s.id == "l13").unwrap();
    let mut engine = session_in(setup, &(shape.build)());
    let mut standing = Vec::new();
    let mut note = |engine: &mut EngineSession, step: &str| {
        standing.push(format!("{step}: {}", engine.eval_str(STANDING).unwrap()));
    };
    resize_to(&mut engine, COLS, 20);
    note(&mut engine, "rows");
    resize_to(&mut engine, 120, 20);
    note(&mut engine, "columns, the tree open");
    keys(&mut engine, ":tabnext<CR>");
    note(&mut engine, "the other tabpage");
    keys(&mut engine, ":tabprevious<CR>");
    note(&mut engine, "back");
    keys(&mut engine, ":tabnext<CR>");
    resize_to(&mut engine, 140, 20);
    note(&mut engine, "columns, the tree on the hidden tabpage");
    keys(&mut engine, ":tabprevious<CR>");
    note(&mut engine, "the tree's tabpage again");
    let tree = read(&mut engine).tree().width;
    invoke(&mut engine, "tree", "toggle");
    resize_to(&mut engine, COLS, ROWS);
    note(&mut engine, "columns, the tree closed");
    keys(&mut engine, ":tabnew<CR>:vsplit<CR>");
    engine
        .feed(Msg::Resized {
            width: 130,
            height: ROWS,
        })
        .unwrap();
    engine.arm_and_input(":tabclose<CR>").unwrap();
    settle(&mut engine, "a resize, then the tabpage closed at once");
    note(&mut engine, "a tabpage closed before its resize settled");
    assert_eq!(
        standing.join(", "),
        "rows: 0, columns, the tree open: 0, the other tabpage: 0, back: 0, \
         columns, the tree on the hidden tabpage: 0, the tree's tabpage again: 0, \
         columns, the tree closed: 0, a tabpage closed before its resize settled: 0"
    );
    assert_eq!(tree, 41, "the tree reshared on its tabpage at 140 columns");
}

/// A rows resize and then a columns resize fed with no settle between them
/// lay the windows out as the same two resizes each settled before the
/// next: the first resize's record is dropped by its own report and never
/// by the second's.
#[test]
fn a_columns_resize_fed_before_a_rows_resize_settled_lays_out_as_each_settled() {
    let setup = SETUPS.iter().find(|s| s.id == "s01").unwrap();
    let shape = SHAPES.iter().find(|s| s.id == "l05").unwrap();
    let settled = {
        let mut engine = session_in(setup, &(shape.build)());
        resize_to(&mut engine, COLS, 20);
        resize_to(&mut engine, 120, 20);
        read(&mut engine)
    };
    let quick = {
        let mut engine = session_in(setup, &(shape.build)());
        engine
            .feed(Msg::Resized {
                width: COLS,
                height: 20,
            })
            .unwrap();
        engine
            .feed(Msg::Resized {
                width: 120,
                height: 20,
            })
            .unwrap();
        settle(&mut engine, "rows then columns at once");
        read(&mut engine)
    };
    assert!(settled == quick, "settled {settled}, at once {quick}");
}

/// The window holding its width that nvim's `<C-w>=` gives no column at
/// 22 columns, the rest of its row, stands inside the screen, so the
/// narrowing grades the layout it stands in.
#[test]
fn a_window_at_no_column_inside_the_screen_is_not_drawn_past_its_edge() {
    let setup = SETUPS.iter().find(|s| s.id == "s01").unwrap();
    let shape = SHAPES.iter().find(|s| s.id == "l06").unwrap();
    let mut nvim = session_in(setup, &(shape.build)());
    keys(&mut nvim, NOTE_HELD);
    resize_to(&mut nvim, 22, 26);
    keys(&mut nvim, &even_holding_share(2));
    let layout = read(&mut nvim);
    assert!(
        layout.windows.iter().any(|w| w.width == 0),
        "no window at no column: {layout}"
    );
    assert!(!drawn_past_the_edge(&mut nvim), "{layout}");
}

/// A column of two windows nvim's `<C-w>=` gives no column at 22 columns,
/// after 120 and 27, is one frame, so view's one cell for it is the cell its windows share.
#[test]
fn a_column_at_no_column_takes_one_cell_for_its_windows() {
    let setup = SETUPS.iter().find(|s| s.id == "s01").unwrap();
    let shape = SHAPES.iter().find(|s| s.id == "l17").unwrap();
    let mut nvim = session_in(setup, &(shape.build)());
    keys(&mut nvim, NOTE_HELD);
    for (width, share) in [(120, 35), (27, 2), (22, 2)] {
        resize_to(&mut nvim, width, 26);
        keys(&mut nvim, &even_columns_holding_share(share));
    }
    let layout = read(&mut nvim);
    let widths = |layout: &Layout| -> Vec<u16> { layout.windows.iter().map(|w| w.width).collect() };
    assert_eq!(widths(&layout), [2, 16, 0, 0], "{layout}");
    assert_eq!(widths(&a_cell_each(&mut nvim, layout)), [2, 15, 1, 1]);
}

/// One test per setup and layout, named `sNN::lMM`, so the cells of one
/// setup run with `cargo test --test window_zoom_matrix_live -- s04::`.
macro_rules! setup_tests {
    ($($setup:ident),*) => {$(
        mod $setup {
            fn run(shape: &str) {
                super::run(stringify!($setup), shape);
            }
            #[test] fn l01() { run("l01") }
            #[test] fn l02() { run("l02") }
            #[test] fn l03() { run("l03") }
            #[test] fn l04() { run("l04") }
            #[test] fn l05() { run("l05") }
            #[test] fn l06() { run("l06") }
            #[test] fn l07() { run("l07") }
            #[test] fn l08() { run("l08") }
            #[test] fn l09() { run("l09") }
            #[test] fn l10() { run("l10") }
            #[test] fn l11() { run("l11") }
            #[test] fn l12() { run("l12") }
            #[test] fn l13() { run("l13") }
            #[test] fn l14() { run("l14") }
            #[test] fn l15() { run("l15") }
            #[test] fn l16() { run("l16") }
            #[test] fn l17() { run("l17") }
            #[test] fn l18() { run("l18") }
            #[test] fn l19() { run("l19") }
            #[test] fn l20() { run("l20") }
            #[test] fn l21() { run("l21") }
            #[test] fn l22() { run("l22") }
            #[test] fn l23() { run("l23") }
            #[test] fn l24() { run("l24") }
            #[test] fn l25() { run("l25") }
            #[test] fn l26() { run("l26") }
            #[test] fn l27() { run("l27") }
        }
    )*};
}

setup_tests!(
    s01, s02, s03, s04, s05, s06, s07, s08, s09, s10, s11, s12, s13, s14, s15, s16, s17, s18, s19,
    s20, s21, s22, s23, s24, s25, s26, s27, s28, s29, s30, s31, s32, s33, s34, s35, s36, s37, s38,
    s39
);
