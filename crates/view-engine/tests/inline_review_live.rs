//! Live-nvim proof of the inline review's presentation: the two chunks
//! `EngineHandle::review_show` and `EngineHandle::review_clear` run, read
//! back out of a real editor.
//!
//! This is the half no unit test can reach. A unit test can pin what
//! crosses the wire; only nvim can answer whether an extmark landed on the
//! rows the payload named, whether the keys it set are reachable from the
//! buffer, whether the decoration left the text alone -- which is the
//! nvim-owns-the-text claim, stated as an assertion -- and whether a mark
//! naming a row the user has since deleted throws instead of drawing.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::mpsc::{Receiver, SyncSender};
use std::time::Duration;

use view_core::msg::{BufferHandle, HunkMark, LegendFit, Msg, ReviewOpenTarget};
use view_core::native::ai_panel::DiffReviewState;
use view_core::native::diff::hunk;
use view_core::native::mappings::review_keys;
use view_engine::process::{Engine, EngineConfig};

/// How long a notification produced by a fed key is waited for: two live
/// round trips (the key reaching nvim, the notification coming back),
/// widened for the load the run started under, because a cold nvim on a
/// loaded box is the slow part.
fn arrival() -> Duration {
    common::rpc_deadline_for(2)
}

const LINES: [&str; 7] = ["one", "two", "three", "four", "five", "six", "seven"];

/// A live nvim with a UI attached and its pump wired, so a key pressed in
/// the reviewed buffer is observable as the `Msg` the runtime loop sees.
///
/// The attach is not decoration: window layout, cursor placement and
/// `feedkeys` all need an nvim that has finished starting, which an
/// `--embed` connection does only once a UI arrives.
struct Session {
    engine: Engine,
    rx: Receiver<Msg>,
}

fn start() -> Session {
    let mut engine = Engine::spawn(EngineConfig::isolated()).expect("spawn engine");
    let (tx, rx): (SyncSender<Msg>, Receiver<Msg>) = std::sync::mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .expect("attach ui");
    Session { engine, rx }
}

impl Session {
    fn lua(&self, chunk: &str, args: Vec<rmpv::Value>) -> rmpv::Value {
        self.engine
            .handle
            .request(
                "nvim_exec_lua",
                vec![rmpv::Value::from(chunk), rmpv::Value::Array(args)],
            )
            .expect("lua chunk")
    }

    fn strings(&self, chunk: &str, args: Vec<rmpv::Value>) -> Vec<String> {
        self.lua(chunk, args)
            .as_array()
            .expect("a list")
            .iter()
            .map(|v| v.as_str().expect("a string").to_owned())
            .collect()
    }

    /// A scratch buffer holding [`LINES`], shown in the current window.
    fn buffer(&self) -> BufferHandle {
        let handle = self
            .lua(
                "local buf = vim.api.nvim_create_buf(true, false)\n\
                 vim.api.nvim_buf_set_lines(buf, 0, -1, false, ...)\n\
                 return buf",
                vec![rmpv::Value::Array(
                    LINES.iter().map(|l| rmpv::Value::from(*l)).collect(),
                )],
            )
            .as_u64()
            .expect("a buffer handle");
        BufferHandle(handle)
    }

    fn show_in_current_window(&self, buf: BufferHandle) {
        self.lua(
            "vim.api.nvim_win_set_buf(0, ...)",
            vec![rmpv::Value::from(buf.0)],
        );
    }

    fn text(&self, buf: BufferHandle) -> String {
        self.lua(
            "return table.concat(vim.api.nvim_buf_get_lines(..., 0, -1, false), '\\n')",
            vec![rmpv::Value::from(buf.0)],
        )
        .as_str()
        .expect("buffer text")
        .to_owned()
    }

