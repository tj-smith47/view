// see `crates/view-core/src/update/tests.rs` on why a sibling test module
// carries the whole-file attribute the `#[cfg(test)] mod fit_tests;` line
// already implies
#![cfg(test)]
#![allow(clippy::duplicated_attributes)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Every text line a native overlay, a toast or a labelled edge draws, at
//! every width from the narrowest panel up, at two heights, framed and in a
//! tile: prose wraps between words or ends in the truncation mark, the mark
//! never sits against a word that is whole, a right column stays whole
//! while it fits, and a key legend keeps its way out.

use std::path::PathBuf;

use super::*;
use view_core::events::UiEvent;
use view_core::grid::GridOp;
use view_core::model::Model;
use view_core::msg::Msg;
use view_core::native::ai_event::{AiEvent, Cost, ToolCallStatus};
use view_core::native::ai_panel::{
    AiPanelState, DiffReviewState, PermissionPrompt, TranscriptRole,
};
use view_core::native::geometry::interior_text_width;
use view_core::native::supervision::{SinceStamp, WedgeKind};
use view_core::native::text::{text_width, TRUNCATION_MARK};
use view_core::native::views::{
    PaletteRow, PaletteView, PickerView, PromptView, StatuslineView, TreeRow, TreeView,
};
use view_core::update::update;

/// The narrowest a framed overlay is drawn at: the agent panel's smallest
/// share of an 80-column terminal.
const NARROWEST: u16 = 12;

const QUESTION: &str = "Permission requested for Edit crates/view-core/src/native/fleet.rs";
const PROSE: &str = "The change renames the helper and moves its callers over in one pass";
const STAT: &str = "view-ai-stub-diff.txt +1 -1";
const LONG_PATH: &str = "crates/view-surface/src/overlay/fleet.rs";
const NOTICE: &str =
    "Saved /root/.claude/tmp/s7/caps/proj/view-ai-stub-diff.txt and reloaded the buffer";

