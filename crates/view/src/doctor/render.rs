//! The report as the text a terminal prints.

use view_core::native::text::text_width;

use super::{Report, Section, Seen, Verdict};

/// Every verdict, from fine to broken.
const VERDICTS: [Verdict; 4] = [Verdict::Ok, Verdict::Note, Verdict::Warn, Verdict::Problem];

/// The width of the verdict column, the width of its longest mark.
const MARK_WIDTH: usize = {
    let mut widest = 0;
    let mut at = 0;
    while at < VERDICTS.len() {
        let width = mark(VERDICTS[at]).len();
        if width > widest {
            widest = width;
        }
        at += 1;
    }
    widest
};

/// The column a row's label starts in when its section has a row with a
/// verdict, where its hint starts too.
const LABEL_COLUMN: usize = 2 + MARK_WIDTH + 2;

/// The column a row's label starts in when no row of its section carries a
/// verdict.
const BARE_COLUMN: usize = 2;

/// The width hints and notes wrap at.
const LINE_WIDTH: usize = 80;

/// The mark a verdict prints as.
const fn mark(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Ok => "ok",
        Verdict::Note => "note",
        Verdict::Warn => "warn",
        Verdict::Problem => "PROBLEM",
    }
}

/// `report` as plain text: its title, each section under its own title with
/// one line per row, each hint under its row with the row's command under
/// that, the section's note under its last row, and a last line counting
/// the warnings and problems and naming the rows that carry them. Labels
/// line up within a section, and so do the values of the rows that carry a
/// source or a `predicted` after them, and the `predicted` after a source.
/// Hints and notes wrap at 80 columns; values and commands are never
/// wrapped.
#[must_use]
pub(crate) fn text(report: &Report) -> String {
    let mut out = format!("{}\n\n", report.title);
    for section in &report.sections {
        out.push_str(&section.title);
        out.push('\n');
        push_section(&mut out, section);
        out.push('\n');
    }
    out.push_str(&summary(report));
    out.push('\n');
    out
}

/// `section`'s rows, hints and note, each line ending in a newline.
fn push_section(out: &mut String, section: &Section) {
    let indent = if section.rows.iter().any(|row| row.verdict.is_some()) {
        LABEL_COLUMN
    } else {
        BARE_COLUMN
    };
    let label_width = widest(section.rows.iter().map(|row| &row.label));
    let value_width = widest(
        section
            .rows
            .iter()
            .filter(|row| row.source.is_some() || row.seen == Seen::Predicted)
            .map(|row| &row.value),
    );
    let source_width = widest(
        section
            .rows
            .iter()
            .filter(|row| row.seen == Seen::Predicted)
            .filter_map(|row| row.source.as_ref()),
    );
    for row in &section.rows {
        view_core::voice::assert_doctor(&row.value);
        row.hint
            .iter()
            .for_each(|hint| view_core::voice::assert_doctor(hint));
        let mut line = match row.verdict {
            Some(verdict) => format!("  {}  ", pad(mark(verdict), MARK_WIDTH)),
            None => " ".repeat(indent),
        };
        line.push_str(&pad(shown(&row.label), label_width));
        line.push_str("  ");
        let value = shown(&row.value);
        match (&row.source, row.seen) {
            (source, Seen::Predicted) => {
                line.push_str(&pad(value, value_width));
                line.push_str("  ");
                if source_width > 0 {
                    line.push_str(&pad(
                        shown(source.as_deref().unwrap_or_default()),
                        source_width,
                    ));
                    line.push_str("  ");
                }
                line.push_str("predicted");
            }
            (Some(source), Seen::Observed) => {
                line.push_str(&pad(value, value_width));
                line.push_str("  ");
                line.push_str(shown(source));
            }
            (None, Seen::Observed) => line.push_str(value),
        }
        out.push_str(line.trim_end());
        out.push('\n');
        if let Some(hint) = &row.hint {
            push_wrapped(out, hint, indent);
        }
        if let Some(command) = &row.command {
            push_indented(out, shown(command), indent + 2);
        }
    }
    if let Some(note) = &section.note {
        view_core::voice::assert_doctor(note);
        push_wrapped(out, note, indent);
    }
}

