//! Every message view shows a person has the shape of the place it is read
//! (`.claude/rules/rust.md`), graded by `view_core::voice`.
//!
//! A notice inside the editor is a sentence with no `view: ` prefix
//! ([`voice::editor`]). A line on the shell opens with `view: `, continues
//! in lower case and ends with no full stop ([`voice::shell`]). A
//! `view doctor` value or hint is one lower-case phrase with no full stop
//! ([`voice::doctor`]). All three call the engine `the editor`.
//!
//! This walk reads the production region of every `crates/*/src/**/*.rs`
//! file of the crates view ships and grades each message where it is
//! written: the arguments of a call that raises a notice (any function
//! named for a notice or a banner, and `RpcCall::Notify`), the constants
//! named for a notice, a banner, a toast or a refusal and the constants
//! such a call names, the functions named for a notice, a banner or a
//! refusal, the shell printer's callers and every `.context`, `bail!` and
//! `anyhow!` of the binary, every literal opening with `view: `, the values
//! and hints of `view doctor`'s rows, and the strings the Lua view sends
//! hands to `vim.notify`, `error`, `nvim_echo` or `nvim_err_writeln`. A
//! `{NAME}` placeholder naming a constant of the same file is read as that
//! constant's text. A log line is no message. It also finds every write to
//! the shell or to stdout outside the printer in `view/src/refusal.rs`.
//!
//! A message ending in a placeholder that names no constant has its ending
//! held where it is shown: in a debug build the notice push, the shell
//! printer and the doctor's rows grade the text they show with the same
//! functions, so every test that raises a message grades it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use view_core::voice;
use view_test_support::rust_source::{blank_non_code, closing, without_test_modules};

/// The crates whose output view never prints: test and benchmark tooling a
/// contributor runs, as (crate, grounds).
const NOT_VIEW: &[(&str, &str)] = &[
    (
        "view-harness",
        "the benchmark and oracle runner, read by a contributor",
    ),
    ("view-oracle", "the differential test oracle"),
    ("view-test-support", "helpers for the workspace's tests"),
    ("view-bench", "the benchmark drivers, read by a contributor"),
];

/// The crates that print nothing to the shell, so a `view: ` literal in
/// their production source is a notice written in the wrong shape.
const NO_SHELL: &[&str] = &["view-core", "view-surface"];

/// The one file that writes a line to the shell. Every other line view
/// prints there leaves through its `say`.
const SHELL_PRINTER: &str = "view/src/refusal.rs";

/// Files that write to the shell or to stdout for a reason of their own,
/// as (path under `crates/`, grounds).
const OWN_OUTPUT: &[(&str, &str)] = &[(
    "view-ai/src/bin/fetch_adapter.rs",
    "the adapter fetcher, a program of its own that prefixes its lines \
     with its own name",
)];

/// The calls whose arguments are the text of a notice raised inside the
/// editor, beside every call of a function named for a notice or a banner.
const NOTICE_SINKS: &[&str] = &["RpcCall::Notify"];

/// The calls of the binary whose text becomes a line on the shell: the
/// printer's `say`, a refusal, and the context an error carries to one.
const SHELL_SINKS: &[&str] = &["Refusal::from", ".context", "bail!", "anyhow!"];

/// The calls of `view doctor` whose text is a row's value or hint.
const DOCTOR_SINKS: &[&str] = &["row", ".hinted"];

/// The calls that write a log line, whose text no person is shown.
const LOG_CALLS: &[&str] = &["log", "log_with"];

/// The macros whose text is a contributor's: an assertion's message.
const ASSERTIONS: &[&str] = &["assert!", "debug_assert!", "assert_eq!", "debug_assert_eq!"];

/// The suffixes of a constant holding text shown inside the editor.
const NOTICE_CONSTS: &[&str] = &["NOTICE", "BANNER", "TOAST"];