    /// Every extmark view's own namespaces hold that draws anything, the
    /// review's own first and then each window's legend fit, ordered by
    /// row, one string per mark:
    /// `row:end_row:line_hl_group:sign_text:above:virt|lines`.
    fn decoration(&self, buf: BufferHandle) -> Vec<String> {
        self.strings(
            "local buf = ...
local marks = {}
local spaces = { vim.api.nvim_create_namespace('view_review') }
local names = {}
for name, id in pairs(vim.api.nvim_get_namespaces()) do
  if name:find('view_review_fit_', 1, true) == 1 then
    names[#names + 1] = name
  end
end
table.sort(names)
for _, name in ipairs(names) do
  spaces[#spaces + 1] = vim.api.nvim_get_namespaces()[name]
end
for _, ns in ipairs(spaces) do
  for _, m in ipairs(vim.api.nvim_buf_get_extmarks(buf, ns, 0, -1,
    { details = true })) do
    local d = m[4]
    if d.virt_lines or d.line_hl_group or d.sign_text then
      marks[#marks + 1] = m
    end
  end
end
for i, m in ipairs(marks) do
  m.order = i
end
table.sort(marks, function(a, b)
  if a[2] ~= b[2] then
    return a[2] < b[2]
  end
  return a.order < b.order
end)
local out = {}
for _, m in ipairs(marks) do
  local d = m[4]
  local virt = {}
  for _, line in ipairs(d.virt_lines or {}) do
    local text = ''
    for _, chunk in ipairs(line) do
      text = text .. chunk[1] .. '/' .. tostring(chunk[2])
    end
    virt[#virt + 1] = text
  end
  out[#out + 1] = string.format('%d:%s:%s:%s:%s:%s', m[2], tostring(d.end_row),
    tostring(d.line_hl_group), tostring(d.sign_text),
    tostring(d.virt_lines_above),
    table.concat(virt, '|'))
end
return out",
            vec![rmpv::Value::from(buf.0)],
        )
    }

    /// Every normal-mode mapping local to `buf`, as `lhs -> rhs`.
    fn buffer_keys(&self, buf: BufferHandle) -> Vec<String> {
        self.strings(
            "local out = {}
for _, m in ipairs(vim.api.nvim_buf_get_keymap(..., 'n')) do
  out[#out + 1] = m.lhs .. ' -> ' .. (m.rhs or '')
end
return out",
            vec![rmpv::Value::from(buf.0)],
        )
    }

    /// Types `notation` and waits for nvim to have consumed it: the eval is
    /// the barrier, since a deferred request is answered only once the fed
    /// keys have run and anything they notified is already on the wire.
    fn press(&self, notation: &str) {
        self.engine.handle.feed_keys(notation).unwrap();
        self.engine.handle.eval_str("1").unwrap();
    }

    /// Forces every notify issued before this point to have been processed:
    /// nvim handles one channel's messages in order, so a request that has
    /// answered is a notify that has run.
    fn barrier(&self) {
        self.engine.handle.eval_str("1").unwrap();
    }

    fn show(&self, buf: BufferHandle, marks: &[HunkMark], cursor_row: u32, focus: bool) {
        self.engine
            .handle
            .review_show(
                buf,
                marks,
                cursor_row,
                focus,
                ReviewOpenTarget::Current,
                &view_core::native::mappings::default_review_lhs(),
            )
            .unwrap();
        self.barrier();
    }
}

/// A replacement of one row, carrying the header rows the current hunk
/// draws.
fn replacement(row: u32, added: &[&str], header: &[&str]) -> HunkMark {
    HunkMark {
        row,
        end_row: row + 1,
        anchor: row,
        added: added.iter().map(|l| (*l).to_string()).collect(),
        stale: false,
        current: !header.is_empty(),
        header: if header.is_empty() {
            Vec::new()
        } else {
            vec![LegendFit {
                width: 0,
                rows: header.iter().map(|l| (*l).to_string()).collect(),
            }]
        },
    }
}

/// The marks the review view-core builds draws for a proposal replacing
/// row 1 (`two`) with `TWO`, bound to `buf`: the header carries every fit
/// of the key legend, widest first.
fn reviewed(buf: BufferHandle) -> Vec<HunkMark> {
    let old = LINES.join("\n") + "\n";
    let new = old.replacen("two", "TWO", 1);
    let mut review =
        DiffReviewState::new(1, "/tmp/legend.txt".into(), 3, hunk::diff(Some(&old), &new));
    let rows = review.proposed_rows();
    let _attach = review.bind(3, Some(buf), 1, &rows);
    review.marks()
}

impl Session {
    /// Window `win`'s text area in cells, `0` for the current window: its
    /// width less the sign, number and fold columns nvim draws virtual
    /// lines past.
    fn text_cells_in(&self, win: u64) -> usize {
        let cells = self
            .lua(
                "local win = ...
if win == 0 then
  win = vim.api.nvim_get_current_win()
end
local info = vim.fn.getwininfo(win)[1]
return info.width - info.textoff",
                vec![rmpv::Value::from(win)],
            )
            .as_u64()
            .expect("a width");
        usize::try_from(cells).expect("a width fits")
    }

    /// The header rows as the current window's screen shows them, read
    /// cell by cell across its text area and trimmed at the end: what a
    /// person reads, whatever the extmark stores. The header hangs under
    /// buffer row 2, so it starts on the window's third screen row and ends
    /// above the proposed line.
    fn header_on_screen(&self) -> Vec<String> {
        self.header_in(0)
    }

    /// [`Self::header_on_screen`] for window `win`, `0` for the current one.
    fn header_in(&self, win: u64) -> Vec<String> {
        self.rows_in(win, 6)
            .into_iter()
            .take_while(|row| !row.starts_with('+'))
            .collect()
    }

    /// `rows` screen rows of the current window from its third, read the
    /// way [`Self::header_on_screen`] reads them.
    fn rows_on_screen(&self, rows: u32) -> Vec<String> {
        self.rows_in(0, rows)
    }

    /// [`Self::rows_on_screen`] for window `win`, `0` for the current one.
    fn rows_in(&self, win: u64, rows: u32) -> Vec<String> {
        self.strings(
            "vim.cmd('redraw')
local win, rows = ...
if win == 0 then
  win = vim.api.nvim_get_current_win()
end
local info = vim.fn.getwininfo(win)[1]
local top, left = info.winrow, info.wincol + info.textoff
local out = {}
for row = top + 2, top + 1 + rows do
  local text = ''
  for col = left, info.wincol + info.width - 1 do
    text = text .. vim.fn.screenstring(row, col)
  end
  out[#out + 1] = (text:gsub('%s+$', ''))
end
return out",
            vec![rmpv::Value::from(win), rmpv::Value::from(rows)],
        )
    }

    /// The current window's handle.
    fn window(&self) -> u64 {
        self.lua("return vim.api.nvim_get_current_win()", vec![])
            .as_u64()
            .expect("a window")
    }
}

/// The decision keys the first header row offers, in the order a narrow
/// window drops them, last first.
const DECIDE: [&str; 3] = [
    "<leader>ha accept",
    "<leader>hx reject",
    "<leader>hA accept all",
];

/// The moving keys and the way out the second row offers, the way out last.
const NAV: [&str; 3] = ["]c next", "[c prev", "<leader>hq leave"];

/// What a person reads on the header at the current window's width:
/// [`assert_header_fits_in`] for the current window.
fn assert_header_fits(s: &Session, at: &str) -> Vec<String> {
    assert_header_fits_in(s, 0, at)
}

/// What a person reads on the header in window `win`: the position leading
/// the first row; a leading run of whole decision keys beside it or on the
/// row under it, accept among them wherever a row can hold it; a leading
/// run of whole moving keys and always the way out on the last row, or the
/// way out's key over its word; and no row wider than the text area.
fn assert_header_fits_in(s: &Session, win: u64, at: &str) -> Vec<String> {
    let cells = s.text_cells_in(win);
    let rows = s.header_in(win);
    assert!((2..=5).contains(&rows.len()), "{at}: {rows:?}");
    let beside = rows[0]
        .strip_prefix("hunk 1/1")
        .unwrap_or_else(|| panic!("{at}: the position leads the first row: {rows:?}"))
        .trim_start_matches(" -- ");
    let split = rows[rows.len() - 2..] == ["<leader>hq", "leave"];
    let middle = &rows[1..rows.len() - if split { 2 } else { 1 }];
    let shown = match middle {
        [] => beside.to_owned(),
        [row] if beside.is_empty() => row.clone(),
        [key, word] if beside.is_empty() => format!("{key} {word}"),
        _ => panic!("{at}: {rows:?}"),
    };
    let keys: Vec<&str> = shown
        .split("  ")
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            DECIDE
                .iter()
                .copied()
                .find(|key| *key == entry)
                .unwrap_or("?")
        })
        .collect();
    assert_eq!(
        keys,
        DECIDE[..keys.len()],
        "{at} ({cells} cells): the decision keys are whole and in order: {rows:?}"
    );
    assert!(
        cells < "<leader>ha".len() || keys.first() == Some(&DECIDE[0]),
        "{at} ({cells} cells): a row can hold accept: {rows:?}"
    );
    if !split {
        let last = rows.last().expect("a last row");
        let nav: Vec<&str> = last.split("  ").collect();
        let (way_out, rest) = nav.split_last().expect("a last row");
        assert_eq!(
            *way_out, "<leader>hq leave",
            "{at}: the way out stays: {rows:?}"
        );
        assert_eq!(
            rest,
            &NAV[..rest.len()],
            "{at}: the moving keys are whole: {rows:?}"
        );
    }
    for row in &rows {
        assert!(
            row.chars().count() <= cells,
            "{at}: {row:?} is wider than the {cells}-cell text area"
        );
    }
    rows
}

/// The whole presentation, read back out of nvim: the replaced row carries
/// the removal highlight, the proposal hangs off it as virtual lines in the
/// review's own add group, and the header sits above them on the current
/// hunk only.
#[test]
fn a_shown_review_decorates_the_rows_it_replaces_and_nothing_else() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);

    s.show(
        buf,
        &[
            replacement(
                1,
                &["TWO"],
                &["hunk 1/2 -- <leader>ha accept", "]c next  <leader>hq leave"],
            ),
            replacement(5, &["SIX"], &[]),
        ],
        1,
        false,
    );

    let marks = s.decoration(buf);
    assert_eq!(
        marks.len(),
        4,
        "two hunks, a highlight and a body each: {marks:?}"
    );
    assert_eq!(
        marks[0], "1:1:ViewReviewRemoved:nil:nil:",
        "the replaced row is highlighted where it really is: {marks:?}"
    );
    assert_eq!(
        marks[1],
        "1:nil:nil:\u{25b6} :false:hunk 1/2 -- <leader>ha \
         accept/ViewReviewHeader|]c next  <leader>hq \
         leave/ViewReviewHeader|+TWO/ViewReviewAdded",
        "the current hunk carries every header row, the sign, and the proposed line: {marks:?}"
    );
    assert_eq!(marks[2], "5:5:ViewReviewRemoved:nil:nil:");
    assert_eq!(
        marks[3], "5:nil:nil:nil:false:+SIX/ViewReviewAdded",
        "every other hunk shows its lines and no header: {marks:?}"
    );
}

/// What the user sees, not what the extmark stores: a hunk's `old_range`
/// is half-open and nvim's `end_row` is inclusive, so a range that reads
/// correct in the mark can still paint the untouched row below the hunk as
/// deleted. Only a rendered cell answers that, and this is the surface
/// that *is* the feature.
#[test]
fn the_deletion_highlight_stops_at_the_last_row_the_hunk_replaces() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);