/// `text` as the report prints it: `set` in place of a text holding a
/// character `view_core::printable::withheld` names, so a value taken from
/// the environment or a config file can neither forge a line, colour the
/// report nor reverse its reading order.
fn shown(text: &str) -> &str {
    if text.chars().any(view_core::printable::withheld) {
        "set"
    } else {
        text
    }
}

/// The display width of the widest of `texts`, as they print.
fn widest<'a>(texts: impl Iterator<Item = &'a String>) -> usize {
    texts.map(|text| width(shown(text))).max().unwrap_or(0)
}

/// How many terminal columns `text` takes.
fn width(text: &str) -> usize {
    usize::from(text_width(text))
}

/// `text` followed by the spaces that bring it to `columns` wide.
fn pad(text: &str, columns: usize) -> String {
    format!("{text}{}", " ".repeat(columns.saturating_sub(width(text))))
}

/// `text` as lines `indent` columns in that end by column 80, broken
/// between words. A word wider than the room is left whole on a line of
/// its own.
fn push_wrapped(out: &mut String, text: &str, indent: usize) {
    let room = LINE_WIDTH.saturating_sub(indent);
    let mut line = String::new();
    for word in text.split_whitespace().map(shown) {
        if !line.is_empty() && width(&line) + 1 + width(word) > room {
            push_indented(out, &line, indent);
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        push_indented(out, &line, indent);
    }
}

/// `line` after `indent` spaces, ending in a newline.
fn push_indented(out: &mut String, line: &str, indent: usize) {
    out.push_str(&" ".repeat(indent));
    out.push_str(line);
    out.push('\n');
}

/// The last line: how many rows are warnings and problems, in that order,
/// each count above zero followed by the `Section: label` of its rows.
fn summary(report: &Report) -> String {
    format!(
        "{}, {}",
        tally(report, Verdict::Warn, "warning"),
        tally(report, Verdict::Problem, "problem")
    )
}

/// `3 warnings (Terminal: tmux, …)` for the rows carrying `verdict`, or
/// `0 warnings` when none does.
fn tally(report: &Report, verdict: Verdict, noun: &str) -> String {
    let named: Vec<String> = report
        .sections
        .iter()
        .flat_map(|section| {
            section
                .rows
                .iter()
                .filter(move |row| row.verdict == Some(verdict))
                .map(move |row| format!("{}: {}", section.title, shown(&row.label)))
        })
        .collect();
    let counted = format!("{} {}", named.len(), plural(named.len(), noun));
    if named.is_empty() {
        counted
    } else {
        format!("{counted} ({})", named.join(", "))
    }
}

/// `noun` as the count `n` takes it.
fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        noun.to_owned()
    } else {
        format!("{noun}s")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::{Path, PathBuf};

    use super::super::Row;
    use super::*;

    fn row(verdict: Option<Verdict>, label: &str, value: &str) -> Row {
        Row {
            label: label.to_owned(),
            value: value.to_owned(),
            source: None,
            hint: None,
            command: None,
            verdict,
            seen: Seen::Observed,
        }
    }

    fn ok(label: &str, value: &str) -> Row {
        row(Some(Verdict::Ok), label, value)
    }

    fn from(row: Row, source: &str) -> Row {
        Row {
            source: Some(source.to_owned()),
            ..row
        }
    }

    fn command(row: Row, command: &str) -> Row {
        Row {
            command: Some(command.to_owned()),
            ..row
        }
    }

    #[test]
    fn a_command_prints_whole_on_its_own_line_two_columns_past_the_hint() {
        let long = format!(
            "view --nvim-bin /opt/{}/nvim",
            "very-long-directory".repeat(4)
        );
        let missing = Row {
            hint: Some(
                "--nvim-bin names a file that is not there; correct the path, or leave it out \
                 to run nvim from PATH:"
                    .to_owned(),
            ),
            ..command(row(Some(Verdict::Problem), "editor", "/x not found"), &long)
        };
        let out = lines(&one_section(vec![missing]));
        let indent = " ".repeat(LABEL_COLUMN);
        assert_eq!(
            out[4..7],
            [
                format!(
                    "{indent}--nvim-bin names a file that is not there; correct the path, or leave"
                ),
                format!("{indent}it out to run nvim from PATH:"),
                format!("{indent}  {long}"),
            ],
            "{out:#?}"
        );
        let bare = lines(&report_of(vec![section(
            "Try",
            vec![command(
                row(None, "view without your config:", ""),
                "view --clean",
            )],
        )]));
        assert_eq!(
            bare[3..5],
            ["  view without your config:", "    view --clean"]
        );
    }

    fn section(title: &str, rows: Vec<Row>) -> Section {
        Section {
            title: title.to_owned(),
            rows,
            note: None,
        }
    }

    fn report_of(sections: Vec<Section>) -> Report {
        Report {
            title: "view doctor".to_owned(),
            sections,
        }
    }

    fn one_section(rows: Vec<Row>) -> Report {
        report_of(vec![section("Engine", rows)])
    }

    fn lines(report: &Report) -> Vec<String> {
        text(report).lines().map(str::to_owned).collect()
    }

    /// The display column `needle` starts at in `line`.
    fn column(line: &str, needle: &str) -> usize {
        usize::from(view_core::native::text::text_width(
            &line[..line.find(needle).unwrap()],
        ))
    }

    #[test]
    fn a_predicted_row_says_so_and_an_observed_one_does_not() {
        let predicted = Row {
            seen: Seen::Predicted,
            ..ok("layout", "multigrid")
        };
        let out = lines(&one_section(vec![ok("editor", "nvim"), predicted]));
        let editor = out.iter().find(|l| l.contains("editor")).unwrap();
        let layout = out.iter().find(|l| l.contains("layout")).unwrap();
        assert!(!editor.contains("predicted"), "{out:#?}");
        assert!(layout.ends_with("  predicted"), "{out:#?}");
    }

    #[test]
    fn a_hint_is_printed_under_its_row() {
        let hinted = Row {
            hint: Some("tmux set -s set-clipboard on".to_owned()),
            ..row(Some(Verdict::Warn), "tmux", "set-clipboard is external")
        };
        let out = lines(&one_section(vec![hinted, ok("cell size", "10x20")]));
        let at = out.iter().position(|l| l.contains("tmux  ")).unwrap();
        assert_eq!(
            out[at + 1],
            format!("{}tmux set -s set-clipboard on", " ".repeat(LABEL_COLUMN)),
            "{out:#?}"
        );
        assert!(out[at + 2].contains("cell size"), "{out:#?}");
    }

    #[test]
    fn a_note_is_printed_under_the_last_row_at_the_label_column() {
        let mut report = report_of(vec![
            section("Engine", vec![ok("a", "1"), ok("b", "2")]),
            section(
                "Try",
                vec![row(None, "view --clean", "without your config")],
            ),
        ]);
        report.sections[0].note = Some("about the engine".to_owned());
        report.sections[1].note = Some("about trying".to_owned());
        let out = lines(&report);
        assert_eq!(out[4], "  ok       b  2", "{out:#?}");
        assert_eq!(
            out[5],
            format!("{}about the engine", " ".repeat(LABEL_COLUMN))
        );
        assert_eq!(out[6], "");
        assert_eq!(out[7], "Try");
        assert_eq!(out[8], "  view --clean  without your config");
        assert_eq!(out[9], "  about trying", "{out:#?}");
    }

    #[test]
    fn the_last_line_counts_warnings_and_problems_and_names_their_rows() {
        let last = |sections| lines(&report_of(sections)).last().cloned().unwrap();
        let warn = |label| row(Some(Verdict::Warn), label, "x");
        let problem = |label| row(Some(Verdict::Problem), label, "x");
        assert_eq!(
            last(vec![section("Engine", vec![ok("a", "b")])]),
            "0 warnings, 0 problems"
        );
        assert_eq!(
            last(vec![
                section("Engine", vec![ok("editor", "nvim")]),
                section("Terminal", vec![ok("sync", "true"), warn("tmux")]),
            ]),
            "1 warning (Terminal: tmux), 0 problems"
        );
        assert_eq!(
            last(vec![
                section("Engine", vec![problem("editor")]),
                section("Terminal", vec![warn("tmux"), ok("sync", "true")]),
                section(
                    "Media",
                    vec![warn("sound"), row(Some(Verdict::Note), "libmpv", "x")]
                ),
            ]),
            "2 warnings (Terminal: tmux, Media: sound), 1 problem (Engine: editor)"
        );
        assert_eq!(
            last(vec![section("Engine", vec![problem("a"), problem("c")])]),
            "0 warnings, 2 problems (Engine: a, Engine: c)"
        );
    }

    #[test]
    fn every_verdict_prints_its_mark_and_a_suggestion_prints_none() {
        let mut report = one_section(vec![
            row(Some(Verdict::Ok), "a", "1"),
            row(Some(Verdict::Note), "b", "2"),
            row(Some(Verdict::Warn), "c", "3"),
            row(Some(Verdict::Problem), "d", "4"),
        ]);
        report.sections.push(section(
            "Try",
            vec![row(None, "view --clean", "view without your config")],
        ));
        let out = lines(&report);
        assert_eq!(out[0], "view doctor");
        assert_eq!(out[1], "");
        assert_eq!(out[2], "Engine");
        assert_eq!(out[3], "  ok       a  1");
        assert_eq!(out[4], "  note     b  2");
        assert_eq!(out[5], "  warn     c  3");
        assert_eq!(out[6], "  PROBLEM  d  4");
        assert_eq!(out[7], "");
        assert_eq!(out[8], "Try");
        assert_eq!(out[9], "  view --clean  view without your config");
    }

    #[test]
    fn every_mark_fits_its_column() {
        for verdict in VERDICTS {
            assert!(mark(verdict).len() <= MARK_WIDTH, "{verdict:?}");
        }
        assert_eq!(MARK_WIDTH, "PROBLEM".len());
    }

    #[test]
    fn a_row_without_a_verdict_lines_up_with_the_rows_that_have_one() {
        let out = lines(&one_section(vec![
            ok("editor", "nvim"),
            row(None, "try", "view --clean"),
        ]));
        assert_eq!(out[3], "  ok       editor  nvim");
        assert_eq!(
            out[4],
            format!("{}try     view --clean", " ".repeat(LABEL_COLUMN)),
            "{out:#?}"
        );
    }

    #[test]
    fn labels_and_trailing_columns_line_up_within_a_section() {
        let predicted = Row {
            seen: Seen::Predicted,
            ..ok("layout", "multigrid")
        };
        let both = Row {
            seen: Seen::Predicted,
            ..from(ok("native.tree", "false"), "VIEW_NATIVE_TREE")
        };
        let out = lines(&one_section(vec![
            ok("keys.desktop_modifier", "super"),
            from(ok("ui.panes", "tiles"), "config file"),
            predicted,
            both,
        ]));
        // the label column is as wide as the longest label
        assert_eq!(column(&out[3], "super"), LABEL_COLUMN + 21 + 2);
        assert_eq!(column(&out[4], "tiles"), LABEL_COLUMN + 21 + 2);
        // the trailing column starts past the longest value that has one
        let trailing = LABEL_COLUMN + 21 + 2 + "multigrid".len() + 2;
        assert_eq!(column(&out[4], "config file"), trailing);
        assert_eq!(column(&out[6], "VIEW_NATIVE_TREE"), trailing);
        // `predicted` stands past the widest source of a predicted row,
        // whether or not its own row has a source
        let predicted = trailing + "VIEW_NATIVE_TREE".len() + 2;
        assert_eq!(column(&out[5], "predicted"), predicted, "{out:#?}");
        assert_eq!(column(&out[6], "predicted"), predicted, "{out:#?}");
        assert!(out.iter().all(|line| !line.ends_with(' ')), "{out:#?}");
    }

    #[test]
    fn columns_line_up_by_the_width_a_terminal_shows() {
        let accent = "cafe\u{301}";
        let out = lines(&one_section(vec![
            from(ok("file", "~/設定/view.toml"), "config file"),
            from(ok("ui.panes", "tiles"), "derived"),
            from(ok("名前", accent), "VIEW_NAME"),
        ]));
        let value = LABEL_COLUMN + "ui.panes".len() + 2;
        assert_eq!(column(&out[3], "~/"), value, "{out:#?}");
        assert_eq!(column(&out[4], "tiles"), value, "{out:#?}");
        assert_eq!(column(&out[5], accent), value, "{out:#?}");
        let trailing = value + "~/".len() + 2 * 2 + "/view.toml".len() + 2;
        assert_eq!(column(&out[3], "config file"), trailing, "{out:#?}");
        assert_eq!(column(&out[4], "derived"), trailing, "{out:#?}");
        assert_eq!(column(&out[5], "VIEW_NAME"), trailing, "{out:#?}");
    }

    #[test]
    fn widths_are_measured_per_section() {
        let report = report_of(vec![
            section("Engine", vec![ok("nvim on PATH", "/usr/bin/nvim")]),
            section("Remote", vec![ok("ssh", "/usr/bin/ssh")]),
        ]);
        let out = lines(&report);
        assert!(out.contains(&"  ok       nvim on PATH  /usr/bin/nvim".to_owned()));
        assert!(out.contains(&"  ok       ssh  /usr/bin/ssh".to_owned()));
    }

    /// `text` wrapped at `indent` as [`text`] prints a hint.
    fn wrapped(text: &str, indent: usize) -> Vec<String> {
        let mut out = String::new();
        push_wrapped(&mut out, text, indent);
        out.lines().map(str::to_owned).collect()
    }

    #[test]
    fn hints_and_notes_wrap_at_eighty_columns_under_the_label() {
        let report = sample();
        let texts: Vec<&String> = report
            .rows()
            .filter_map(|row| row.hint.as_ref())
            .chain(report.sections.iter().filter_map(|s| s.note.as_ref()))
            .collect();
        assert!(texts
            .iter()
            .any(|text| width(text) > LINE_WIDTH - LABEL_COLUMN));
        for text in texts {
            let out = wrapped(text, LABEL_COLUMN);
            let indent = " ".repeat(LABEL_COLUMN);
            for line in &out {
                assert!(width(line) <= LINE_WIDTH, "{out:#?}");
                assert!(line.starts_with(&indent), "{out:#?}");
                assert!(!line[LABEL_COLUMN..].starts_with(' '), "{out:#?}");
            }
            let words: Vec<&str> = out.iter().flat_map(|l| l.split_whitespace()).collect();
            assert_eq!(words.join(" "), *text);
        }
    }

    #[test]
    fn a_word_wider_than_the_room_is_left_whole_and_a_value_never_wraps() {
        let path = format!("/opt/{}/nvim", "very-long-directory".repeat(4));
        let out = wrapped(&format!("run {path} once"), LABEL_COLUMN);
        let indent = " ".repeat(LABEL_COLUMN);
        assert_eq!(
            out,
            [
                format!("{indent}run"),
                format!("{indent}{path}"),
                format!("{indent}once"),
            ]
        );
        let value = "word ".repeat(30);
        let out = lines(&one_section(vec![ok("long", value.trim_end())]));
        assert_eq!(out[3], format!("  ok       long  {}", value.trim_end()));
        assert_eq!(out[4], "");
    }

    /// A report shaped like the one a Linux machine prints with a release
    /// bundle, kitty inside tmux with passthrough off, a snap Chromium, mpv
    /// without libmpv, node present and the adapter never fetched.
    fn sample() -> Report {
        fn r(verdict: Verdict, label: &str, value: &str) -> Row {
            row(Some(verdict), label, value)
        }
        fn hinted(row: Row, hint: &str) -> Row {
            Row {
                hint: Some(hint.to_owned()),
                ..row
            }
        }
        fn predicted(row: Row) -> Row {
            Row {
                seen: Seen::Predicted,
                ..row
            }
        }
        use Verdict::{Note, Ok, Warn};
        let features = [
            "picker",
            "tree",
            "statusline",
            "notifications",
            "palette",
            "tabline",
        ]
        .map(|id| {
            let value = match id {
                "tree" => "off (VIEW_NATIVE_TREE)",
                "tabline" => "on (follows ui.panes)",
                _ => "on",
            };
            predicted(r(Ok, id, value))
        });
        Report {
            title: "view 0.1.0 doctor".to_owned(),
            sections: vec![
                Section {
                    note: Some(
                        "115 other keys are at their defaults: view doctor config lists them"
                            .to_owned(),
                    ),
                    ..section(
                        "Config",
                        vec![
                            r(Ok, "file", "~/.config/view/view.toml"),
                            from(r(Ok, "ui.panes", "tiles"), "config file"),
                            from(r(Ok, "native.tree", "false"), "VIEW_NATIVE_TREE"),
                            from(r(Ok, "keys.desktop_modifier", "super"), "derived"),
                        ],
                    )
                },
                section(
                    "Engine",
                    vec![
                        r(Ok, "editor", "~/.local/view/libexec/view/nvim (bundled)"),
                        r(
                            Ok,
                            "version",
                            "v0.12.4, the version this release was tested with",
                        ),
                        r(Note, "nvim on PATH", "/usr/bin/nvim, not used"),
                        r(Ok, "profile", "nvim (NVIM_APPNAME is unset)"),
                        predicted(r(Ok, "layout", "multigrid")),
                    ],
                ),
                section(
                    "Terminal",
                    vec![
                        r(Ok, "level", "standard (probed)"),
                        r(Ok, "sync", "true"),
                        r(Ok, "truecolor", "true"),
                        r(Ok, "kitty_kbd", "false"),
                        r(Ok, "unicode_boxes", "true"),
                        r(Ok, "kitty_graphics", "false"),
                        r(Ok, "picture_files", "false"),
                        r(Note, "pictures and video", "half blocks"),
                        hinted(
                            r(Warn, "tmux", "set-clipboard is external"),
                            "tmux set -s set-clipboard on",
                        ),
                    ],
                ),
                Section {
                    note: Some(
                        "a feature goes back to your plugins with its key under [native], \
                         e.g. native.picker = false"
                            .to_owned(),
                    ),
                    ..section("Features", features.to_vec())
                },
                section(
                    "AI",
                    vec![
                        r(Ok, "agent", "claude-code 0.81.2"),
                        hinted(
                            r(Note, "adapter", "not on this machine yet"),
                            "the first :View ai open downloads it and installs its packages \
                             with npm",
                        ),
                        r(Ok, "node", "/usr/bin/node"),
                        r(Ok, "npm", "/usr/bin/npm"),
                        r(Ok, "protocol", "ACP version 1"),
                    ],
                ),
                section(
                    "Media",
                    vec![
                        r(Ok, "player", "/usr/bin/mpv"),
                        r(Note, "libmpv", "not found: videos take the whole screen"),
                        hinted(
                            r(
                                Note,
                                "sound",
                                "pulse,alsa,oss,jack,sndio,sdl,openal \
                                 (no PipeWire server answered)",
                            ),
                            "[media] audio_output names the outputs to try",
                        ),
                    ],
                ),
                section(
                    "Browser",
                    vec![hinted(
                        r(Note, "browser", "/snap/bin/chromium is a snap package"),
                        "if the browser tile stays blank, set [browser] binary to a \
                         Chromium installed outside snap",
                    )],
                ),
                section("Remote", vec![r(Ok, "ssh", "/usr/bin/ssh")]),
                section(
                    "Try",
                    vec![
                        command(row(None, "view without your config:", ""), "view --clean"),
                        command(
                            row(None, "your config without view:", ""),
                            "~/.local/view/libexec/view/nvim",
                        ),
                        command(
                            row(
                                None,
                                "if a window is drawn in the wrong place (docs/multigrid.md):",
                                "",
                            ),
                            "view --single-grid",
                        ),
                    ],
                ),
            ],
        }
    }

    #[test]
    fn a_whole_report_prints_as_the_sample_shows() {
        assert_eq!(text(&sample()), SAMPLE);
    }

    /// [`sample`] as it prints.
    const SAMPLE: &str = r#"view 0.1.0 doctor

Config
  ok       file                   ~/.config/view/view.toml
  ok       ui.panes               tiles  config file
  ok       native.tree            false  VIEW_NATIVE_TREE
  ok       keys.desktop_modifier  super  derived
           115 other keys are at their defaults: view doctor config lists them

Engine
  ok       editor        ~/.local/view/libexec/view/nvim (bundled)
  ok       version       v0.12.4, the version this release was tested with
  note     nvim on PATH  /usr/bin/nvim, not used
  ok       profile       nvim (NVIM_APPNAME is unset)
  ok       layout        multigrid  predicted

Terminal
  ok       level               standard (probed)
  ok       sync                true
  ok       truecolor           true
  ok       kitty_kbd           false
  ok       unicode_boxes       true
  ok       kitty_graphics      false
  ok       picture_files       false
  note     pictures and video  half blocks
  warn     tmux                set-clipboard is external
           tmux set -s set-clipboard on

Features
  ok       picker         on                      predicted
  ok       tree           off (VIEW_NATIVE_TREE)  predicted
  ok       statusline     on                      predicted
  ok       notifications  on                      predicted
  ok       palette        on                      predicted
  ok       tabline        on (follows ui.panes)   predicted
           a feature goes back to your plugins with its key under [native], e.g.
           native.picker = false

AI
  ok       agent     claude-code 0.81.2
  note     adapter   not on this machine yet
           the first :View ai open downloads it and installs its packages with
           npm
  ok       node      /usr/bin/node
  ok       npm       /usr/bin/npm
  ok       protocol  ACP version 1

Media
  ok       player  /usr/bin/mpv
  note     libmpv  not found: videos take the whole screen
  note     sound   pulse,alsa,oss,jack,sndio,sdl,openal (no PipeWire server answered)
           [media] audio_output names the outputs to try

Browser
  note     browser  /snap/bin/chromium is a snap package
           if the browser tile stays blank, set [browser] binary to a Chromium
           installed outside snap

Remote
  ok       ssh  /usr/bin/ssh

Try
  view without your config:
    view --clean
  your config without view:
    ~/.local/view/libexec/view/nvim
  if a window is drawn in the wrong place (docs/multigrid.md):
    view --single-grid

1 warning (Terminal: tmux), 0 problems
"#;

    #[test]
    fn a_control_character_never_reaches_the_printed_text() {
        let planted = Row {
            hint: Some(
                "a hint \x1b]0;title\x07 here \u{202e}desrever\nPROBLEM  forged row".to_owned(),
            ),
            command: Some("run\x1b[2J".to_owned()),
            ..from(ok("label", "/opt/\x1b[31mred\nPROBLEM  forged"), "x\x7fy")
        };
        let printed = text(&one_section(vec![planted]));
        assert!(
            !printed.contains(['\x1b', '\x7f', '\u{202e}']),
            "{printed:?}"
        );
        assert!(
            printed
                .lines()
                .all(|line| !line.trim_start().starts_with("PROBLEM")),
            "{printed}"
        );
        let row = printed.lines().find(|line| line.contains("label")).unwrap();
        assert_eq!(
            row.split_whitespace().collect::<Vec<_>>(),
            ["ok", "label", "set", "set"]
        );
        assert!(
            printed.contains("a hint set here set PROBLEM forged row"),
            "{printed}"
        );
        assert!(printed.contains("\n             set\n"), "{printed}");
    }

    /// The first name in `code` that reads the process's environment, files,
    /// children, network, standard input or clock, or `None`.
    fn process_state_named(code: &str) -> Option<&'static str> {
        const SEGMENTS: [&str; 5] = ["env::", "fs::", "process::", "net::", "io::stdin"];
        const NAMES: [&str; 3] = ["SystemTime", "Instant", "Command"];
        const GROUPED: [&str; 5] = ["env", "fs", "process", "net", "time"];
        let found = |text: &str, word: &str, whole: bool| {
            text.match_indices(word).any(|(at, _)| {
                let before = text[..at].chars().next_back();
                let after = text[at + word.len()..].chars().next();
                !before.is_some_and(is_ident) && !(whole && after.is_some_and(is_ident))
            })
        };
        // the agent's command-line variant is the one `Command` that starts
        // no process, and it is exempt in that one spelling
        let named = |name: &str| {
            code.match_indices(name).any(|(at, _)| {
                let before = code[..at].chars().next_back();
                let after = code[at + name.len()..].chars().next();
                let variant = name == "Command" && code[..at].ends_with("AgentSpec::");
                !variant && !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
            })
        };
        SEGMENTS
            .into_iter()
            .find(|segment| found(code, segment, false))
            .or_else(|| NAMES.into_iter().find(|name| named(name)))
            .or_else(|| {
                grouped_std_uses(code)
                    .find_map(|group| GROUPED.into_iter().find(|name| found(group, name, true)))
            })
    }

    fn is_ident(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    /// The text inside each `std::{…}` group in `code`.
    fn grouped_std_uses(code: &str) -> impl Iterator<Item = &str> {
        code.match_indices("std::{").filter_map(move |(at, open)| {
            let body = &code[at + open.len()..];
            let mut depth = 1;
            let end = body.char_indices().find_map(|(i, c)| {
                depth += match c {
                    '{' => 1,
                    '}' => -1,
                    _ => 0,
                };
                (depth == 0).then_some(i)
            })?;
            Some(&body[..end])
        })
    }

    #[test]
    fn the_purity_check_finds_each_way_of_reading_the_process() {
        for (code, name) in [
            ("let home = std::env::var(\"HOME\");", "env::"),
            ("use std::fs::read_to_string;", "fs::"),
            ("std::process::exit(1);", "process::"),
            ("let s = std::net::TcpStream::connect(a);", "net::"),
            ("let line = std::io::stdin().lines();", "io::stdin"),
            ("let now = SystemTime::now();", "SystemTime"),
            ("let t = Instant::now();", "Instant"),
            ("let c = Command::new(\"nvim\");", "Command"),
            ("let c = std::process::Command::new(\"nvim\");", "process::"),
            ("let c = crate::proc::Command::new(\"nvim\");", "Command"),
            ("let c = proc::Command::new(\"nvim\");", "Command"),
            ("let spec = MySpec::Command(argv);", "Command"),
            ("let spec = view_ai::AgentSpecs::Command(argv);", "Command"),
            ("use std::{env, fmt::Write};", "env"),
            ("use std::{fmt, fs};", "fs"),
            ("use std::{io::Write, process};", "process"),
            ("use std::{collections::{HashMap, HashSet}, net};", "net"),
            ("use std::{fmt, time::Duration};", "time"),
        ] {
            assert_eq!(process_state_named(code), Some(name), "{code}");
        }
        let clean = "use std::fmt::Write;\nuse std::{collections::HashMap, fmt};\n\
                     let commands = 2; let view_env = 3; my_fs::read(); fn instant() {}\n\
                     let spec = AgentSpec::Command(argv);";
        assert_eq!(process_state_named(clean), None);
    }

    /// Every source file of the doctor's report and renderer: `doctor.rs` and
    /// everything under `doctor/` but `facts.rs` and the `facts/` folder,
    /// which ask the machine, and `cli.rs`, which reads the command line and
    /// the config file.
    fn report_sources() -> Vec<PathBuf> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src.join("doctor.rs")];
        let mut dirs = vec![src.join("doctor")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if !path.ends_with("facts") {
                        dirs.push(path);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && path
                        .file_name()
                        .is_some_and(|name| name != "facts.rs" && name != "cli.rs")
                {
                    files.push(path);
                }
            }
        }
        files
    }

    /// A session's report is built on the event loop, so the facts it is
    /// built from are read off the session and ask the machine nothing.
    #[test]
    fn the_live_facts_read_no_process_state() {
        use view_test_support::rust_source::{blank_non_code, without_test_modules};

        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/doctor/facts/live.rs");
        let source = std::fs::read_to_string(&path).unwrap();
        let code = blank_non_code(&without_test_modules(&source));
        assert!(code.contains("fn live("), "the walk read nothing");
        assert_eq!(process_state_named(&code), None, "{}", path.display());
    }

    #[test]
    fn the_report_and_the_renderer_read_no_process_state() {
        use view_test_support::rust_source::{blank_non_code, without_test_modules};

        let files = report_sources();
        assert!(files.iter().any(|path| path.ends_with("doctor/render.rs")));
        assert!(files
            .iter()
            .any(|path| path.ends_with("doctor/rows/tiles.rs")));
        assert!(!files
            .iter()
            .any(|path| path.ends_with("doctor/facts/tiles.rs")));
        for path in files {
            let source = std::fs::read_to_string(&path).unwrap();
            let code = blank_non_code(&without_test_modules(&source));
            assert_eq!(process_state_named(&code), None, "{}", path.display());
        }
    }
}