/// A literal found where a message is written that is no message, or that
/// names the engine because the engine is its subject, as (path under
/// `crates/`, the start of the literal's text, the grounds). Each entry
/// matches exactly one literal.
const NOT_A_MESSAGE: &[(&str, &str, &str)] = &[
    (
        "view-core/src/voice.rs",
        "view: ",
        "the prefix the shell rule reads, written in the rule itself",
    ),
    (
        "view-core/src/update/fleet.rs",
        "{name} {lost}.",
        "opens with the agent's name, `Agent 2` or `The agent`, which is a word",
    ),
    (
        "view-core/src/update/review.rs",
        "{why} {these} not applied",
        "opens with `This decision was` or `These decisions were`, listed above",
    ),
    (
        "view-core/src/update/surface_conflict.rs",
        "{}. This session draws {them} now.",
        "a line of the launch box, whose opening is the family it is filed under",
    ),
    (
        "view-core/src/update/surface_conflict.rs",
        "{lhs} to {action}",
        "one item of the launch box's list of keys",
    ),
    (
        "view-core/src/update/surface_conflict.rs",
        "{family}{}, which this session draws.",
        "opens with its family, `The plugin X is drawing over ` or `A plugin is drawing over `",
    ),
    (
        "view-core/src/update/watch.rs",
        "{family}no longer a readable file",
        "opens with its family, `File <path> is `",
    ),
    (
        "view-native/src/config/names.rs",
        "{} and {last}",
        "the list the unknown-names notice quotes after its colon",
    ),
    (
        "view-native/src/config/names.rs",
        "{} and {more} more",
        "the list the unknown-names notice quotes after its colon",
    ),
    (
        "view-native/src/config/surfaces.rs",
        "the windowed placement",
        "the placement the placement-only notice names in its sentence",
    ),
    (
        "view-core/src/update/supervision.rs",
        "swapfile on in your config",
        "a clause the restart notice joins after its opening sentence",
    ),
    (
        "view-core/src/update/supervision.rs",
        "unsaved changes through a restart",
        "a clause the restart notice joins after its opening sentence",
    ),
    (
        "view-core/src/update/dvr.rs",
        "the key typed meanwhile",
        "a clause the replay notice joins after its opening sentence",
    ),
    (
        "view-core/src/update/dvr.rs",
        "the {n} keys typed meanwhile",
        "a clause the replay notice joins after its opening sentence",
    ),
    (
        "view-core/src/update/dvr.rs",
        "the paste or click made meanwhile",
        "a clause the replay notice joins after its opening sentence",
    ),
    (
        "view-core/src/update/dvr.rs",
        "the {n} pastes and clicks made meanwhile",
        "a clause the replay notice joins after its opening sentence",
    ),
    (
        "view-core/src/update/ai_fs.rs",
        "the file could not be found",
        "the reason the refused-write notice states after its colon",
    ),
    (
        "view-core/src/update/ai_fs.rs",
        "this project is not trusted",
        "the reason the refused-write notice states after its colon",
    ),
    (
        "view-core/src/update/review.rs",
        "This decision was",
        "the opening the dropped-decisions notice completes with its list",
    ),
    (
        "view-core/src/update/review.rs",
        "These decisions were",
        "the opening the dropped-decisions notice completes with its list",
    ),
    (
        "view-core/src/native/supervision.rs",
        "The editor is silent for",
        "the banner's opening, which the elapsed seconds and the full stop end",
    ),
    (
        "view-core/src/native/supervision.rs",
        "The editor has read no key for",
        "the banner's opening, which the elapsed seconds and the full stop end",
    ),
    (
        "view-core/src/native/supervision.rs",
        "The editor has been gone for",
        "the banner's opening, which the elapsed seconds and the full stop end",
    ),
    (
        "view/src/ai_worker.rs",
        "installs the packages it needs",
        "a clause the provisioning notice joins after its opening",
    ),
    (
        "view/src/ai_worker.rs",
        "downloads and installs it",
        "a clause the provisioning notice joins after its opening",
    ),
];