    // screen rows, not buffer rows: the header and the proposed line are
    // drawn between the replaced row and the row that follows it
    let attrs = s.strings(
        "vim.cmd('redraw')
local out = {}
for row = 1, 5 do
  out[#out + 1] = tostring(vim.fn.screenattr(row, 3))
end
return out",
        vec![],
    );

    assert_ne!(
        attrs[1], attrs[0],
        "the row the hunk replaces is painted: {attrs:?}"
    );
    assert_eq!(
        attrs[4], attrs[0],
        "the row below the hunk is not the proposal's to paint: {attrs:?}"
    );
}

/// Both chunks answer for a buffer that is gone -- a show racing a
/// `:bwipeout`, a clear after one -- rather than raising inside nvim,
/// which is what each chunk's validity guard is for. The raise itself is
/// unobservable from inside the editor (a notification's error reaches
/// nvim's log, not `:messages`, not `v:errmsg`, and not this connection),
/// so what is asserted here is the observable half: the session carries on,
/// and the next review still lands.
#[test]
fn a_wiped_buffer_is_neither_drawn_nor_an_error() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(s.buffer());
    s.lua(
        "vim.api.nvim_buf_delete(..., { force = true })",
        vec![rmpv::Value::from(buf.0)],
    );

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, true);
    s.engine
        .handle
        .review_clear(buf, &view_core::native::mappings::default_review_lhs())
        .unwrap();
    s.barrier();

    let live = s.buffer();
    s.show_in_current_window(live);
    s.show(live, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);
    assert_eq!(
        s.decoration(live).len(),
        2,
        "the review after the wiped one lands, so neither call left the session disturbed"
    );
    assert_eq!(s.buffer_keys(live).len(), review_keys().len());
}

/// A pure insertion replaces no row, so it highlights nothing and draws
/// its lines above the row it is inserted before.
#[test]
fn a_pure_insertion_draws_above_the_row_and_highlights_nothing() {
    let s = start();
    let buf = s.buffer();

    s.show(
        buf,
        &[HunkMark {
            row: 3,
            end_row: 3,
            anchor: 3,
            added: vec!["inserted".to_string()],
            stale: false,
            current: false,
            header: Vec::new(),
        }],
        3,
        false,
    );

    assert_eq!(
        s.decoration(buf),
        vec!["3:nil:nil:nil:true:+inserted/ViewReviewAdded"]
    );
}

/// A hunk the buffer has moved under is drawn in the stale group rather
/// than the removed one: the rows are still the hunk's, but what they hold
/// is no longer what the proposal was computed against.
#[test]
fn a_stale_hunk_is_drawn_in_the_stale_group() {
    let s = start();
    let buf = s.buffer();

    let mut mark = replacement(1, &["TWO"], &[]);
    mark.stale = true;
    s.show(buf, &[mark], 1, false);

    assert!(
        s.decoration(buf)[0].contains("ViewReviewStale"),
        "{:?}",
        s.decoration(buf)
    );
}

/// The nvim-owns-the-text rule, as an assertion: the whole decoration is
/// presentation, and a review that has drawn every hunk has written no
/// byte of the buffer -- nor left it modified for the user to save.
#[test]
fn decorating_a_buffer_changes_neither_its_text_nor_its_modified_flag() {
    let s = start();
    let buf = s.buffer();
    let state = |s: &Session| {
        (
            s.text(buf),
            s.lua(
                "local buf = ...\n\
                 return { vim.api.nvim_buf_get_changedtick(buf),\n\
                 vim.bo[buf].modified }",
                vec![rmpv::Value::from(buf.0)],
            ),
        )
    };
    let before = state(&s);

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, true);

    assert_eq!(
        state(&s),
        before,
        "an extmark is not an edit: neither the text, nor b:changedtick, nor \
         the modified flag the user would be asked to save may move"
    );
}

/// The one-authority claim: an extmark shifts with the user's own edit
/// natively, which is why `rebase` stays the only thing tracking where a
/// hunk is and the decoration is never re-issued for an edit elsewhere.
#[test]
fn an_edit_above_a_hunk_carries_its_decoration_down_with_it() {
    let s = start();
    let buf = s.buffer();
    s.show(buf, &[replacement(4, &["FIVE"], &[])], 4, false);

    s.lua(
        "vim.api.nvim_buf_set_lines(..., 0, 0, false, { 'inserted', 'inserted' })",
        vec![rmpv::Value::from(buf.0)],
    );

    let marks = s.decoration(buf);
    assert!(
        marks[0].starts_with("6:6:"),
        "two rows inserted above must move the mark by two: {marks:?}"
    );
}

/// A row the payload names can already be past the end of the buffer by
/// the time the notify arrives. `strict = false` is what keeps that from
/// throwing -- and a throw would abandon the rest of the chunk, including
/// the keys, leaving a decorated buffer nothing can act on.
#[test]
fn a_mark_past_the_end_of_a_shrunk_buffer_still_installs_the_keys() {
    let s = start();
    let buf = s.buffer();

    s.lua(
        "vim.api.nvim_buf_set_lines(..., 1, -1, false, {})",
        vec![rmpv::Value::from(buf.0)],
    );
    s.show(buf, &[replacement(40, &["late"], &["hunk 1/1"])], 40, false);

    assert_eq!(
        s.buffer_keys(buf).len(),
        review_keys().len(),
        "the keys must survive a mark the buffer can no longer hold"
    );
}

/// Beside another live view on a server several views share, a review key
/// reaches every view in the record through `view_send`, as view's other
/// keys do there; alone in the record it sends the one notification.
#[test]
fn a_review_key_on_a_shared_server_reaches_every_view() {
    let s = start();
    let own = s.engine.api_info.channel_id;
    for (record, want) in [
        (
            format!("[{own}]"),
            format!("\\ha -> <Cmd>call rpcnotify({own}, 'view_invoke', 'review', 'accept')<CR>"),
        ),
        (
            format!("[{own}, jobstart(['cat'])]"),
            "\\ha -> <Cmd>lua view_send('view_invoke', 'review', 'accept')<CR>".to_owned(),
        ),
    ] {
        let buf = s.buffer();
        s.engine
            .handle
            .command(&format!("let g:view_channels = {record}"))
            .unwrap();
        s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);
        let keys = s.buffer_keys(buf);
        assert!(keys.contains(&want), "{record}: {keys:?}");
    }
}

/// The keys are the review's, they are the buffer's alone, and the review
/// takes every one of them back when it ends -- a buffer left holding one
/// would answer for a review that is gone.
#[test]
fn the_review_keys_are_buffer_local_and_leave_with_the_review() {
    let s = start();
    let buf = s.buffer();
    let other = s.buffer();

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);

    let keys = s.buffer_keys(buf);
    assert_eq!(keys.len(), review_keys().len(), "{keys:?}");
    assert!(
        keys.iter()
            .any(|k| k.starts_with("\\ha -> ") && k.contains("'view_invoke', 'review', 'accept'")),
        "the right-hand side is a readable rpcnotify, as `:map` shows it: {keys:?}"
    );
    assert!(
        s.buffer_keys(other).is_empty(),
        "a review decorates one buffer and claims keys in no other"
    );

    s.engine
        .handle
        .review_clear(buf, &view_core::native::mappings::default_review_lhs())
        .unwrap();
    s.barrier();

    assert!(s.buffer_keys(buf).is_empty(), "{:?}", s.buffer_keys(buf));
    assert!(s.decoration(buf).is_empty(), "{:?}", s.decoration(buf));
}

