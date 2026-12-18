//! The capture behind the mark dumps and the header fits
//! `docs/inline-review-wire-capture.md` publishes: a review drawn by
//! `EngineHandle::review_show` against the pinned engine, read back after
//! each step. Ignored in the suite, since it asserts nothing and prints
//! what the doc copies:
//!
//! ```text
//! cargo test -p view-engine --test inline_review_wire_capture -- --ignored --nocapture
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::mpsc::{Receiver, SyncSender};

use view_core::msg::{BufferHandle, HunkMark, LegendFit, Msg, ReviewOpenTarget};
use view_core::native::ai_panel::DiffReviewState;
use view_core::native::diff::hunk;
use view_engine::process::{Engine, EngineConfig};

const LINES: [&str; 7] = ["one", "two", "three", "four", "five", "six", "seven"];

/// Every mark the review's namespaces hold that draws anything, ordered by
/// row, as `row:end_row:line_hl_group:sign_text:above:virt|lines`, a mark
/// in a legend namespace followed by that namespace and the windows it is
/// scoped to; then each window showing the buffer, with its width and
/// `textoff`.
const DUMP: &str = "local buf = ...
local spaces = { { nil, vim.api.nvim_create_namespace('view_review') } }
local names = {}
for name in pairs(vim.api.nvim_get_namespaces()) do
  if name:find('view_review_fit_', 1, true) == 1 then
    names[#names + 1] = name
  end
end
table.sort(names)
for _, name in ipairs(names) do
  spaces[#spaces + 1] = { name, vim.api.nvim_get_namespaces()[name] }
end
local marks = {}
for _, space in ipairs(spaces) do
  for _, m in ipairs(vim.api.nvim_buf_get_extmarks(buf, space[2], 0, -1,
    { details = true })) do
    local d = m[4]
    if d.virt_lines or d.line_hl_group or d.sign_text then
      marks[#marks + 1] = { m = m, space = space, order = #marks + 1 }
    end
  end
end
table.sort(marks, function(a, b)
  if a.m[2] ~= b.m[2] then
    return a.m[2] < b.m[2]
  end
  return a.order < b.order
end)
local out = {}
for _, entry in ipairs(marks) do
  local m, d = entry.m, entry.m[4]
  local virt = {}
  for _, line in ipairs(d.virt_lines or {}) do
    local text = ''
    for _, chunk in ipairs(line) do
      text = text .. chunk[1] .. '/' .. tostring(chunk[2])
    end
    virt[#virt + 1] = text
  end
  local line = string.format('MARK %d:%s:%s:%s:%s:%s', m[2], tostring(d.end_row),
    tostring(d.line_hl_group), tostring(d.sign_text),
    tostring(d.virt_lines_above), table.concat(virt, '|'))
  if entry.space[1] ~= nil then
    local wins = vim.api.nvim__ns_get(entry.space[2]).wins or {}
    table.sort(wins)
    line = line .. '\\n  in ' .. entry.space[1] .. ' wins='
      .. table.concat(wins, ',')
  end
  out[#out + 1] = line
end
local wins = vim.fn.win_findbuf(buf)
table.sort(wins)
for _, win in ipairs(wins) do
  local info = vim.fn.getwininfo(win)[1]
  out[#out + 1] = string.format('WINDOW %d width=%d textoff=%d', win,
    info.width, info.textoff)
end
return table.concat(out, '\\n')";

#[test]
#[ignore = "prints the capture docs/inline-review-wire-capture.md copies"]
fn capture() {
    let mut engine = Engine::spawn(EngineConfig::isolated()).expect("spawn engine");
    let (tx, _rx): (SyncSender<Msg>, Receiver<Msg>) = std::sync::mpsc::sync_channel(256);
    let (_pump, _cutover) = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .expect("attach ui");
    let lua = |chunk: &str, args: Vec<rmpv::Value>| {
        engine
            .handle
            .request(
                "nvim_exec_lua",
                vec![rmpv::Value::from(chunk), rmpv::Value::Array(args)],
            )
            .expect("lua")
    };
    let buf = BufferHandle(
        lua(
            "local buf = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_lines(buf, 0, -1, false, ...)
vim.api.nvim_win_set_buf(0, buf)
return buf",
            vec![rmpv::Value::Array(
                LINES.iter().map(|l| rmpv::Value::from(*l)).collect(),
            )],
        )
        .as_u64()
        .expect("a buffer"),
    );
    let old = LINES.join("\n") + "\n";
    let new = "one\nTWO\nthree\ninserted\nfour\nfive\nSIX\nseven\n";
    let mut review = DiffReviewState::new(1, "/tmp/c.txt".into(), 3, hunk::diff(Some(&old), new));
    let rows = review.proposed_rows();
    let _attach = review.bind(3, Some(buf), 1, &rows);
    let header = review.marks()[0].header.clone();
    println!("== the header's fits");
    for fit in &header {
        println!("FIT {} {:?}", fit.width, fit.rows);
    }
    let marks = vec![
        HunkMark {
            row: 1,
            end_row: 2,
            anchor: 1,
            added: vec!["TWO".into()],
            stale: false,
            current: true,
            header,
        },
        HunkMark {
            row: 3,
            end_row: 3,
            anchor: 3,
            added: vec!["inserted".into()],
            stale: false,
            current: false,
            header: Vec::new(),
        },
        HunkMark {
            row: 5,
            end_row: 6,
            anchor: 5,
            added: Vec::new(),
            stale: true,
            current: false,
            header: Vec::new(),
        },
    ];
    let barrier = || {
        engine.handle.eval_str("1").expect("a barrier");
    };
    let show = |marks: &[HunkMark]| {
        engine
            .handle
            .review_show(
                buf,
                marks,
                1,
                true,
                ReviewOpenTarget::Current,
                &view_core::native::mappings::default_review_lhs(),
            )
            .expect("a show");
        barrier();
    };
    let step = |title: &str, chunk: &str| {
        lua(chunk, vec![rmpv::Value::from(buf.0)]);
        barrier();
        let dump = lua(DUMP, vec![rmpv::Value::from(buf.0)]);
        println!("== {title}\n{}", dump.as_str().expect("a dump"));
    };
    show(&marks);
    step("section 1", "");
    step(
        "section 2: two lines inserted above every hunk",
        "vim.api.nvim_buf_set_lines(..., 0, 0, false, { 'a', 'b' })",
    );
    step(
        "the two lines taken out again, a :vnew beside, the review window at 36",
        "vim.api.nvim_buf_set_lines(..., 0, 2, false, {})
vim.cmd('vnew') vim.cmd('wincmd p') vim.api.nvim_win_set_width(0, 36)",
    );
    step("at 22", "vim.api.nvim_win_set_width(0, 22)");
    step("at 15", "vim.api.nvim_win_set_width(0, 15)");
    step("after :only", "vim.cmd('only')");
    step(
        "a :vsplit of the review, the new window at 24",
        "vim.cmd('vsplit') vim.api.nvim_win_set_width(0, 24)",
    );
    step(
        "the 24-column window closed",
        "vim.api.nvim_win_close(0, true)",
    );
    lua(
        "vim.api.nvim_buf_set_lines(..., 0, -1, false, { 'only' })",
        vec![rmpv::Value::from(buf.0)],
    );
    show(&[HunkMark {
        row: 40,
        end_row: 41,
        anchor: 40,
        added: vec!["late".into()],
        stale: false,
        current: true,
        header: vec![LegendFit {
            width: 8,
            rows: vec!["hunk 1/1".into()],
        }],
    }]);
    step(
        "section 3: the buffer cut to one line, a mark naming row 40",
        "",
    );
}