#[test]
fn every_message_has_the_shape_of_the_place_it_is_read() {
    let sources = production_sources();
    assert!(
        sources.len() > 100,
        "the walk found only {} sources, so it is not looking where the \
         workspace keeps them",
        sources.len()
    );
    let mut found = Vec::new();
    let mut used = vec![0_usize; NOT_A_MESSAGE.len()];
    for (name, text) in &sources {
        for finding in findings(name, text) {
            let exempt = NOT_A_MESSAGE
                .iter()
                .position(|(file, start, _)| name == file && finding.text.starts_with(start));
            match exempt {
                Some(at) => used[at] += 1,
                None => found.push(format!(
                    "{name}:{}: {}: {:?}",
                    finding.line, finding.rule, finding.text
                )),
            }
        }
    }
    assert!(
        found.is_empty(),
        "a notice inside the editor is a sentence with no `view: ` prefix; a \
         line on the shell opens with `view: `, continues in lower case and \
         ends with no full stop; a doctor row is one lower-case phrase with no \
         full stop; all three call the engine `the editor`. Reword these, or \
         list one that is no message in NOT_A_MESSAGE with its grounds:\n{}",
        found.join("\n")
    );
    let miscounted: Vec<_> = NOT_A_MESSAGE
        .iter()
        .zip(&used)
        .filter(|(_, used)| **used != 1)
        .map(|((file, start, _), used)| format!("{file}: {start} (matched {used} times)"))
        .collect();
    assert!(
        miscounted.is_empty(),
        "each NOT_A_MESSAGE entry names exactly one literal; remove one that \
         matches none:\n{}",
        miscounted.join("\n")
    );
}