/// A review's keys land on mappings the user's own config already made --
/// gitsigns claims `]c`, `[c` and `<leader>hR` buffer-locally in every file
/// it attaches to -- and the migration contract is that those come back
/// when the review ends. A right-hand-side mapping returns with its text,
/// and a Lua-callback mapping returns still callable, which is the case
/// that decides where the bookkeeping can live. The redraw in the middle is
/// the trap: a second show must not save the review's own keys as if they
/// were the user's.
#[test]
fn a_review_hands_back_the_buffer_local_maps_it_displaced() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);
    s.lua(
        "local buf = ...
vim.keymap.set('n', ']c', ':echo \"gitsigns\"<CR>',
  { buffer = buf, desc = 'user next hunk' })
vim.keymap.set('n', '\\\\hR', function() vim.g.view_test_hit = 'user' end,
  { buffer = buf })",
        vec![rmpv::Value::from(buf.0)],
    );

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);

    let during = s.buffer_keys(buf);
    assert_eq!(
        during.len(),
        review_keys().len(),
        "the review claims the user's keys rather than adding to them: {during:?}"
    );
    assert!(
        during
            .iter()
            .any(|k| k.starts_with("]c -> ") && k.contains("'review', 'next'")),
        "while the review is open its own verb answers: {during:?}"
    );

    s.engine
        .handle
        .review_clear(buf, &view_core::native::mappings::default_review_lhs())
        .unwrap();
    s.barrier();

    let after = s.buffer_keys(buf);
    assert_eq!(
        after.len(),
        2,
        "only the two the user made survive the review: {after:?}"
    );
    assert!(
        after
            .iter()
            .any(|k| k.starts_with("]c -> ") && k.contains("gitsigns")),
        "the displaced right-hand side is the user's again: {after:?}"
    );
    s.press("\\hR");
    assert_eq!(
        s.lua("return vim.g.view_test_hit", vec![]).as_str(),
        Some("user"),
        "a restored lua mapping is callable, not just listed"
    );
}

/// Both calls are total and idempotent: showing twice leaves one review's
/// worth of decoration, and clearing a buffer that was never shown is not
/// an error.
#[test]
fn a_second_show_replaces_the_first_and_a_clear_without_one_is_harmless() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/2"])], 1, false);
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/2"])], 1, false);

    assert_eq!(
        s.decoration(buf).len(),
        2,
        "a redraw replaces what it drew before rather than stacking on it"
    );

    let untouched = s.buffer();
    s.engine
        .handle
        .review_clear(
            untouched,
            &view_core::native::mappings::default_review_lhs(),
        )
        .unwrap();
    s.barrier();
    assert!(s.buffer_keys(untouched).is_empty());
}

/// The point of the whole mechanism: a key pressed in the reviewed buffer
/// arrives as the same `Msg::FeatureInvoke` the `:View` command produces,
/// with no panel involved anywhere in the path.
#[test]
fn pressing_a_review_key_in_the_buffer_invokes_the_verb() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);

    s.press("\\ha");

    let deadline = std::time::Instant::now() + arrival();
    let mut verb = None;
    while verb.is_none() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match s.rx.recv_timeout(left) {
            Ok(Msg::FeatureInvoke {
                feature, verb: v, ..
            }) if feature == "review" => verb = Some(v),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert_eq!(verb.as_deref(), Some("accept"));
}

/// `focus` is the difference between the review coming to the user and the
/// review repainting under them. It takes the cursor to the hunk; without
/// it, a status change must never move a reader who has scrolled away.
#[test]
fn focus_takes_the_cursor_to_the_hunk_and_a_repaint_leaves_it_alone() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);

    s.show(buf, &[replacement(4, &["FIVE"], &["hunk 1/1"])], 4, true);
    assert_eq!(
        s.lua("return vim.api.nvim_win_get_cursor(0)[1]", vec![]),
        rmpv::Value::from(5),
        "focus lands the cursor on the hunk's own row"
    );

    s.lua("vim.api.nvim_win_set_cursor(0, { 1, 0 })", vec![]);
    s.show(buf, &[replacement(4, &["FIVE"], &["hunk 1/1"])], 4, false);
    assert_eq!(
        s.lua("return vim.api.nvim_win_get_cursor(0)[1]", vec![]),
        rmpv::Value::from(1),
        "a repaint must not yank a reader who has scrolled away"
    );
}

/// A file no window is showing lands in the window the user is in, which
/// is what the picker and the tree already do for "show me this file".
#[test]
fn an_unopened_file_lands_in_the_current_window() {
    let s = start();
    let buf = s.buffer();
    let windows_before = s.lua("return #vim.api.nvim_list_wins()", vec![]);

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, true);

    assert_eq!(
        s.lua("return vim.api.nvim_get_current_buf()", vec![]),
        rmpv::Value::from(buf.0)
    );
    assert_eq!(
        s.lua("return #vim.api.nvim_list_wins()", vec![]),
        windows_before,
        "the current-window target rearranges nothing"
    );
}

/// Configured for a split, the same case keeps whatever the user was
/// reading beside the proposal.
#[test]
fn open_target_split_leaves_the_users_own_file_beside_the_proposal() {
    let s = start();
    let buf = s.buffer();
    let reading = s.lua("return vim.api.nvim_get_current_buf()", vec![]);

    s.engine
        .handle
        .review_show(
            buf,
            &[replacement(1, &["TWO"], &["hunk 1/1"])],
            1,
            true,
            ReviewOpenTarget::Split,
            &view_core::native::mappings::default_review_lhs(),
        )
        .unwrap();
    s.barrier();

    assert_eq!(
        s.lua("return vim.api.nvim_get_current_buf()", vec![]),
        rmpv::Value::from(buf.0),
        "the proposal is where the cursor is"
    );
    assert_eq!(
        s.lua("return #vim.api.nvim_list_wins()", vec![]),
        rmpv::Value::from(2)
    );
    assert!(
        s.strings(
            "local out = {}
for _, w in ipairs(vim.api.nvim_list_wins()) do
  out[#out + 1] = tostring(vim.api.nvim_win_get_buf(w))
end
return out",
            vec![]
        )
        .contains(&reading.as_u64().expect("a buffer handle").to_string()),
        "the file the user was reading is still on screen"
    );
}

/// A window already showing the file is where the review is drawn,
/// whatever `open_target` says: `open_target` decides only the case where
/// nothing has the file open at all.
#[test]
fn a_file_a_window_already_shows_is_never_moved_or_split() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);
    let windows_before = s.lua("return #vim.api.nvim_list_wins()", vec![]);

    s.engine
        .handle
        .review_show(
            buf,
            &[replacement(1, &["TWO"], &["hunk 1/1"])],
            1,
            true,
            ReviewOpenTarget::Split,
            &view_core::native::mappings::default_review_lhs(),
        )
        .unwrap();
    s.barrier();

    assert_eq!(
        s.lua("return #vim.api.nvim_list_wins()", vec![]),
        windows_before
    );
}

/// The colorscheme shape the review's own groups are derived from: the
/// four diff groups exactly as `nvim_get_hl` reports them under
/// dracula.nvim -- foreground-only, two of them `reverse` -- over a
/// `Normal` background to blend against.
const DRACULA_SHAPED: &str = "\
vim.cmd('hi Normal guifg=#F8F8F2 guibg=#282A36')
vim.cmd('hi DiffDelete guibg=NONE guifg=#FF5555 gui=reverse')
vim.cmd('hi DiffText guibg=NONE guifg=#8BE9FD gui=reverse')
vim.cmd('hi DiffChange guibg=NONE guifg=#FFB86C gui=NONE')
vim.cmd('hi DiffAdd guibg=NONE guifg=#50FA7B gui=NONE')";

impl Session {
    /// `name`'s own resolved colors, as `bg/fg/reverse`.
    fn group(&self, name: &str) -> String {
        self.lua(
            "local hl = vim.api.nvim_get_hl(0, { name = ..., link = false })
local hex = function(c) return c and string.format('%06x', c) or 'nil' end
return string.format('%s/%s/%s', hex(hl.bg), hex(hl.fg),
  tostring(hl.reverse == true))",
            vec![rmpv::Value::from(name)],
        )
        .as_str()
        .expect("a group's colors")
        .to_owned()
    }