/// One surface drawn with text longer than its rows.
struct Member {
    name: &'static str,
    shape: Shape,
    /// Every string the surface was built from.
    source: Vec<String>,
    /// The narrowest row's text cells, from the cells the surface has.
    slot: fn(u16) -> u16,
    /// A right column that ends `.1` rows whole wherever it fits beside a
    /// cell of its left column and the gap.
    right: Option<(&'static str, usize)>,
    /// What a legend on the surface keeps at every width.
    way_out: Vec<String>,
}

enum Shape {
    /// An overlay laid out by [`rows`] or [`unframed_rows`].
    Layer {
        kind: LayerKind,
        /// Whether the rows carry a preview column after the list's own.
        preview: bool,
    },
    /// Rows drawn by some other painter, already cut to their box.
    Drawn(Vec<String>),
    /// The labelled bottom edge of a framed overlay.
    Edge(LayerKind),
}

fn usage(model: &mut Model) -> String {
    let event = AiEvent::UsageUpdated {
        used: 123_456,
        size: 200_000,
        cost: Some(Cost {
            amount: 0.42,
            currency: "USD".to_string(),
        }),
    };
    let _ = update(model, Msg::Ai(event));
    model
        .ai_panel()
        .usage
        .as_ref()
        .expect("the update recorded the usage")
        .render()
}

/// The agent panel's conversation with a second agent behind it, so the
/// hint naming the list shows, with every header row it can carry.
fn conversation(width: u16, height: u16) -> Member {
    let mut model = Model::with_term_size(120, 40);
    model.fleet_mut().set_enabled(true);
    let _ = model.fleet_mut().add(AiPanelState::new());
    let usage = usage(&mut model);
    let panel = model.ai_panel_mut();
    panel.set_workspace(PathBuf::from("/w"), None);
    let review = |id, hunks| {
        DiffReviewState::new(
            id,
            PathBuf::from("/w/view-ai-stub-diff.txt"),
            hunks,
            Vec::new(),
        )
    };
    panel.pending_diff = Some(review(1, 1));
    panel.pending_diff_next = Some(review(2, 2));
    panel
        .transcript
        .append_or_extend(Some("m1"), PROSE, TranscriptRole::Agent);
    panel.transcript.upsert_tool_call(
        "c1".to_string(),
        "Edit view-ai-stub-diff.txt".to_string(),
        ToolCallStatus::Completed,
        Some(vec![STAT.to_string()]),
    );
    let view = crate::agent_panel_view(&model, height, width, true);
    assert!(!view.usage.is_empty(), "the panel draws its usage row");
    let mut source = vec![
        "Review view-ai-stub-diff.txt: hunk 1/0, 0 open".to_string(),
        "view-ai-stub-diff.txt is queued and opens when this review ends".to_string(),
        PROSE.to_string(),
        STAT.to_string(),
        "Edit view-ai-stub-diff.txt".to_string(),
        usage,
    ];
    source.extend(view.hint.iter().map(|row| line_text(row)));
    Member {
        name: "agent panel",
        shape: Shape::Layer {
            kind: LayerKind::Ai(view),
            preview: false,
        },
        source,
        // a transcript row spends a list marker and an entry mark
        slot: |cells| cells.saturating_sub(4),
        right: None,
        way_out: Vec::new(),
    }
}

/// The same panel with a crash banner and a question waiting.
fn crashed_and_asking(width: u16, height: u16) -> Member {
    let mut model = Model::with_term_size(120, 40);
    model.ai_panel_mut().local_error = Some("the agent exited with status 1".to_string());
    model.ai_panel_mut().pending_permission = Some(PermissionPrompt::new(
        1,
        "c1",
        Some("Edit crates/view-core/src/native/fleet.rs".to_string()),
        None,
        vec![],
    ));
    let view = crate::agent_panel_view(&model, height, width, true);
    let mut source: Vec<String> = view.local_error.iter().map(|row| line_text(row)).collect();
    source.extend(view.pending_permission.iter().map(|row| line_text(row)));
    Member {
        name: "agent panel, crashed and asking",
        shape: Shape::Layer {
            kind: LayerKind::Ai(view),
            preview: false,
        },
        source,
        slot: |cells| cells.saturating_sub(4),
        right: None,
        // the question's legend: a tall enough panel keeps it, a short one
        // gives its rows to the crash banner
        way_out: if height > 8 {
            vec!["<Esc> cancels".to_string()]
        } else {
            Vec::new()
        },
    }
}

/// The agent list with a waiting agent whose question names a long path.
fn agent_list(width: u16, height: u16) -> Member {
    let mut model = Model::with_term_size(120, 40);
    model.fleet_mut().set_enabled(true);
    let mut asking = AiPanelState::new();
    asking.pending_permission = Some(PermissionPrompt::new(
        1,
        "c1",
        Some("Edit crates/view-core/src/native/fleet.rs".to_string()),
        None,
        Vec::new(),
    ));
    let _ = model.fleet_mut().add(asking);
    let top = model.agent_rows()[0].id;
    model.fleet_mut().list_open(top);
    let view = crate::agent_panel_view(&model, height, width, true);
    Member {
        name: "agent list",
        shape: Shape::Layer {
            kind: LayerKind::Ai(view),
            preview: false,
        },
        source: vec![QUESTION.to_string(), fleet::LIST_KEYS.join("  ")],
        slot: |cells| cells.saturating_sub(LIST_MARKER_COLS),
        right: None,
        way_out: fleet::LIST_KEYS
            .last()
            .map(|key| (*key).to_string())
            .into_iter()
            .collect(),
    }
}

fn picker(preview: bool) -> Member {
    let mut view = PickerView::new("Files")
        .with_query("overlay fleet")
        .with_rows(vec![LONG_PATH.to_string(), "src/lib.rs".to_string()])
        .with_selected(0);
    if preview {
        view.preview = vec![
            "fn a_long_line_of_code_that_runs_past_the_preview() { body }".to_string(),
            "let x = 1;".to_string(),
        ]
        .into();
    }
    Member {
        name: if preview {
            "picker with a preview"
        } else {
            "picker"
        },
        shape: Shape::Layer {
            kind: LayerKind::Picker(view),
            preview,
        },
        source: vec![LONG_PATH.to_string(), "overlay fleet".to_string()],
        slot: |cells| cells.saturating_sub(LIST_MARKER_COLS),
        right: None,
        way_out: Vec::new(),
    }
}

fn toasts(term_width: u16, term_height: u16, wedge: bool) -> Member {
    let mut model = Model::new();
    let mut surfaces = view_core::native::ext::shipped_multigrid();
    surfaces.push(view_core::native::ext::Ext::Tabline);
    model.attach_surfaces(surfaces);
    model.engine.apply_grid(GridOp::Resize {
        width: term_width,
        height: term_height,
    });
    model.engine.apply_grid(GridOp::CursorGoto {
        row: term_height.saturating_sub(1),
        col: 0,
    });
    let _ = model
        .engine
        .messages
        .resolve_startup_hold(view_core::native::toast::HoldOutcome::Release);
    let (text, way_out) = if wedge {
        let kind = WedgeKind::ReadSide;
        let banner = kind.banner(SinceStamp::default()).join("\n");
        let _ = model.engine.messages.set_native_condition(Some(&banner));
        (banner, kind.banner_keys())
    } else {
        let _ = update(
            &mut model,
            Msg::Redraw(vec![UiEvent::MsgShow {
                kind: "echomsg".into(),
                content: vec![(0, NOTICE.into())],
                replace_last: false,
            }]),
        );
        (NOTICE.to_string(), String::new())
    };
    let rows: Vec<String> = crate::render(&model)
        .layers
        .iter()
        .filter_map(|layer| match &layer.kind {
            LayerKind::Toast { lines, .. } => Some(lines.iter().map(|l| line_text(l))),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(!rows.is_empty(), "a toast is drawn at {term_width}");
    Member {
        name: if wedge { "wedge banner" } else { "notice" },
        shape: Shape::Drawn(rows),
        source: text.lines().map(str::to_string).collect(),
        slot: |cells| cells,
        right: None,
        way_out: if wedge { vec![way_out] } else { Vec::new() },
    }
}

fn population(width: u16, height: u16) -> Vec<Member> {
    vec![
        conversation(width, height),
        crashed_and_asking(width, height),
        agent_list(width, height),
        picker(false),
        picker(true),
        Member {
            name: "palette",
            shape: Shape::Layer {
                kind: LayerKind::Palette(
                    PaletteView::new("Commands")
                        .with_query("toggle")
                        .with_rows(vec![
                            PaletteRow::new(PROSE).with_binding("<leader>tw"),
                            PaletteRow::new("Toggle wrap").with_binding("<leader>tw"),
                        ])
                        .with_selected(0),
                ),
                preview: false,
            },
            source: vec![
                PROSE.to_string(),
                "Toggle wrap".to_string(),
                "<leader>tw".to_string(),
            ],
            slot: |cells| cells.saturating_sub(LIST_MARKER_COLS),
            right: Some(("<leader>tw", 2)),
            way_out: Vec::new(),
        },
        Member {
            name: "prompt",
            shape: Shape::Layer {
                kind: LayerKind::Prompt(PromptView::new("Rename", PROSE).with_choices(vec![
                    "Yes, rename every caller".to_string(),
                    "No".to_string(),
                ])),
                preview: false,
            },
            source: vec![PROSE.to_string(), "Yes, rename every caller".to_string()],
            slot: |cells| cells.saturating_sub(LIST_MARKER_COLS),
            right: None,
            way_out: Vec::new(),
        },
        Member {
            name: "tree",
            shape: Shape::Layer {
                kind: LayerKind::Tree(
                    TreeView::new("Files")
                        .with_rows(vec![
                            TreeRow::dir(0, "crates", true),
                            TreeRow::leaf(1, "a file with a long name in it.rs"),
                        ])
                        .with_footer("the listing was cut at ten thousand entries"),
                ),
                preview: false,
            },
            source: vec![
                "a file with a long name in it.rs".to_string(),
                "the listing was cut at ten thousand entries".to_string(),
            ],
            // the marker, one level of indent and the row's opening glyphs
            slot: |cells| cells.saturating_sub(6),
            right: None,
            way_out: Vec::new(),
        },
        Member {
            name: "statusline",
            shape: Shape::Layer {
                kind: LayerKind::Statusline(StatuslineView::new(
                    "NORMAL main",
                    "crates/view-surface/src/overlay.rs",
                    "utf-8 rust 12:4",
                )),
                preview: false,
            },
            source: vec![
                "NORMAL main".to_string(),
                "crates/view-surface/src/overlay.rs".to_string(),
                "utf-8 rust 12:4".to_string(),
            ],
            slot: |cells| cells,
            right: Some(("utf-8 rust 12:4", 1)),
            way_out: Vec::new(),
        },
        Member {
            name: "labelled bottom edge",
            shape: Shape::Edge(LayerKind::Stream(PaletteView::new("page").with_edge(vec![
                vec![Span::plain("insert")],
                vec![Span::plain("https://example.com/a/page with a title in it")],
            ]))),
            source: vec![
                "insert".to_string(),
                "https://example.com/a/page with a title in it".to_string(),
            ],
            slot: |cells| cells,
            right: None,
            way_out: Vec::new(),
        },
    ]
}

/// Why `row` breaks the rule, given the words the surface was built from
/// and the narrowest text slot a row of it has, or `None` when it keeps
/// it: its last word cut short with no mark, the mark against a word that
/// is whole, or its first word the rest of one the row above cut. A word
/// wider than the slot has nowhere to break but a cell, and is left alone.
fn violation(row: &str, words: &[&str], slot: u16) -> Option<String> {
    // the selection marker and the composer's prompt mark
    let row = row.strip_prefix('>').unwrap_or(row);
    let tokens: Vec<&str> = row.split(' ').filter(|token| !token.is_empty()).collect();
    let fits = |word: &&&str| text_width(word) <= slot;
    let longer = |stem: &str| {
        words
            .iter()
            .any(|word| word.len() > stem.len() && word.starts_with(stem))
    };
    for token in &tokens {
        let Some(stem) = token.strip_suffix(TRUNCATION_MARK) else {
            continue;
        };
        if !stem.is_empty() && words.contains(&stem) && !longer(stem) {
            return Some(format!("{token:?} marks the whole word {stem:?} as cut"));
        }
    }
    let whole = |token: &str| {
        token.ends_with(TRUNCATION_MARK)
            || words.contains(&token)
            || words
                .iter()
                .any(|word| text_width(word) > slot && word.contains(token))
    };
    if let Some(last) = tokens.last().filter(|last| !whole(last)) {
        if let Some(word) = words
            .iter()
            .filter(fits)
            .find(|word| word.starts_with(last))
        {
            return Some(format!("{last:?} is a raw cut of {word:?}"));
        }
    }
    if let Some(first) = tokens.first().filter(|first| !whole(first)) {
        if let Some(word) = words.iter().filter(fits).find(|word| word.ends_with(first)) {
            return Some(format!("{first:?} is the rest of a split {word:?}"));
        }
    }
    None
}

/// The text rows of `member` drawn `width` by `height`, frame and padding
/// trimmed, and the cells a row of it holds.
fn drawn(member: &Member, width: u16, height: u16, framed: bool) -> Option<(Vec<String>, u16)> {
    let trim = |line: &str| line.trim_matches(|c| c == '│' || c == ' ').to_string();
    match &member.shape {
        Shape::Layer { kind, preview } => {
            // the agent panel's rows are wrapped for a framed panel of this
            // width wherever it is drawn
            let wrapped = framed || matches!(kind, LayerKind::Ai(_));
            let cells = if wrapped {
                interior_text_width(width)
            } else {
                width
            };
            let laid = if framed {
                rows(width, height, kind, BorderSet::ROUNDED)
            } else {
                unframed_rows(width, height, kind, BorderSet::ROUNDED)
            };
            let skip = usize::from(framed);
            let mut texts: Vec<String> = laid
                .lines
                .iter()
                .skip(skip)
                .take(laid.lines.len().saturating_sub(2 * skip))
                .map(|line| trim(&line_text(line)))
                .collect();
            let mut cells = cells;
            if let (true, LayerKind::Picker(view)) = (*preview, kind) {
                cells = picker_list_width(view, cells);
                // the preview is file content, cut raw, and read apart
                for text in &mut texts {
                    let list = text.split('│').next().unwrap_or_default().trim_end();
                    *text = list.to_string();
                }
            }
            Some((texts, cells))
        }
        Shape::Drawn(texts) => {
            let cells = texts.iter().map(|t| text_width(t)).max().unwrap_or(0);
            Some((texts.clone(), cells))
        }
        Shape::Edge(kind) if framed => {
            let laid = rows(width, height, kind, BorderSet::ROUNDED);
            let edge = line_text(laid.lines.last()?);
            let label = edge
                .trim_matches(|c| matches!(c, '╰' | '╯' | '─' | ' '))
                .to_string();
            let (first, last) = title_cells(width);
            Some((vec![label], last.saturating_add(1).saturating_sub(first)))
        }
        Shape::Edge(_) => None,
    }
}

#[test]
fn no_overlay_line_is_cut_mid_word_or_loses_its_way_out() {
    let mut failures = Vec::new();
    for width in (NARROWEST..=40).chain([50, 60, 90]) {
        for height in [40, 8] {
            let mut members = population(width, height);
            // a toast's column is a share of the terminal, so the terminal
            // is what narrows it
            let term = width.saturating_mul(2).max(24);
            members.push(toasts(term, height.max(12), false));
            members.push(toasts(term, height.max(12), true));
            for framed in [true, false] {
                for member in &members {
                    let Some((texts, cells)) = drawn(member, width, height, framed) else {
                        continue;
                    };
                    let at = format!(
                        "{} at {width}x{height}{}",
                        member.name,
                        if framed { "" } else { " in a tile" }
                    );
                    let slot = (member.slot)(cells);
                    let words: Vec<&str> = member
                        .source
                        .iter()
                        .flat_map(|line| line.split(' '))
                        .filter(|word| !word.is_empty())
                        .collect();
                    for row in &texts {
                        if let Some(why) = violation(row, &words, slot) {
                            failures.push(format!("{at}: {row:?}: {why}"));
                        }
                    }
                    if let Some((right, count)) = member.right {
                        let room = text_width(right).saturating_add(2);
                        let ending = texts.iter().filter(|row| row.ends_with(right)).count();
                        if (member.slot)(cells) >= room && ending < count {
                            failures.push(format!("{at}: {right:?} was cut: {texts:?}"));
                        }
                    }
                    let joined = texts
                        .join(" ")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    for way_out in &member.way_out {
                        let way_out = way_out.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !joined.contains(&way_out) {
                            failures.push(format!("{at}: lost {way_out:?}: {texts:?}"));
                        }
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A preview line of file content longer than its column is cut raw: no
/// mark, and the matched line keeps its style to the column's last cell.
#[test]
fn a_preview_line_is_cut_raw_and_keeps_its_style() {
    let mut view = PickerView::new("Files")
        .with_rows(vec!["a.rs".to_string()])
        .with_selected(0);
    view.preview =
        vec!["fn a_long_line_of_code_that_runs_past_the_preview() {}".to_string()].into();
    view.preview_line = Some(0);
    let laid = rows(60, 6, &LayerKind::Picker(view), BorderSet::ROUNDED);
    let row = &laid.lines[1];
    assert!(!line_text(row).contains(TRUNCATION_MARK), "{row:?}");
    let last = row
        .iter()
        .rev()
        .find(|span| !span.text.contains('│') && !span.text.trim().is_empty())
        .expect("the preview draws text");
    assert_eq!(last.role, StyleRole::Match, "{row:?}");
}

/// A row that loses its right column keeps its left whole with no mark;
/// one that keeps it cuts the left and marks it.
#[test]
fn a_split_row_keeps_its_right_column_or_drops_it_whole() {
    let line = Line::Split(
        vec![Span::plain("Toggle wrap")],
        vec![Span::plain("<leader>tw")],
    );
    let at = |width| line_text(&fit(&line, width, BorderSet::ROUNDED));
    assert_eq!(at(11), "Toggle wrap");
    assert_eq!(at(12), "\u{2026} <leader>tw");
    assert_eq!(at(13), "T\u{2026} <leader>tw");
    assert_eq!(at(18), "Toggl\u{2026}  <leader>tw");
    assert_eq!(at(19), "Toggle \u{2026} <leader>tw");
    assert_eq!(at(22), "Toggle wrap <leader>tw");
    let spread = Line::Spread(
        vec![Span::plain("NORMAL main")],
        vec![Span::plain("crates/view-surface/src/overlay.rs")],
        vec![Span::plain("utf-8 rust 12:4")],
    );
    let at = |width| line_text(&fit(&spread, width, BorderSet::ROUNDED));
    assert_eq!(at(12), "NORMAL main ");
    assert_eq!(at(30), "NORMAL main c\u{2026} utf-8 rust 12:4");
}

/// A long query keeps its end on the prompt row, with a cell left for the
/// caret.
#[test]
fn a_long_query_keeps_its_end_in_view() {
    let query = "crates/view-surface/src/overlay/fleet.rs";
    let view = PickerView::new("Files").with_query(query);
    let laid = rows(24, 6, &LayerKind::Picker(view), BorderSet::ROUNDED);
    let prompt = line_text(&laid.lines[1]);
    assert_eq!(prompt, "│ > …overlay/fleet.rs  │", "{prompt:?}");
    let shown = shown_query(query, interior_text_width(24));
    assert_eq!(text_width(&shown), interior_text_width(24) - 3);
    assert!(shown.ends_with("fleet.rs"));
}