#[test]
fn each_rule_fires_on_a_message_written_against_it() {
    let rules = |name: &str, source: &str| -> Vec<&'static str> {
        findings(name, source).into_iter().map(|f| f.rule).collect()
    };
    let core = "view-core/src/x.rs";
    let bin = "view/src/x.rs";
    let doctor = "view/src/doctor/rows/x.rs";
    let engine = "view-engine/src/x.rs";

    let prefixed =
        "fn f(m: &mut M) { m.record_native_notice(\"view: saved it.\".into(), false); }\n";
    assert_eq!(rules(core, prefixed), [NO_SHELL_HERE, voice::EDITOR_PREFIX]);

    let lower = "const SAVED_NOTICE: &str = \"saved the file to disk.\";\n";
    assert_eq!(rules(bin, lower), [voice::EDITOR_OPENING]);

    let value_first = "fn f(m: &mut M) { notice(m, &format!(\"{name} ended it all.\")); }\n";
    assert_eq!(rules(core, value_first), [voice::EDITOR_OPENING]);

    let unstopped =
        "fn saved_notice(path: &str) -> String {\n    format!(\"Saved {path} to the disk\")\n}\n";
    assert_eq!(rules(bin, unstopped), [voice::EDITOR_STOP]);

    let through_a_const = "const OFF: &str = \"The thing is off\";\n\
                           fn f(m: &mut M) { m.record_native_notice(OFF.to_owned(), false); }\n";
    assert_eq!(rules(core, through_a_const), [voice::EDITOR_STOP]);

    let raw = "fn f(m: &mut M) { m.record_native_notice(r\"the raw one.\".into(), false); }\n";
    assert_eq!(rules(core, raw), [voice::EDITOR_OPENING]);

    let shell_capital = "fn f() { say(\"view: The file is gone\"); }\n";
    assert_eq!(rules(bin, shell_capital), [voice::SHELL_CAPITAL]);

    let shell_stop = "fn f() { say(\"the file is gone now.\"); }\n";
    assert_eq!(rules(bin, shell_stop), [voice::SHELL_STOP]);

    let context = "fn f() -> R { g().context(\"Failed to open the pipe\")?; }\n";
    assert_eq!(rules(bin, context), [voice::SHELL_CAPITAL]);

    let past_the_printer = "fn f() { eprintln!(\"view: the file is gone\"); }\n";
    assert_eq!(rules(bin, past_the_printer), [PAST_THE_PRINTER]);
    let stdout = "fn f() { println!(\"the file is gone\"); }\n";
    assert_eq!(rules(bin, stdout), [PAST_THE_PRINTER]);
    let to_stderr = "fn f(mut e: Stderr) { writeln!(e.stderr, \"x\"); }\n";
    assert_eq!(rules(bin, to_stderr), [PAST_THE_PRINTER]);

    let refusal = "const GONE_REFUSAL: &str = \"The file is gone.\";\n";
    assert_eq!(rules(bin, refusal), [voice::SHELL_CAPITAL]);

    let engine_word = "const GONE_NOTICE: &str = \"The engine stopped answering.\";\n";
    assert_eq!(rules(bin, engine_word), [voice::ENGINE_WORD]);

    let doctor_capital = "fn f() -> Row { row(Ok, \"label\", \"Not found on this host\") }\n";
    assert_eq!(rules(doctor, doctor_capital), [voice::DOCTOR_CAPITAL]);
    let doctor_hint =
        "fn f() -> Row { row(Ok, \"label\", \"x\").hinted(\"install it. Then retry it\") }\n";
    assert_eq!(rules(doctor, doctor_hint), [voice::DOCTOR_SENTENCES]);
    let doctor_engine = "fn f() -> Row { row(Ok, \"label\", \"the engine is gone\") }\n";
    assert_eq!(rules(doctor, doctor_engine), [voice::ENGINE_WORD]);

    let lua = "const CHUNK: &str = r\"vim.notify('window fit failed', 4)\";\n";
    assert_eq!(rules(engine, lua), [voice::EDITOR_OPENING]);
    let err_line = "const CHUNK: &str = r\"vim.api.nvim_err_writeln('the pick failed')\";\n";
    assert_eq!(rules(engine, err_line), [voice::EDITOR_OPENING]);

    let script = "const SCRIPT: &str = \"echo \\\"view: The dir is missing.\\\" >&2\";\n";
    assert_eq!(rules(engine, script), [voice::SHELL_CAPITAL]);

    let shaped = "const PANE: &str = \"Playing needs libmpv\";\n\
                  fn f(m: &mut M) {\n    m.record_native_notice(format!(\"Saved {p}.\"), false);\n    \
                  m.record_native_notice(format!(\"{PANE}. Install it.\"), false);\n    \
                  m.record_native_notice(format!(\"It crashed: {why}\"), false);\n    \
                  say(\"the file is gone\");\n    vlog::log(\"startup\", \"Raw log line.\");\n}\n\
                  fn the_notice() -> String {\n    vlog::log_with(\"x\", || \"logged here now\".into());\n    \
                  \"A notice.\".into()\n}\n\
                  const ONE_FAMILY: &str = \"Saved to \";\n\
                  const FLAG_NOTICE: &str = \"Start it with view --nvim-bin.\";\n\
                  const PLUGIN_NOTICE: &str = \"The plugin noice.nvim draws here.\";\n";
    assert_eq!(rules(bin, shaped), Vec::<&str>::new());
    let doctor_shaped = "fn f() -> Row { row(Ok, \"Label Here Now\", \"nvim on PATH\")\
                         .hinted(\"install it, then retry\") }\n";
    assert_eq!(rules(doctor, doctor_shaped), Vec::<&str>::new());
    let own = "fn main() { eprintln!(\"usage: x\"); }\n";
    assert_eq!(
        rules("view-ai/src/bin/fetch_adapter.rs", own),
        Vec::<&str>::new()
    );

    let in_a_test = "#[cfg(test)]\nmod tests {\n    const X_NOTICE: &str = \"view: no.\";\n}\n";
    let blanked = without_test_modules(in_a_test);
    assert_eq!(rules(core, &blanked), Vec::<&str>::new());
}

const NO_SHELL_HERE: &str = "this crate prints nothing to the shell";
const PAST_THE_PRINTER: &str = "a line reaches the shell past the printer in view/src/refusal.rs";