    /// One painted cell of the rendered screen, as
    /// `char:bg/fg/reverse`: the attributes the UI was handed, rather than
    /// the extmark that asked for them.
    fn cell(&self, row: u64, col: u64) -> String {
        self.lua(
            "vim.cmd('redraw')
local cell = vim.api.nvim__inspect_cell(1, ...)
local a = cell[2] or {}
local hex = function(c) return c and string.format('%06x', c) or 'nil' end
return string.format('%s:%s/%s/%s', cell[1], hex(a.background),
  hex(a.foreground),
  tostring(a.reverse == true))",
            vec![rmpv::Value::from(row), rmpv::Value::from(col)],
        )
        .as_str()
        .expect("a painted cell")
        .to_owned()
    }
}

/// A colorscheme's diff groups are the review's *source* of color, never
/// the groups it paints with. Under dracula's shape those groups are
/// foreground-only and `reverse`, and a `line_hl_group` naming one fills
/// the whole row with a solid block of it -- the bright-red rows a user
/// reported instead of their colorscheme. What the review paints with
/// instead is a fifth of that color over `Normal`'s background, carrying
/// no attribute the diff group had.
#[test]
fn a_reverse_video_diff_group_becomes_a_subtle_background_not_a_solid_block() {
    let s = start();
    s.lua(DRACULA_SHAPED, vec![]);
    let buf = s.buffer();
    s.show_in_current_window(buf);

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);

    assert_eq!(s.group("ViewReviewRemoved"), "53333c/nil/false");
    assert_eq!(s.group("ViewReviewStale"), "534641/nil/false");
    assert_eq!(
        s.group("ViewReviewAdded"),
        "305444/50fa7b/false",
        "the scheme's own green reads at 6.1:1 over the blend of it, so the \
         proposal keeps the color its author paired with a diff"
    );
    assert_eq!(
        s.group("ViewReviewHeader"),
        "3c505e/f8f8f2/false",
        "a `reverse` group's text field is its background, which dracula \
         leaves unset, so the header falls to the row's own text color"
    );
    assert_eq!(
        s.group("ViewReviewSign"),
        "3c505e/8be9fd/false",
        "the marker carries the header's fill rather than whatever the \
         gutter under it is, and the scheme's diff accent reads on it"
    );

    // buffer row 1 is screen row 1, and column 2 is its first text cell
    // once the current hunk's sign has claimed the two before it
    assert_eq!(
        s.cell(1, 2),
        "t:53333c/nil/false",
        "the row the hunk replaces is painted in the blend, keeps whatever \
         foreground its own syntax gave it, and is not reversed"
    );
    assert_eq!(
        s.cell(2, 2),
        "h:3c505e/f8f8f2/false",
        "the header's virtual line is the blend too, with the row's own text \
         color over it"
    );
}

/// The other half of the same claim: a colorscheme that defines its diff
/// groups as backgrounds -- nvim's own default among them -- already chose
/// what a diffed row sits on, so that background is taken as it stands
/// rather than averaged with anything. Only a group with no background of
/// its own is converted from its foreground.
#[test]
fn a_background_defined_diff_group_is_taken_verbatim() {
    let s = start();
    s.lua(
        "vim.cmd('hi Normal guifg=#F8F8F2 guibg=#000000')
vim.cmd('hi DiffDelete guifg=NONE guibg=#500000 gui=NONE')",
        vec![],
    );
    let buf = s.buffer();

    s.show(buf, &[replacement(1, &["TWO"], &[])], 1, false);

    assert_eq!(
        s.group("ViewReviewRemoved"),
        "500000/nil/false",
        "the scheme's own diff background, unblended, with nothing taken from \
         the foreground"
    );
}

/// The text a review draws over its own background is never that
/// background. A colorscheme defining a diff group by background alone --
/// `habamax`, which the pinned nvim ships, is one
/// (`hi DiffAdd guifg=NONE guibg=#273923`) -- leaves the proposal no color
/// of its own, and answering that with the group's background paints
/// `+BETA` in exactly the color of the row it sits on. `Normal`'s
/// foreground is what the row's own text would have used, so it is what
/// the proposal uses.
#[test]
fn a_background_only_diff_group_draws_its_text_in_normals_foreground() {
    let s = start();
    s.lua(
        "vim.cmd('hi Normal guifg=#C7C7C7 guibg=#1C1C1C')
vim.cmd('hi DiffAdd guifg=NONE guibg=#273923 gui=NONE')
vim.cmd('hi DiffText guifg=NONE guibg=#0F4F4F gui=NONE')",
        vec![],
    );
    let buf = s.buffer();
    s.show_in_current_window(buf);

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);

    assert_eq!(s.group("ViewReviewAdded"), "273923/c7c7c7/false");
    assert_eq!(s.group("ViewReviewHeader"), "0f4f4f/c7c7c7/false");
    assert_eq!(s.group("ViewReviewSign"), "0f4f4f/c7c7c7/false");
    for name in ["ViewReviewAdded", "ViewReviewHeader"] {
        let resolved = s.group(name);
        let (bg, rest) = resolved.split_once('/').expect("bg/fg/reverse");
        let (fg, _) = rest.split_once('/').expect("fg/reverse");
        assert_ne!(
            bg, fg,
            "{name} would draw its text in the color of the row it sits on"
        );
    }
    assert_eq!(
        s.cell(3, 2),
        "+:273923/c7c7c7/false",
        "the proposed line is legible where it is painted, not the row's own color"
    );
}

/// A colorscheme themeing a diff group with neither a foreground nor a
/// background is the branch a minimal or hand-rolled scheme takes, and the
/// review still has to read on it. `Normal`'s own foreground is what it
/// converts instead, so the row is marked in the one color the scheme is
/// certain to have.
#[test]
fn a_diff_group_with_no_color_at_all_falls_back_to_normals_foreground() {
    let s = start();
    s.lua(
        "vim.cmd('hi Normal guifg=#F8F8F2 guibg=#282A36')
vim.cmd('hi DiffDelete guifg=NONE guibg=NONE gui=NONE '
  .. 'ctermfg=NONE ctermbg=NONE cterm=NONE')",
        vec![],
    );
    let buf = s.buffer();

    s.show(buf, &[replacement(1, &["TWO"], &[])], 1, false);

    assert_eq!(
        s.group("ViewReviewRemoved"),
        "52535c/nil/false",
        "a fifth of #F8F8F2 over #282A36: the review reads under a scheme that \
         themes no diff group at all"
    );
}

/// The groups hold resolved colors rather than a link, so a scheme
/// switched while a review is open would keep the old scheme's tint on the
/// rows without something to re-derive them. That something is the
/// `ColorScheme` autocmd the show installs in the review's own augroup.
#[test]
fn a_colorscheme_switched_under_an_open_review_re_derives_its_groups() {
    let s = start();
    s.lua(DRACULA_SHAPED, vec![]);
    let buf = s.buffer();
    s.show_in_current_window(buf);
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);
    let before = s.group("ViewReviewRemoved");

    s.lua("vim.cmd('colorscheme blue')", vec![]);

    let after = s.group("ViewReviewRemoved");
    assert_ne!(
        before, after,
        "the review's groups follow the colorscheme the user is now in"
    );
    // the value is written out rather than recomputed from the scheme that
    // is now loaded: an assertion that ran the chunk's own arithmetic would
    // reproduce an error in it instead of catching one. `blue` themes
    // `DiffDelete` with a background (#af5faf), so what the review takes
    // from it is that background itself
    assert_eq!(
        after, "af5faf/nil/false",
        "and they are that scheme's own diff color, read the way any scheme's is"
    );
}

/// Every colorscheme the pinned nvim ships, walked rather than sampled:
/// the axis a scheme-by-scheme review keeps missing is the population, and
/// three of these (`quiet`, `sorbet`, `zaibatsu`) mark their diff groups
/// `reverse`, where the field nvim fills the row from is the foreground and
/// the background is what the text is drawn in. Reading `bg` as the fill
/// under those made all four review states one color, and under `quiet` the
/// row's own. The names are globbed out of `$VIMRUNTIME/colors`, so a
/// scheme added by an engine-pin bump is walked with no edit here.
///
/// The claims are relations rather than literals -- distinct from the row's
/// own background, distinct from each other, no attribute borrowed, every
/// text surface at WCAG 3:1 or better against what it is painted on --
/// because that is what "the review reads" means for a scheme nobody here
/// has seen. An identity would be the wrong shape twice over: pinning the
/// text to `Normal`'s foreground passed on all 28 while leaving 12 of them
/// with a header at 1.06:1 to 1.71:1, nvim's legacy diff palette being a
/// `#c6c6c6` fill taken verbatim under a light `Normal.fg`.
///
/// The contrast half is measured off the painted grid rather than off the
/// group definitions, because what a reader sees is the foreground the
/// grid resolved over the background it resolved, including what either
/// inherited: a group-level check reads the color view asked for, never
/// the one nvim painted, and the gutter is where those two came apart --
/// `pablo` and `vim` set it to a light grey their diff colors cannot be
/// read on.
///
/// Which is why the marker is measured in four states. The cell it lands
/// in is the gutter's, and nvim resolves that from `CursorLineSign` or
/// `SignColumn` by `'cursorline'` and by where the cursor sits (`:h
/// hl-CursorLineSign`) -- 18 of these 28 schemes give the two different
/// backgrounds, and a marker measured against one of them read 8.94:1 on
/// it and 1.38:1 on the other. A fill of the review's own is what makes
/// the cell independent of both, so the claim held here is invariance:
/// the same pair, at or above the floor, with the option set and clear
/// and with the cursor on the marked row and off it. The sign block is
/// two cells wide -- nvim pads a one-cell sign to the width of the
/// column -- so both are read, since a fill on the glyph's own cell would
/// leave the marker in an island of the gutter's color.
///
/// Each measured cell is tied back to what should be painting it -- every
/// one of them to its own derived background, the marker to its glyph --
/// because a decoration that stopped painting leaves ordinary buffer text
/// in those cells, and `Normal` on `Normal` clears 3:1 on nearly every
/// scheme.
///
/// The re-apply on a read that came back unpainted is `blue`: switching a
/// colorscheme frees the attribute ids the grid still holds, and a cell
/// that kept one either makes `nvim__inspect_cell` refuse it or reads
/// back carrying no attributes at all. Applying the same scheme again
/// repaints from the ids it now has. That is engine behavior view does
/// not control, and an engine-pin bump can move which scheme trips it --
/// the retry re-reads rather than excusing the cell, so a decoration that
/// really stopped painting still fails here, by name and by scheme.
#[test]
fn every_colorscheme_the_pinned_nvim_ships_paints_a_review_that_reads() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);

    // the show above installs the derive and its `ColorScheme` autocmd; the
    // walk below never calls either, so what it reads is what a user
    // switching colorscheme under an open review gets
    let report = s.strings(
        "local names = {}
for _, pat in ipairs({ '*.vim', '*.lua' }) do
  for _, f in ipairs(vim.fn.globpath(vim.env.VIMRUNTIME .. '/colors', pat,
    false, true)) do
    names[#names + 1] = vim.fn.fnamemodify(f, ':t:r')
  end
end
table.sort(names)
local out = { tostring(#names) }
local hex = function(v) return v and string.format('%06x', v) or 'nil' end
local function fail(fmt, ...) out[#out + 1] = string.format(fmt, ...) end
local function lum(rgb)
  local out, weight = 0, { 0.2126, 0.7152, 0.0722 }
  for i, shift in ipairs({ 16, 8, 0 }) do
    local c = (math.floor(rgb / 2 ^ shift) % 256) / 255
    if c <= 0.03928 then c = c / 12.92 else c = ((c + 0.055) / 1.055) ^ 2.4 end
    out = out + weight[i] * c
  end
  return out
end
local function ratio(a, b)
  local la, lb = lum(a), lum(b)
  if la < lb then la, lb = lb, la end
  return (la + 0.05) / (lb + 0.05)
end
local worst, worst_at = math.huge, 'nothing painted'
for _, name in ipairs(names) do
  vim.o.background = 'dark'
  if not pcall(vim.cmd, 'colorscheme ' .. name) then
    fail('%s: does not load', name)
  else
    local normal = vim.api.nvim_get_hl(0, { name = 'Normal', link = false })
    local base = normal.bg
      or (vim.o.background == 'light' and 0xffffff or 0x000000)
    local seen, derived = {}, {}
    for _, g in ipairs({ 'ViewReviewRemoved', 'ViewReviewStale',
        'ViewReviewAdded', 'ViewReviewHeader' }) do
      local hl = vim.api.nvim_get_hl(0, { name = g, link = false })
      derived[g] = hl.bg
      if hl.bg == nil or hl.bg == base then
        fail('%s: %s is the row it marks (%s)', name, g, hex(hl.bg))
      end
      -- keyed on the hex rather than on the value: a review background that
      -- regressed to nil would raise `table index is nil` here and lose
      -- every per-scheme diagnostic this walk exists to report
      if seen[hex(hl.bg)] ~= nil then
        fail('%s: %s and %s are the same color (%s)', name,
          seen[hex(hl.bg)], g, hex(hl.bg))
      end
      seen[hex(hl.bg)] = g
      if hl.reverse or hl.bold or hl.italic or hl.underline then
        fail('%s: %s borrowed an attribute from the diff group', name, g)
      end
    end
    -- read apart from the four row groups above, and never against their
    -- distinctness check: the marker takes the header's own fill by design,
    -- so sharing a color with it is the contract rather than a collision
    local sign = vim.api.nvim_get_hl(0,
      { name = 'ViewReviewSign', link = false })
    derived['ViewReviewSign'] = sign.bg
    if sign.bg == nil or sign.bg == base then
      fail('%s: ViewReviewSign carries no fill of its own (%s)', name,
        hex(sign.bg))
    end
    local surfaces, marker = {}, {}
    vim.wo.signcolumn = 'yes'
    for _, state in ipairs({
      { 'cursorline on, cursor on the mark', true, 2 },
      { 'cursorline on, cursor off it', true, 4 },
      { 'cursorline off, cursor on the mark', false, 2 },
      { 'cursorline off, cursor off it', false, 4 },
    }) do
      -- what the gutter under the marker resolves to moves with both of
      -- these: 'cursorline' chooses between CursorLineSign and SignColumn,
      -- and the cursor's row chooses whether the first one applies at all
      vim.wo.cursorline = state[2]
      vim.api.nvim_win_set_cursor(0, { state[3], 0 })
      vim.cmd('redraw!')
      local read = 0
      -- label, screen row, column, the group whose fill must be under it,
      -- the glyph it must hold, whether its contrast is measured, whether
      -- it is the marker whose invariance is checked below
      for _, probe in ipairs({
        { 'the header', 2, 2, 'ViewReviewHeader', false, true, false },
        { 'the proposal', 3, 2, 'ViewReviewAdded', false, true, false },
        { 'the marker', 1, 0, 'ViewReviewSign', '\u{25b6}', true, true },
        { 'the pad cell', 1, 1, 'ViewReviewSign', ' ', false, false },
      }) do
        local where = string.format('%s (%s)', probe[1], state[1])
        local ok, cell
        for attempt = 1, 2 do
          ok, cell = pcall(vim.api.nvim__inspect_cell, 1, probe[2], probe[3])
          if ok and (cell[2] or {}).background ~= nil then
            break
          end
          if attempt == 1 then
            vim.cmd('colorscheme ' .. name)
            vim.cmd('redraw!')
          end
        end
        if not ok then
          fail('%s: %s could not be read off the grid -- %s', name, where, cell)
        else
          read = read + 1
          local a = cell[2] or {}
          -- the cell has to be the review's own: a decoration that stopped
          -- painting leaves ordinary buffer text here, which is Normal on
          -- Normal and clears the floor under nearly every scheme
          if a.background ~= derived[probe[4]] then
            fail('%s: %s is painted on %s, not on the %s the group carries',
              name, where, hex(a.background), hex(derived[probe[4]]))
          end
          if probe[5] and cell[1] ~= probe[5] then
            fail('%s: %s holds [%s], not [%s]', name, where, cell[1], probe[5])
          end
          if probe[6] then
            surfaces[#surfaces + 1] =
              { where, a.foreground or normal.fg, a.background or base }
          end
          if probe[7] then
            marker[#marker + 1] = { state[1], a.foreground, a.background }
          end
        end
      end
      -- counted per pass against the four probes above rather than once at
      -- the end, so a state that stops reading a cell is named by the state
      -- it stopped in, whatever the other three passes managed
      if read ~= 4 then
        fail('%s: %s read %d of the 4 cells', name, state[1], read)
      end
    end
    -- the point of the four passes: the marker's own fill makes the cell
    -- independent of both the option and the cursor, so anything but one
    -- pair across all of them is the dependency coming back
    for _, m in ipairs(marker) do
      if m[2] ~= marker[1][2] or m[3] ~= marker[1][3] then
        fail('%s: the marker is %s on %s with the %s, and %s on %s with the %s',
          name, hex(m[2]), hex(m[3]), m[1],
          hex(marker[1][2]), hex(marker[1][3]), marker[1][1])
      end
    end
    -- three contrast-measured cells in each of the four passes
    if #surfaces ~= 12 then
      fail('%s: %d of the 12 cells were measured', name, #surfaces)
    end
    for _, surface in ipairs(surfaces) do
      local where, fg, bg = surface[1], surface[2], surface[3]
      if fg == nil then
        fail('%s: %s is painted with no foreground at all', name, where)
      else
        local r = ratio(fg, bg)
        if r < worst then
          worst, worst_at = r, string.format('%s, %s', name, where)
        end
        if r < 3 then
          fail('%s: %s is %s on %s -- %.2f:1, under the 3:1 floor', name, where,
            hex(fg), hex(bg), r)
        end
      end
    end
  end
end
table.insert(out, 2,
  string.format('worst contrast %.2f:1 (%s)', worst, worst_at))
return out",
        vec![],
    );

    let (walked, rest) = report.split_first().expect("the count, then the summary");
    let (summary, failures) = rest.split_first().expect("the summary, then failures");
    println!("{walked} colorschemes walked, {summary}");
    assert!(
        failures.is_empty(),
        "{} findings over {walked} colorschemes ({summary}): {failures:#?}",
        failures.len()
    );
    assert!(
        walked.parse::<usize>().expect("a count") >= 28,
        "only {walked} colorschemes were walked; the pinned nvim ships 28"
    );
}

/// The marker's fill is the whole sign block, never the glyph's own cell.
/// nvim pads a one-cell sign to the width of the column it draws in, and
/// that width is the user's: two cells under `signcolumn=yes`, and the
/// number column under `signcolumn=number`, which is `'numberwidth'` wide.
/// A fill that reached only the glyph would leave the marker in an island
/// of whatever the gutter is -- the color the review took a fill of its
/// own to stop depending on.
#[test]
fn the_markers_fill_covers_the_sign_block_at_both_column_widths() {
    let s = start();
    s.lua(
        "vim.cmd('hi Normal guifg=#C7C7C7 guibg=#1C1C1C')
vim.cmd('hi DiffText guifg=NONE guibg=#0F4F4F gui=NONE')
vim.wo.signcolumn = 'yes'
vim.wo.cursorline = true",
        vec![],
    );
    let buf = s.buffer();
    s.show_in_current_window(buf);

    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, true);

    assert_eq!(
        s.cell(1, 0),
        "▶:0f4f4f/c7c7c7/false",
        "the marker itself, on the fill the review derived rather than on \
         the gutter's"
    );
    assert_eq!(
        s.cell(1, 1),
        " :0f4f4f/c7c7c7/false",
        "the cell nvim pads the sign to, which is as much of the gutter the \
         reader sees as the glyph is"
    );

    s.lua("vim.wo.number = true\nvim.wo.signcolumn = 'number'", vec![]);
    let block: Vec<String> = (0..4).map(|col| s.cell(1, col)).collect();
    for cell in &block {
        assert!(
            cell.contains("0f4f4f/c7c7c7/false"),
            "every cell the sign takes over from the number column carries \
             the fill, got {block:?}"
        );
    }
    assert_eq!(
        block.iter().filter(|c| c.starts_with('\u{25b6}')).count(),
        1,
        "the marker is drawn once inside that block: {block:?}"
    );
}

/// A second show does not re-derive. `ReviewShow` is re-issued on every
/// hunk step, and `nvim_set_hl` on namespace 0 redefines a global group,
/// so deriving per show would put ten global-highlight redefinitions on
/// the path of every `]c`. The colorscheme is edited underneath between
/// the two shows: the groups holding still is the only observable
/// difference between deriving once and deriving each time.
#[test]
fn a_second_show_reuses_the_groups_the_first_one_derived() {
    let s = start();
    let buf = s.buffer();
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);
    let derived = s.group("ViewReviewAdded");

    s.lua(
        "vim.cmd('hi DiffAdd guifg=NONE guibg=#123456 gui=NONE')",
        vec![],
    );
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);

    assert_eq!(
        s.group("ViewReviewAdded"),
        derived,
        "the show re-derived: a hunk step would carry the whole set with it"
    );
    assert_ne!(
        s.group("ViewReviewAdded").split('/').next(),
        Some("123456"),
        "and the edit that would have shown a re-derive really did land"
    );
}

/// Clearing a review takes the derivation back off: the flag the show
/// derives behind and the augroup carrying the `ColorScheme` re-derive.
/// A session with no review open re-derives nothing on a colorscheme
/// change, and the next review starts from the scheme it opens under
/// rather than from one a previous review saw.
#[test]
fn a_cleared_review_releases_the_derivation_it_installed() {
    let s = start();
    let buf = s.buffer();
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);
    assert_eq!(
        s.lua("return tostring(_G.view_review_derived)", vec![])
            .as_str()
            .expect("the flag"),
        "true",
        "a shown review derives behind the flag"
    );

    s.engine
        .handle
        .review_clear(buf, &view_core::native::mappings::default_review_lhs())
        .unwrap();
    s.barrier();

    assert_eq!(
        s.lua(
            "local ok = pcall(vim.api.nvim_get_autocmds,
  { group = 'view_review' })
return string.format('%s/%s', tostring(_G.view_review_derived),
  ok and 'present' or 'gone')",
            vec![]
        )
        .as_str()
        .expect("the flag and the augroup"),
        "nil/gone"
    );

    s.lua(
        "vim.cmd('hi DiffAdd guifg=NONE guibg=#123456 gui=NONE')",
        vec![],
    );
    s.show(buf, &[replacement(1, &["TWO"], &["hunk 1/1"])], 1, false);
    assert_eq!(
        s.group("ViewReviewAdded").split('/').next(),
        Some("123456"),
        "and the review after it derives again, against the scheme now loaded"
    );
}

/// The key legend is drawn at the width the window it is in has: in a
/// window too narrow for the whole legend, nvim shows whole entries, the
/// position, accept and the way out, and nothing cut at the edge. Widened,
/// it shows every key; narrowed again, it gives them back up. nvim raises
/// `WinResized` for the layout changes, and the legend follows it.
#[test]
fn the_key_legend_fits_the_window_it_is_drawn_in_and_follows_its_width() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);
    // the window beside it shows another buffer, so the review's window is
    // the only one whose width the legend answers to
    s.lua(
        "vim.cmd('vnew') vim.cmd('wincmd p') vim.api.nvim_win_set_width(0, 36)",
        vec![],
    );
    s.show(buf, &reviewed(buf), 1, false);

    let narrow = assert_header_fits(&s, "a 36-column window");
    assert!(
        !narrow[0].contains("accept all"),
        "the window is too narrow for every key, so the test reads a fit: {narrow:?}"
    );

    s.lua("vim.api.nvim_win_set_width(0, 76)", vec![]);
    s.barrier();
    let wide = assert_header_fits(&s, "widened to 76 columns");
    assert_eq!(
        wide,
        [
            "hunk 1/1 -- <leader>ha accept  <leader>hx reject  <leader>hA accept all",
            "]c next  [c prev  <leader>hq leave",
        ],
        "a window wide enough shows every key"
    );

    s.lua("vim.api.nvim_win_set_width(0, 22)", vec![]);
    s.barrier();
    let narrower = assert_header_fits(&s, "narrowed to 22 columns");
    assert_eq!(
        narrower,
        ["hunk 1/1", "<leader>ha accept", "<leader>hq leave"],
        "a narrow window keeps the position, accept on a row of its own, and the way out"
    );

    s.lua("vim.api.nvim_win_set_width(0, 15)", vec![]);
    s.barrier();
    assert_eq!(
        s.rows_on_screen(6),
        [
            "hunk 1/1",
            "<leader>ha",
            "accept",
            "<leader>hq",
            "leave",
            "+TWO"
        ],
        "a text area narrower than accept and the way out shows each key over its word"
    );
}