/// Where a literal was found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A notice inside the editor.
    Editor,
    /// The opening a family of notices shares.
    Family,
    /// A line on the shell, with or without its prefix.
    Shell,
    /// A `view doctor` value or hint.
    Doctor,
}

/// One message read against its rule.
struct Finding {
    line: usize,
    rule: &'static str,
    text: String,
}

/// Every rule the messages of `source`, the production region of the file
/// `name` (its path under `crates/`), break.
fn findings(name: &str, source: &str) -> Vec<Finding> {
    let krate = name.split('/').next().unwrap_or_default();
    let code = blank_non_code(source);
    let lits = literals(source, &code);
    let consts = string_consts(&code, &lits);
    let mut places: Vec<(usize, usize, Place)> = Vec::new();
    let notice_calls: Vec<(usize, usize)> = called_names(&code)
        .filter(|(_, called)| called.contains("notice") || called.contains("banner"))
        .map(|(at, called)| (at, called.len()))
        .chain(sink_offsets(&code, NOTICE_SINKS))
        .collect();
    places.extend(call_spans(&code, &notice_calls, Place::Editor));
    if krate == "view" {
        let shell_calls: Vec<(usize, usize)> = called_names(&code)
            .filter(|(_, called)| *called == "say")
            .map(|(at, called)| (at, called.len()))
            .chain(sink_offsets(&code, SHELL_SINKS))
            .collect();
        places.extend(call_spans(&code, &shell_calls, Place::Shell));
    }
    if name.starts_with("view/src/doctor") {
        places.extend(call_spans(
            &code,
            &sink_offsets(&code, DOCTOR_SINKS),
            Place::Doctor,
        ));
    }
    for (start, end, item) in items(&code, "const ")
        .into_iter()
        .chain(items(&code, "static "))
    {
        if NOTICE_CONSTS.iter().any(|suffix| item.ends_with(suffix)) {
            places.push((start, end, Place::Editor));
        } else if item.ends_with("FAMILY") {
            places.push((start, end, Place::Family));
        } else if item.ends_with("REFUSAL") {
            places.push((start, end, Place::Shell));
        }
    }
    for (start, end, function) in functions(&code) {
        if function.contains("notice") || function.contains("banner") {
            places.push((start, end, Place::Editor));
        } else if function.contains("refusal") {
            places.push((start, end, Place::Shell));
        }
    }
    // a constant a call or a function names is graded where it is declared
    let mut named: Vec<(usize, Place)> = Vec::new();
    for (start, end, place) in &places {
        let span = &code[*start..*end];
        for (constant, (open, _)) in &consts {
            let inside = span
                .match_indices(constant.as_str())
                .any(|(at, _)| is_word(span, at, constant.len()));
            if inside && !named.iter().any(|(o, _)| o == open) {
                named.push((*open, *place));
            }
        }
    }
    let log_calls: Vec<(usize, usize)> = called_names(&code)
        .filter(|(_, called)| LOG_CALLS.contains(called))
        .map(|(at, called)| (at, called.len()))
        .collect();
    let mut logs = call_spans(&code, &log_calls, Place::Editor);
    logs.extend(call_spans(
        &code,
        &sink_offsets(&code, ASSERTIONS),
        Place::Editor,
    ));
    let labels = doctor_labels(&code, &lits);
    let mut out = writers(name, &code, source);
    for (open, _, text) in &lits {
        let open = *open;
        let line = line_of(source, open);
        out.extend(embedded(text, line));
        if logs.iter().any(|(s, e, _)| *s < open && open < *e) || labels.contains(&open) {
            continue;
        }
        let mut place = places
            .iter()
            .filter(|(start, end, _)| *start <= open && open < *end)
            .map(|(_, _, place)| *place)
            .next()
            .or_else(|| named.iter().find(|(o, _)| *o == open).map(|(_, p)| *p));
        let prefixed = text.starts_with("view: ") || text.starts_with("view:\n");
        if prefixed && !matches!(place, Some(Place::Editor | Place::Family)) {
            place = Some(Place::Shell);
        }
        if prefixed && NO_SHELL.contains(&krate) {
            out.push(Finding {
                line,
                rule: NO_SHELL_HERE,
                text: text.clone(),
            });
        }
        if text.starts_with("local ") || text.contains("\nlocal ") || text.contains("\nend") {
            continue;
        }
        let Some(place) = place else {
            continue;
        };
        let text = substituted(text, &consts);
        if let Some(rule) = graded(place, &text) {
            out.push(Finding { line, rule, text });
        }
    }
    out.sort_by_key(|finding| finding.line);
    out
}