/// A refit, the call view sends when a window grid it sized changes width,
/// draws the fit for the width the window has then, with no full redraw of
/// the review.
#[test]
fn a_refit_draws_the_legend_for_the_width_the_window_has_now() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);
    s.show(buf, &reviewed(buf), 1, false);
    let wide = assert_header_fits(&s, "the whole 80-column screen");
    assert!(wide[0].ends_with("<leader>hA accept all"), "{wide:?}");

    // the engine's own refits are taken away, so only the call can move
    // the legend
    s.lua(
        "vim.api.nvim_clear_autocmds({ group = 'view_review' })
vim.cmd('vnew') vim.cmd('wincmd p') vim.api.nvim_win_set_width(0, 30)",
        vec![],
    );
    s.barrier();
    assert_eq!(
        s.header_on_screen()[0],
        "hunk 1/1 -- <leader>ha accep",
        "with no refit the legend is cut at the edge, which is what the call fixes"
    );
    s.engine.handle.review_refit(buf).unwrap();
    s.barrier();
    let narrow = assert_header_fits(&s, "a 30-column window, refitted");
    assert!(!narrow[0].contains("accept all"), "{narrow:?}");
}

/// Two windows of different widths on the reviewed buffer each draw the
/// fit for their own width, once each. Closing the narrow one changes
/// nothing in the wide one, and a float over the buffer changes nothing in
/// either. A split, a tabpage left and come back to, and the buffer hidden
/// and shown again in a window each leave every window with its own fit.
#[test]
fn each_window_on_the_reviewed_buffer_draws_the_legend_for_its_own_width() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);
    let wide = s.window();
    s.lua(
        "vim.wo.winfixwidth = true
vim.cmd('vnew')
vim.cmd('vsplit')
vim.api.nvim_win_set_buf(0, ...)
vim.api.nvim_win_set_width(0, 24)",
        vec![rmpv::Value::from(buf.0)],
    );
    let narrow = s.window();
    s.lua(
        "vim.api.nvim_win_set_width(..., 44)",
        vec![rmpv::Value::from(wide)],
    );
    s.show(buf, &reviewed(buf), 1, false);
    let wide_rows = [
        "hunk 1/1 -- <leader>ha accept",
        "]c next  [c prev  <leader>hq leave",
    ];
    let narrow_rows = ["hunk 1/1", "<leader>ha accept", "<leader>hq leave"];
    assert_eq!(
        assert_header_fits_in(&s, wide, "the wide window"),
        wide_rows
    );
    assert_eq!(
        assert_header_fits_in(&s, narrow, "the narrow window"),
        narrow_rows
    );
    assert_eq!(
        s.rows_in(wide, 3)[2],
        "+TWO",
        "the wide window draws one header and no second one under it"
    );

    s.lua(
        "local float = vim.api.nvim_open_win(..., false, { relative = 'editor',
  row = 14, col = 2, width = 12, height = 6 })