/// The rule `text`, found at `place`, breaks. A fragment a message is
/// built from (fewer than three words, or text that leans on what comes
/// before or after it) is no message of its own, unless it carries the
/// shell's prefix.
fn graded(place: Place, text: &str) -> Option<&'static str> {
    let body = text.trim_start_matches('\n');
    let words = body.split_whitespace().count();
    let prefixed = body.starts_with("view:");
    let fragment = words < 3
        || text.starts_with('\n')
        || body.ends_with([' ', ':', '\n', ','])
        || body.starts_with([' ', ',', ';', '.', '(']);
    match place {
        Place::Editor if prefixed => Some(voice::EDITOR_PREFIX),
        Place::Editor if !fragment => {
            if body.ends_with('}') {
                voice::editor(&format!("{body}."))
            } else {
                voice::editor(body)
            }
        }
        Place::Family if words > 0 => voice::editor(&format!("{body}x.")),
        Place::Shell if prefixed || !fragment => {
            let line = if prefixed {
                body.to_owned()
            } else {
                format!("view: {body}")
            };
            voice::shell(&line)
        }
        Place::Doctor if words > 0 && !body.ends_with(' ') => voice::doctor(body).or_else(|| {
            voice::names_the_engine(&body.replace("nvim", "")).then_some(voice::ENGINE_WORD)
        }),
        _ => None,
    }
}