vim.g.view_test_float = float",
        vec![rmpv::Value::from(buf.0)],
    );
    s.barrier();
    assert_eq!(assert_header_fits_in(&s, wide, "under a float"), wide_rows);
    assert_eq!(
        assert_header_fits_in(&s, narrow, "under a float"),
        narrow_rows
    );
    s.lua(
        "vim.api.nvim_win_close(vim.g.view_test_float, true)",
        vec![],
    );
    s.barrier();
    assert_eq!(assert_header_fits_in(&s, wide, "float closed"), wide_rows);
    assert_eq!(
        assert_header_fits_in(&s, narrow, "float closed"),
        narrow_rows
    );

    s.lua(
        "vim.api.nvim_win_close(..., true)",
        vec![rmpv::Value::from(narrow)],
    );
    s.barrier();
    s.barrier();
    assert_eq!(
        assert_header_fits_in(&s, wide, "the narrow window closed"),
        wide_rows,
        "closing the narrow window changes nothing in the wide one"
    );

    s.lua(
        "vim.api.nvim_set_current_win(...) vim.cmd('tab split')",
        vec![rmpv::Value::from(wide)],
    );
    s.barrier();
    let tab = assert_header_fits(&s, "a new tabpage's window");
    assert!(tab[0].ends_with("<leader>hA accept all"), "{tab:?}");
    s.lua("vim.cmd('tabprevious')", vec![]);
    s.barrier();
    assert_eq!(
        assert_header_fits_in(&s, wide, "back from the tabpage"),
        wide_rows
    );

    s.lua("vim.cmd('split')", vec![]);
    s.barrier();
    let split = s.window();
    assert_ne!(split, wide, "the split is a window of its own");
    assert_eq!(assert_header_fits_in(&s, split, "a split"), wide_rows);
    assert_eq!(assert_header_fits_in(&s, wide, "beside a split"), wide_rows);

    s.lua("vim.cmd('enew')", vec![]);
    s.barrier();
    s.lua(
        "vim.api.nvim_win_set_buf(0, ...)",
        vec![rmpv::Value::from(buf.0)],
    );
    s.barrier();
    assert_eq!(
        assert_header_fits_in(&s, split, "the buffer shown again"),
        wide_rows
    );
}

/// The line count crossing a power of ten widens the number column with no
/// window event, and the edit that does it fits the legend to the
/// narrower text area.
#[test]
fn an_edit_that_widens_the_number_column_refits_the_legend() {
    let s = start();
    let buf = s.buffer();
    s.show_in_current_window(buf);
    s.lua(
        "local buf = ...
local lines = {}
for i = 1, 992 do
  lines[i] = 'filler'
end
vim.api.nvim_buf_set_lines(buf, -1, -1, false, lines)
vim.wo.number = true
vim.cmd('vnew') vim.cmd('wincmd p')",
        vec![rmpv::Value::from(buf.0)],
    );
    s.show(buf, &reviewed(buf), 1, false);
    // the window set so its text area holds the two-row fit exactly
    s.lua(
        "local info = vim.fn.getwininfo(vim.api.nvim_get_current_win())[1]
vim.api.nvim_win_set_width(0, info.textoff + 29)",
        vec![],
    );
    s.barrier();
    assert_eq!(
        assert_header_fits(&s, "999 lines"),
        ["hunk 1/1 -- <leader>ha accept", "]c next  <leader>hq leave"]
    );
    s.press(":$t$<CR>gg");
    assert_eq!(
        assert_header_fits(&s, "1000 lines"),
        ["hunk 1/1", "<leader>ha accept", "]c next  <leader>hq leave"],
        "the wider number column takes a cell from the text area"
    );
}