/// `text` with every `{NAME}` naming a string constant of the same file
/// replaced by that constant's text.
fn substituted(text: &str, consts: &[(String, (usize, String))]) -> String {
    let mut out = text.to_owned();
    for (name, (_, value)) in consts {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// Every `const NAME: &str = "..."` of blanked `code` whose value is one
/// literal of `lits`, as (name, (offset of the literal, its text)).
fn string_consts(code: &str, lits: &[(usize, usize, String)]) -> Vec<(String, (usize, String))> {
    items(code, "const ")
        .into_iter()
        .filter_map(|(start, end, name)| {
            let mut inside = lits.iter().filter(|(o, _, _)| start < *o && *o < end);
            let first = inside.next()?;
            inside
                .next()
                .is_none()
                .then(|| (name, (first.0, first.2.clone())))
        })
        .collect()
}

/// The offsets in blanked `code` of every call of one of `sinks`, as
/// (offset, length of the name).
fn sink_offsets(code: &str, sinks: &[&str]) -> Vec<(usize, usize)> {
    sinks
        .iter()
        .flat_map(|sink| word_offsets(code, sink).map(|at| (at, sink.len())))
        .collect()
}

/// The argument span of each call at `calls` in blanked `code`, at
/// `place`.
fn call_spans(code: &str, calls: &[(usize, usize)], place: Place) -> Vec<(usize, usize, Place)> {
    calls
        .iter()
        .filter_map(|(at, len)| {
            let rest = &code[at + len..];
            let open = at + len + (rest.len() - rest.trim_start().len());
            if !matches!(code.as_bytes().get(open), Some(b'(' | b'{')) {
                return None;
            }
            Some((open, closing(code, open)?, place))
        })
        .collect()
}

/// The offsets of the label literal of every `row(` call in blanked
/// `code`, the one literal of a doctor row no rule reads.
fn doctor_labels(code: &str, lits: &[(usize, usize, String)]) -> Vec<usize> {
    word_offsets(code, "row")
        .filter_map(|at| {
            let open = at + 3;
            if code.as_bytes().get(open) != Some(&b'(') {
                return None;
            }
            let end = closing(code, open)?;
            lits.iter()
                .find(|(o, _, _)| open < *o && *o < end)
                .map(|(o, _, _)| *o)
        })
        .collect()
}

/// Every write to the shell or to stdout in the file `name` outside the
/// printer, each as a finding.
fn writers(name: &str, code: &str, source: &str) -> Vec<Finding> {
    if name == SHELL_PRINTER || OWN_OUTPUT.iter().any(|(file, _)| *file == name) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for macro_name in ["eprintln!", "eprint!", "println!"] {
        out.extend(word_offsets(code, macro_name).map(|at| (at, macro_name.len())));
    }
    for macro_name in ["writeln!", "write!"] {
        for at in word_offsets(code, macro_name) {
            let open = at + macro_name.len();
            let Some(end) = closing(code, open) else {
                continue;
            };
            let target = code[open..end].split(',').next().unwrap_or_default();
            if target.contains("stderr") || target.contains("stdout") {
                out.push((at, macro_name.len()));
            }
        }
    }
    out.into_iter()
        .map(|(at, len)| Finding {
            line: line_of(source, at),
            rule: PAST_THE_PRINTER,
            text: source[at..at + len].to_owned(),
        })
        .collect()
}

/// Every call in blanked `code` as (offset of the called name, the name),
/// a method's name read without its receiver and a definition left out.
fn called_names(code: &str) -> impl Iterator<Item = (usize, &str)> {
    code.match_indices('(').filter_map(move |(open, _)| {
        let before = &code[..open];
        let start = before
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map_or(0, |i| i + 1);
        let name = &before[start..];
        let definition = before[..start].trim_end().ends_with("fn");
        (!name.is_empty() && !definition).then_some((start, name))
    })
}

/// Whether the `len` bytes at `at` in `text` stand as a word of their own.
fn is_word(text: &str, at: usize, len: usize) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    !text[..at].chars().next_back().is_some_and(ident)
        && !text[at + len..].chars().next().is_some_and(ident)
}

/// The messages inside a chunk of Lua or shell view sends: a string handed
/// to `vim.notify`, `error`, `nvim_echo` or `nvim_err_writeln`, and an
/// `echo "view: ..."`.
fn embedded(chunk: &str, line: usize) -> Vec<Finding> {
    let mut out = Vec::new();
    for call in [
        "vim.notify(",
        "error(",
        "nvim_err_writeln(",
        "nvim_echo({ { ",
        "nvim_echo({{",
    ] {
        for (at, _) in chunk.match_indices(call) {
            let rest = &chunk[at + call.len()..];
            let Some(quote) = rest.chars().next().filter(|c| *c == '\'' || *c == '"') else {
                continue;
            };
            let Some(end) = rest[1..].find(quote) else {
                continue;
            };
            let text = &rest[1..=end];
            let at_line = line + chunk[..at].matches('\n').count();
            out.extend(graded(Place::Editor, text).map(|rule| Finding {
                line: at_line,
                rule,
                text: text.to_owned(),
            }));
        }
    }
    for (at, _) in chunk.match_indices("\"view: ") {
        let rest = &chunk[at + 1..];
        let text = &rest[..rest.find('"').unwrap_or(rest.len())];
        let at_line = line + chunk[..at].matches('\n').count();
        out.extend(graded(Place::Shell, text).map(|rule| Finding {
            line: at_line,
            rule,
            text: text.to_owned(),
        }));
    }
    out
}

/// Every string literal of `source` as (offset of its first byte, offset
/// past its last, its decoded text), found through `code`, its blanked
/// copy, where a literal's contents are spaces between its delimiters.
fn literals(source: &str, code: &str) -> Vec<(usize, usize, String)> {
    let bytes = code.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'"' {
            at += 1;
            continue;
        }
        let mut start = at;
        while start > 0 && matches!(bytes[start - 1], b'#' | b'r' | b'b') {
            start -= 1;
        }
        let hashes = bytes[start..at].iter().filter(|b| **b == b'#').count();
        let Some(rel) = code[at + 1..].find('"') else {
            break;
        };
        let end = at + 1 + rel;
        let raw = bytes[start..at].contains(&b'r');
        let body = &source[at + 1..end];
        let text = if raw { body.to_owned() } else { unescape(body) };
        let close = end + 1 + if raw { hashes } else { 0 };
        out.push((start, close.min(source.len()), text));
        at = close;
    }
    out
}

/// The text of a non-raw string literal's body.
fn unescape(body: &str) -> String {
    let mut out = String::new();
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('\n') => {
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
            }
            Some('u') => {
                let code: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                out.extend(u32::from_str_radix(&code, 16).ok().and_then(char::from_u32));
            }
            Some('x') => {
                let code: String = chars.by_ref().take(2).collect();
                out.extend(u8::from_str_radix(&code, 16).ok().map(char::from));
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// The offsets in blanked `code` where `word` stands with no identifier
/// character before it.
fn word_offsets<'a>(code: &'a str, word: &'a str) -> impl Iterator<Item = usize> + 'a {
    code.match_indices(word).filter_map(move |(at, _)| {
        let before = code[..at].chars().next_back();
        (!before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':')).then_some(at)
    })
}

/// Every `const` or `static` item (by `keyword`) in blanked `code` as
/// (start, end, name).
fn items(code: &str, keyword: &str) -> Vec<(usize, usize, String)> {
    word_offsets(code, keyword)
        .filter_map(|at| {
            let rest = &code[at + keyword.len()..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                .collect();
            if name.is_empty() || !rest[name.len()..].trim_start().starts_with(':') {
                return None;
            }
            let end = at + code[at..].find(';')?;
            Some((at, end, name))
        })
        .collect()
}

/// Every function in blanked `code` as (start, end of its body, name).
fn functions(code: &str) -> Vec<(usize, usize, String)> {
    word_offsets(code, "fn ")
        .filter_map(|at| {
            let rest = &code[at + 3..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let open = at + code[at..].find(['{', ';'])?;
            if code.as_bytes()[open] != b'{' {
                return None;
            }
            Some((at, closing(code, open)?, name))
        })
        .collect()
}

fn line_of(source: &str, offset: usize) -> usize {
    source[..offset].matches('\n').count() + 1
}

/// The production region of every `crates/*/src/**/*.rs` file of a crate
/// view ships, as (path under `crates/`, its text with inline test modules
/// blanked), leaving out whole-file test modules.
fn production_sources() -> Vec<(String, String)> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("this crate sits inside the workspace's crates directory")
        .to_owned();
    let mut found = Vec::new();
    for member in std::fs::read_dir(&crates).expect("crates is readable") {
        let member = member.expect("a crates entry").path();
        let name = member
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if NOT_VIEW.iter().any(|(krate, _)| *krate == name) {
            continue;
        }
        let mut stack = vec![member.join("src")];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "tests") {
                        stack.push(path);
                    }
                } else if is_production_source(&path) {
                    let text = std::fs::read_to_string(&path).expect("a source is readable");
                    let text = text
                        .lines()
                        .map(|line| {
                            if line.trim_start().starts_with("#[cfg(all(test,") {
                                "#[cfg(test)]"
                            } else {
                                line
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    found.push((relative(&crates, &path), without_test_modules(&text)));
                }
            }
        }
    }
    found.sort();
    found
}

fn is_production_source(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "rs")
        && path
            .file_stem()
            .is_some_and(|stem| stem != "tests" && !stem.to_string_lossy().ends_with("_tests"))
}

fn relative(crates: &Path, path: &Path) -> String {
    path.strip_prefix(crates)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}
