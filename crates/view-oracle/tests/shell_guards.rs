//! Source-text pins on the two shapes `set -euo pipefail` turns into a
//! wrong answer the script cannot report.
//!
//! Every acceptance script runs under `set -euo pipefail`, and the shape
//! they all read source constants with is
//! `NAME=$(grep ... | sed ...)` followed by `[ -n "$NAME" ] || { ... }`.
//! When the grep matches nothing, `pipefail` gives the assignment status 1
//! and `errexit` ends the script *before* the guard below it runs: the leg
//! dies on rc=1 with none of the diagnosis the guard was written to print,
//! which is the failure mode a leg's guard exists to prevent. A `|| true`
//! on the assignment costs nothing and hands the empty value to the guard,
//! which then says what moved.
//!
//! The second shape is the same interpreter setting read from the other
//! end: `producer | grep -q needle`. A quiet grep exits at its first match
//! and the producer dies of SIGPIPE, so `pipefail` gives the pipeline a
//! non-zero status for the run that *found* what it was looking for -- a
//! match read as a miss, in a condition whose whole job is to tell those
//! apart. The reader either takes a captured string (`case`, `[[ =~ ]]`)
//! or drops `-q` and tests what it captured, and then no pipe can fail.
//!
//! The third is not an interpreter setting but the same kind of silence: a
//! script that sources the shared helper and then defines a function the
//! helper already defines gets whichever body loaded last, and nothing
//! says which rule it is running under. The two spellings of `tmux_key`
//! that lived in two legs are the case in hand -- one refused bracket
//! notation, the other stripped the brackets, and the file you opened
//! decided which.
//!
//! Housed beside `macos_clock.rs` and `scratch_dirs.rs` because it is the
//! same kind of rule: one the next script has to trip over mechanically
//! rather than be told about.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The commands whose "found nothing" is a status, not an empty string --
/// the ones that turn a missing match into an exit before the guard.
const FALLIBLE: [&str; 2] = ["grep", "pgrep"];

/// How far past an assignment a guard on the same name still counts as
/// that assignment's guard: far enough for the comment and the second
/// assignment the real sites put in between, short enough that an
/// unrelated later test of the same name is not read as one.
const GUARD_REACH: usize = 600;

/// The helper every acceptance script sources, and the one place a reader
/// they all use belongs.
const SHARED_HELPER: &str = "scripts/acceptance/artifacts.sh";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("this crate sits two levels under the workspace root")
        .to_owned()
}

/// Every checked-in shell script the two rules govern, as (path relative to
/// the root, text), with the population itself asserted: a walk that has
/// stopped finding scripts passes both rules by reading nothing.
fn governed_scripts() -> Vec<(String, String)> {
    let root = repo_root();
    // `.claude/hooks` as well as `scripts`: the hooks are checked in, run
    // under the same `set -euo pipefail`, and are the population the next
    // one of these gets written into
    let mut scripts: Vec<PathBuf> = ["scripts", ".claude/hooks"]
        .iter()
        .flat_map(|dir| shell_scripts(&root.join(dir)))
        .collect();
    scripts.sort();
    assert!(
        scripts.len() > 5,
        "the walk found only {} scripts, so it is not looking where they \
         live and would pass by finding nothing",
        scripts.len()
    );
    for dir in ["scripts", ".claude/hooks"] {
        assert!(
            scripts
                .iter()
                .any(|script| script.starts_with(root.join(dir))),
            "the walk found nothing under {dir}, so that half of the \
             population is not being read at all"
        );
    }
    scripts
        .into_iter()
        .map(|script| {
            let name = script
                .strip_prefix(&root)
                .unwrap_or(&script)
                .to_string_lossy()
                .into_owned();
            let text = std::fs::read_to_string(&script).expect("a script must be readable");
            (name, text)
        })
        .collect()
}

/// One function a script defines at the top level.
struct Function {
    name: String,
    /// The line its definition opens on, counted from 1.
    line: usize,
    /// Every line of it, the definition line included.
    body: String,
}

/// The name `line` opens a function definition with, in any of the four
/// spellings bash accepts (`name() {`, `name () {`, `function name {`,
/// `function name() {`), with the brace allowed to stand on the line below
/// in each. `None` for anything else.
///
/// Top level only: an indented definition is inside another function or a
/// heredoc, where it shadows nothing a source-time definition set.
fn definition_name(line: &str) -> Option<&str> {
    if line.starts_with(' ') || line.starts_with('\t') {
        return None;
    }
    let (rest, keyword) = match line.strip_prefix("function ") {
        Some(rest) => (rest.trim_start(), true),
        None => (line, false),
    };
    let end = rest
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .unwrap_or(rest.len());
    let (name, after) = rest.split_at(end);
    if name.is_empty() {
        return None;
    }
    let after = match after.trim_start().strip_prefix('(') {
        Some(inside) => inside.trim_start().strip_prefix(')')?.trim_start(),
        // the parentheses are what makes a bare word a definition rather
        // than a call; only `function` can stand in for them
        None if keyword => after.trim_start(),
        None => return None,
    };
    (after.is_empty() || after.starts_with('{')).then_some(name)
}

/// Every function `text` defines at the top level.
fn functions_defined(text: &str) -> Vec<Function> {
    let mut found = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let Some(name) = definition_name(lines[index]) else {
            index += 1;
            continue;
        };
        let opened = index;
        // a one-liner closes on its own line; anything else runs to the
        // first `}` standing on its own at the top level
        while index < lines.len() && !lines[index].trim_end().ends_with('}') {
            index += 1;
        }
        while index < lines.len() && lines[index] != "}" && index > opened {
            index += 1;
        }
        let closed = index.min(lines.len() - 1);
        found.push(Function {
            name: name.to_owned(),
            line: opened + 1,
            body: lines[opened..=closed].join("\n"),
        });
        index = closed + 1;
    }
    found
}

#[test]
fn no_script_redefines_what_the_shared_helper_defines() {
    let root = repo_root();
    let shared = std::fs::read_to_string(root.join(SHARED_HELPER))
        .expect("the shared helper must be readable");
    let shared_names: Vec<String> = functions_defined(&shared)
        .into_iter()
        .map(|function| function.name)
        .collect();
    assert!(
        shared_names.len() > 5,
        "the reader found {} functions in {SHARED_HELPER}, so it is not \
         reading it and every script below would pass by comparison with \
         nothing",
        shared_names.len()
    );
    let mut shadowed = Vec::new();
    for (name, text) in governed_scripts() {
        // the rule is about shadowing, so it asks only of the scripts that
        // load the helper: a script that never sources it defines its own
        // world and collides with nothing
        if name == SHARED_HELPER || !text.contains(SHARED_HELPER) {
            continue;
        }
        for function in functions_defined(&text) {
            if shared_names.contains(&function.name) {
                shadowed.push(format!("{name}:{}: {}", function.line, function.name));
            }
        }
    }
    assert!(
        shadowed.is_empty(),
        "these define a function {SHARED_HELPER} already defines, and they \
         source it -- so the body that runs is whichever loaded last, and \
         two legs can be reading the same call under different rules with \
         nothing to say so:\n  {}\nMove the shared one into the helper and \
         delete the copies, or give the different job its own name",
        shadowed.join("\n  ")
    );
}

/// One body, defined twice: two scripts carrying the same lines, which
/// drift apart on the next edit to either one with nothing to say the
/// other exists. A body more than one leg needs belongs in the shared
/// helper they all source.
///
/// Name and body together, so a helper deliberately given its own name for
/// its own job is not reported for resembling another one.
#[test]
fn no_two_scripts_define_the_same_function_body() {
    let mut defined: HashMap<(String, String), Vec<String>> = HashMap::new();
    for (name, text) in governed_scripts() {
        for function in functions_defined(&text) {
            defined
                .entry((function.name, function.body))
                .or_default()
                .push(format!("{name}:{}", function.line));
        }
    }
    let mut duplicated: Vec<String> = defined
        .into_iter()
        .filter(|(_, sites)| sites.len() > 1)
        .map(|((name, _), sites)| format!("{name}: {}", sites.join(", ")))
        .collect();
    duplicated.sort();
    assert!(
        duplicated.is_empty(),
        "these are defined with the same body in more than one script:\n  \
         {}\nMove the body into {SHARED_HELPER}, which every acceptance \
         script sources, and delete the copies",
        duplicated.join("\n  ")
    );
}

#[test]
fn the_definition_reader_sees_a_top_level_function_and_nothing_else() {
    let fixture = "
set -euo pipefail
. \"$SCRIPT_DIR/artifacts.sh\"
holds() { case \"$2\" in *\"$1\"*) return 0 ;; *) return 1 ;; esac; }
matches() {
    local line
}
spaced () {
    local line
}
function kw {
    local line
}
function kw_parens() {
    local line
}
next_line()
{
    local line
}
outer() {
    inner() { printf 'nested'; }
}
pane \"$SESSION\"
";
    let found: Vec<(String, usize)> = functions_defined(fixture)
        .into_iter()
        .map(|function| (function.name, function.line))
        .collect();
    assert_eq!(
        found,
        vec![
            ("holds".to_owned(), 4),
            ("matches".to_owned(), 5),
            ("spaced".to_owned(), 8),
            ("kw".to_owned(), 11),
            ("kw_parens".to_owned(), 14),
            ("next_line".to_owned(), 17),
            ("outer".to_owned(), 21),
        ],
        "the reader must see every spelling bash accepts at the top level, \
         and must leave a nested definition and a call alone -- a reader \
         that misses a spelling lets the shadowing it exists to catch \
         through"
    );
    let opened_below = functions_defined(fixture)
        .into_iter()
        .find(|function| function.name == "next_line")
        .expect("the fixture defines it");
    assert_eq!(
        opened_below.body, "next_line()\n{\n    local line\n}",
        "a body opened by a brace on the line below must be read whole, or \
         two scripts holding the same one read as two different bodies"
    );
}

/// Where the panel defines the glyphs its transcript opens entries with.
const MARK_SOURCE: &str = "crates/view-core/src/native/ai_panel/transcript.rs";

/// Every glyph the panel opens a transcript entry with, as the lowercase
/// hex of its escape: the marker constants and the spinner frames an entry
/// wears while its turn is in flight.
fn painted_marks(code: &str) -> Vec<String> {
    let mut marks = Vec::new();
    let mut inside_frames = false;
    for line in code.lines() {
        let named = line.starts_with("const ") && line.contains(": &str = \"");
        if line.starts_with("const SPINNER_FRAMES") {
            inside_frames = true;
        } else if inside_frames && line.starts_with("];") {
            inside_frames = false;
        }
        if !named && !inside_frames {
            continue;
        }
        let mut rest = line;
        while let Some((_, tail)) = rest.split_once("\\u{") {
            let Some((hex, after)) = tail.split_once('}') else {
                break;
            };
            marks.push(hex.to_ascii_lowercase());
            rest = after;
        }
    }
    marks
}

/// A leg proving a prompt was taken -- or a call still running -- reads the
/// glyph the entry opens with, because the text alone is on screen from the
/// moment it is typed: the composer holds it whether the panel took it or
/// refused it. So the glyphs come out of the panel's own source at run time
/// (`mark_str`, `spinner_alternation` in the shared helper), and no script
/// spells one itself: a spelled copy keeps asserting a character the panel
/// may have stopped painting, and passes until someone reads the screen by
/// eye.
#[test]
fn no_script_spells_a_mark_the_panel_paints() {
    let root = repo_root();
    let code = std::fs::read_to_string(root.join(MARK_SOURCE))
        .expect("the panel's transcript must be readable");
    let marks = painted_marks(&code);
    assert!(
        marks.len() > 8,
        "the reader found {} glyphs in {MARK_SOURCE}, so it is not reading \
         the markers and every script below would pass against nothing",
        marks.len()
    );
    let mut spelled = Vec::new();
    for (name, text) in governed_scripts() {
        for (index, line) in text.lines().enumerate() {
            let lowered = line.to_ascii_lowercase();
            for hex in &marks {
                let literal = u32::from_str_radix(hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .expect("a marker's escape must name a character");
                if lowered.contains(hex) || line.contains(literal) {
                    spelled.push(format!("{name}:{}: {}", index + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        spelled.is_empty(),
        "these spell a glyph the panel opens a transcript entry with, rather \
         than reading it from {MARK_SOURCE} at run time:\n  {}\nRead it with \
         `mark_str`/`spinner_alternation` instead",
        spelled.join("\n  ")
    );
}

#[test]
fn every_guarded_capture_can_reach_its_guard() {
    let mut unreachable = Vec::new();
    for (name, text) in governed_scripts() {
        for (number, line) in guards_behind_an_errexit(&text) {
            unreachable.push(format!("{name}:{number}: {line}"));
        }
    }
    assert!(
        unreachable.is_empty(),
        "these captures run a command that exits non-zero when it matches \
         nothing, and a guard below them tests the value it did not \
         produce -- under `set -euo pipefail` the script is already gone \
         when that guard would have run, so the leg fails on rc=1 with \
         none of its own diagnosis:\n  {}\nPut `|| true` on the \
         assignment: the guard is the diagnosis, and this is what lets it \
         run",
        unreachable.join("\n  ")
    );
}

#[test]
fn no_condition_reads_a_pipe_with_a_quiet_grep() {
    let mut quiet = Vec::new();
    for (name, text) in governed_scripts() {
        for (number, segment) in quiet_readers_behind_a_pipe(&text) {
            quiet.push(format!("{name}:{number}: {segment}"));
        }
    }
    assert!(
        quiet.is_empty(),
        "these readers sit on the receiving end of a pipe and exit at their \
         first match, killing the producer with SIGPIPE -- under `set -o \
         pipefail` the pipeline that found the text then reports the status \
         of the one that did not, so the condition reads a match as a \
         miss:\n  {}\nCapture the producer's output and test the string \
         (`holds`, `matches`, `case`, `[[ =~ ]]`), or drop `-q` and test \
         what the capture holds -- neither has a pipe to fail",
        quiet.join("\n  ")
    );
}

/// The shapes the walk must see, each wrong on purpose: a rule proved only
/// by a population that already satisfies it cannot tell "nothing is wrong"
/// from "nothing is being read".
///
/// One fixture per shape, each carrying the line the walk must report,
/// rather than one fixture and a vector of offsets: a walk that stops
/// seeing one spelling is then red on that spelling by name, and editing
/// any shape cannot renumber the others. Every entry is `(what the shape
/// is, the source, the line the walk must report)`.
const ESCAPING_SHAPES: &[(&str, &str, usize)] = &[
    (
        "a grep capture guarded by -n on the next line",
        "
set -euo pipefail
NAME=$(grep -oE 'const NAME: &str = \"[^\"]+\"' \"$FILE\" | sed -E 's/.*\"(.*)\"/\\1/')
[ -n \"$NAME\" ] || { printf 'FAIL: no NAME\\n' >&2; exit 1; }
",
        3,
    ),
    (
        "a capture rustfmt-style wrapped over two lines, guarded by -z",
        "
set -euo pipefail
wrapped=$(grep -oE \"^($ONE|$TWO)$\" \"$FILE\" |
    head -1 | cut -d: -f1)
if [ -z \"$wrapped\" ]; then
    exit 1
fi
",
        3,
    ),
    (
        "a pgrep capture guarded by -n",
        "
set -euo pipefail
pid=$(pgrep -P \"$parent\" -x view | head -1)
[ -n \"$pid\" ] || return 1
",
        3,
    ),
];

/// The spellings the rule does not ask about, which the walk must leave
/// alone: a capture that already forces its own status either side of the
/// closing paren, a command whose "found nothing" is an empty string
/// rather than a status, and a capture with no guard below it at all.
const HELD_SHAPES: &str = "
set -euo pipefail
held=$(grep -oE 'held' \"$FILE\" | head -1) || true
[ -n \"$held\" ] || return 1
counted=$(grep -c . \"$FILE\" || true)
[ -n \"$counted\" ] || return 1
unguarded=$(grep -oE 'nothing tests this' \"$FILE\")
shaped=$(printf '%s\\n' \"$rows\" | awk '{ print $1 }')
[ -n \"$shaped\" ] || return 1
";

/// The quiet-reader shapes the second walk must see, on the same terms as
/// [`ESCAPING_SHAPES`]: one fixture per shape, each carrying the line the
/// walk must report.
const PIPED_QUIET_SHAPES: &[(&str, &str, usize)] = &[
    (
        "a capture piped into a quiet grep on one line",
        "
set -euo pipefail
if ! pane | grep -qF -- \"$text\"; then
    exit 1
fi
",
        3,
    ),
    (
        "a pipeline wrapped over two lines",
        "
set -euo pipefail
grep -A 2 -- '^\\[chrome\\]' \"$FILE\" |
    grep -qE \"^bg = $DECIMAL$\"
",
        3,
    ),
    (
        "a quiet grep three segments down",
        "
set -euo pipefail
if grep 'a row' \"$LOG\" | tail -n +2 | grep -qvF \"$id\"; then
    exit 1
fi
",
        3,
    ),
    (
        "a quiet grep behind an environment assignment",
        "
set -euo pipefail
if ! pane | LC_ALL=C grep -qF -- \"$text\"; then
    exit 1
fi
",
        3,
    ),
    (
        "a quiet grep behind a wrapper that runs it",
        "
set -euo pipefail
if ! journal | sudo grep -qF -- \"$text\"; then
    exit 1
fi
",
        3,
    ),
];

/// The spellings the second rule does not ask about, which its walk must
/// leave alone: a quiet grep reading a file, a pipeline whose reader drains
/// its input, an alternation inside the pattern rather than a pipeline, the
/// `case` reader that replaced the shape, a reader behind a pipe and a
/// wrapper that does not exit at its first match, and prose.
const HELD_QUIET_SHAPES: &str = "
set -euo pipefail
grep -qF -- 'held' \"$FILE\" || exit 1
holds() { case \"$2\" in *\"$1\"*) return 0 ;; *) return 1 ;; esac; }
matched=$(pane | grep -F -- \"$text\") || true
boxed=$(box_text | LC_ALL=C grep -F -- \"$text\") || true
grep -qE \"^($ONE|$TWO)$\" \"$FILE\" || exit 1
# the old shape, piped into | grep -q, named in prose
shaped=$(printf '%s\\n' \"$rows\" | awk '{ print $1 }')
";

#[test]
fn the_second_walk_sees_a_quiet_reader_however_the_pipeline_is_written() {
    // every row is read before the assertion fires: a walk that has
    // stopped seeing two spellings names both, where an assertion inside
    // the loop would hide the second behind the first
    let mut misread = Vec::new();
    for (shape, source, at) in PIPED_QUIET_SHAPES {
        let found: Vec<usize> = quiet_readers_behind_a_pipe(source)
            .into_iter()
            .map(|(number, _)| number)
            .collect();
        if found != vec![*at] {
            misread.push(format!(
                "the walk read {found:?} of the fixture for {shape}, which \
                 is at line {at}"
            ));
        }
    }
    assert!(
        misread.is_empty(),
        "a shape it misses is a condition that can read a match as a miss \
         unnoticed; a line it adds is a reader the rule does not ask about \
         being reported as a violation:\n  {}",
        misread.join("\n  ")
    );
}

#[test]
fn the_second_walk_leaves_the_readers_the_rule_does_not_ask_about_alone() {
    let found = quiet_readers_behind_a_pipe(HELD_QUIET_SHAPES);
    assert!(
        found.is_empty(),
        "the walk reported {found:?}, so it flags a reader the rule does not \
         ask about -- one with no pipe feeding it, one that drains what \
         feeds it, an alternation inside a quoted pattern read as a \
         pipeline, or a mention in a comment"
    );
}

#[test]
fn the_walk_sees_an_unreachable_guard_however_it_is_written() {
    // every row is read before the assertion fires: a walk that has
    // stopped seeing two spellings names both, where an assertion inside
    // the loop would hide the second behind the first
    let mut misread = Vec::new();
    for (shape, source, at) in ESCAPING_SHAPES {
        let found: Vec<usize> = guards_behind_an_errexit(source)
            .into_iter()
            .map(|(number, _)| number)
            .collect();
        if found != vec![*at] {
            misread.push(format!(
                "the walk read {found:?} of the fixture for {shape}, which is \
                 at line {at}"
            ));
        }
    }
    assert!(
        misread.is_empty(),
        "a shape it misses is a leg that can die with no diagnosis \
         unnoticed; a line it adds is a capture the rule does not ask \
         about being reported as a violation:\n  {}",
        misread.join("\n  ")
    );
}

#[test]
fn the_walk_leaves_the_captures_the_rule_does_not_ask_about_alone() {
    let found = guards_behind_an_errexit(HELD_SHAPES);
    assert!(
        found.is_empty(),
        "the walk reported {found:?}, so it flags a capture the rule does \
         not ask about -- one that already forces its own status, one whose \
         command cannot fail on an empty match, or one with no guard at all"
    );
}

/// Every tape records against `recording_state_home`'s copy of the state
/// directory, since a tape run on the person's own state can open lazy.nvim's
/// update report over the moment it records.
#[test]
fn every_tape_records_against_a_copy_of_the_state_directory() {
    let tapes = shell_scripts(&repo_root().join("scripts/dogfood/tapes"));
    assert!(!tapes.is_empty(), "the walk found no tape scripts");
    let bare: Vec<String> = tapes
        .iter()
        .filter(|tape| {
            !std::fs::read_to_string(tape)
                .unwrap_or_default()
                .lines()
                .any(|line| line.trim() == "recording_state_home")
        })
        .map(|tape| tape.display().to_string())
        .collect();
    assert!(
        bare.is_empty(),
        "these tapes record on the person's own state: {bare:?}"
    );
}

/// The root `dump_dir` keeps a failing acceptance script's evidence under,
/// one directory per script.
const EVIDENCE_ROOT: &str = "${CLAUDE_JOB_DIR:-$HOME/.cache}/view-acceptance/";

/// [`EVIDENCE_ROOT`] as CI names it, where `CLAUDE_JOB_DIR` is unset.
const CI_EVIDENCE: &str = "VIEW_EVIDENCE=$HOME/.cache/view-acceptance\"";

/// Every evidence upload in CI reads the directory `dump_dir` writes for a
/// script that calls it, from a root its own job sets ahead of it, so a
/// script renamed, a root moved or a step put in the wrong job or after the
/// upload fails here before a failing run uploads nothing.
#[test]
fn every_evidence_upload_reads_the_dump_directory() {
    let root = repo_root();
    let helper = std::fs::read_to_string(root.join(SHARED_HELPER)).unwrap();
    assert!(
        helper.contains(&format!("parent={EVIDENCE_ROOT}$(basename \"$0\" .sh)")),
        "dump_dir no longer writes under {EVIDENCE_ROOT}<script>"
    );
    let ci = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    let mut uploads = 0;
    for (job, text) in ci_jobs(&ci) {
        let evidence = text.find(CI_EVIDENCE);
        for (at, path) in upload_paths(text) {
            uploads += 1;
            assert!(
                evidence.is_some_and(|set| set < at),
                "job {job}: the upload of {path:?} has no step setting {CI_EVIDENCE} ahead of it"
            );
            let script = path
                .strip_prefix("${{ env.VIEW_EVIDENCE }}/")
                .and_then(|rest| rest.strip_suffix('/'))
                .unwrap_or_else(|| panic!("{path:?} is not under the evidence root"));
            let text =
                std::fs::read_to_string(root.join(format!("scripts/acceptance/{script}.sh")))
                    .unwrap_or_else(|_| panic!("{path:?} names no acceptance script"));
            assert!(
                text.contains("dump_dir "),
                "{path:?}: {script}.sh keeps no evidence there"
            );
        }
    }
    assert!(uploads > 0, "the walk found no upload in ci.yml");
}

/// The variable that stands the window-zoom cells down in a `task ci` run,
/// and the one that makes them run, as the binary names them.
const ZOOM_OWN_STEP: &str = "VIEW_ZOOM_TEST_OWN_STEP";
const ZOOM_REQUIRE: &str = "VIEW_ZOOM_TEST_REQUIRE";

/// The `Taskfile.yml` target that runs the zoom cells on their own, and the
/// two lines of a CI step that runs it whatever the suite before it did.
const ZOOM_TARGET: &str = "test:zoom";
const ZOOM_STEP_IF: &str = "if: ${{ !cancelled() }}";
const ZOOM_STEP_RUN: &str = "run: task test:zoom";

/// The steps of one job's text, each from its `- ` line to the next.
fn job_steps(job: &str) -> Vec<&str> {
    job.split("\n      - ").skip(1).collect()
}

/// Whether a step carries `line` as one of its own lines, exactly.
fn step_has_line(step: &str, line: &str) -> bool {
    step.lines().any(|own| own.trim() == line)
}

/// The jobs of `ci` that name [`ZOOM_OWN_STEP`] anywhere (a shell export,
/// a step or job `env:` key, or a workflow `env:` key above `jobs:`) and
/// carry no step that runs [`ZOOM_TARGET`] under exactly [`ZOOM_STEP_IF`]
/// with nothing after the target, each named.
fn zoom_cells_stood_down_and_never_run(ci: &str) -> Vec<String> {
    let workflow_wide = ci
        .split("\njobs:\n")
        .next()
        .is_some_and(|head| head.contains(ZOOM_OWN_STEP));
    ci_jobs(ci)
        .into_iter()
        .filter(|(_, text)| workflow_wide || text.contains(ZOOM_OWN_STEP))
        .filter(|(_, text)| {
            !job_steps(text)
                .into_iter()
                .any(|step| step_has_line(step, ZOOM_STEP_IF) && step_has_line(step, ZOOM_STEP_RUN))
        })
        .map(|(job, _)| job.to_owned())
        .collect()
}

/// What the [`ZOOM_TARGET`] body in `taskfile` lacks or carries that it
/// must not, each named: the require variable, the zoom binary run from
/// the workspace build, a thread count with nothing after it, and no
/// `VIEW_ZOOM_MATRIX`, which would run the whole population.
fn zoom_target_faults(taskfile: &str) -> Vec<&'static str> {
    let header = format!("\n  {ZOOM_TARGET}:\n");
    let Some(at) = taskfile.find(&header).map(|at| at + header.len()) else {
        return vec!["no test:zoom target"];
    };
    let body: String = taskfile[at..]
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with("    "))
        .map(|line| format!("{line}\n"))
        .collect();
    let cmd = body
        .lines()
        .find_map(|line| line.trim().strip_prefix("cmd: "))
        .unwrap_or_default();
    let threads = cmd
        .rsplit_once(" -- --test-threads=")
        .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let mut faults = Vec::new();
    if !body.contains(&format!("{ZOOM_REQUIRE}: \"1\"")) {
        faults.push("no VIEW_ZOOM_TEST_REQUIRE");
    }
    if !cmd.contains("cargo test --workspace --test window_zoom_matrix_live ") {
        faults.push("no workspace run of the zoom binary");
    }
    if !threads {
        faults.push("no --test-threads=N ending the command");
    }
    if body.contains("VIEW_ZOOM_MATRIX") {
        faults.push("VIEW_ZOOM_MATRIX set");
    }
    faults
}

/// A CI job that stands the window-zoom cells down in its suite runs them
/// in a step of its own, whatever the suite did, so moving, narrowing or
/// dropping that step loses no cell on a push without failing here.
#[test]
fn every_job_standing_the_zoom_cells_down_runs_them() {
    let root = repo_root();
    let binary =
        std::fs::read_to_string(root.join("crates/view-oracle/tests/window_zoom_matrix_live.rs"))
            .unwrap();
    for name in [ZOOM_OWN_STEP, ZOOM_REQUIRE] {
        assert!(
            binary.contains(&format!("\"{name}\"")),
            "the zoom binary no longer reads {name}"
        );
    }
    let ci = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    assert!(
        ci.contains(ZOOM_OWN_STEP),
        "ci.yml no longer stands the zoom cells down"
    );
    let missing = zoom_cells_stood_down_and_never_run(&ci);
    assert!(
        missing.is_empty(),
        "these jobs name {ZOOM_OWN_STEP} and have no step with `{ZOOM_STEP_IF}` \
         and `{ZOOM_STEP_RUN}`: {missing:?}"
    );
    let taskfile = std::fs::read_to_string(root.join("Taskfile.yml")).unwrap();
    let faults = zoom_target_faults(&taskfile);
    assert!(
        faults.is_empty(),
        "Taskfile.yml's {ZOOM_TARGET}: {faults:?}"
    );
}

const ZOOM_SUITE: &str =
    "name: CI\n\njobs:\n  ci:\n    steps:\n      - name: Run CI suite\n        \
     run: |\n          export VIEW_ZOOM_TEST_OWN_STEP=1\n          task ci\n";

/// The zoom step as `ci.yml` writes it, with `if` set to `cond`.
fn zoom_step(cond: &str) -> String {
    format!(
        "      - name: Run the window-zoom cells\n        {cond}\n        run: task test:zoom\n"
    )
}

#[test]
fn the_zoom_walk_passes_a_job_that_runs_the_cells_in_their_own_step() {
    let good = format!("{ZOOM_SUITE}\n{}", zoom_step("if: ${{ !cancelled() }}"));
    assert!(zoom_cells_stood_down_and_never_run(&good).is_empty());
}

#[test]
fn the_zoom_walk_names_a_job_whose_step_is_gone() {
    assert_eq!(zoom_cells_stood_down_and_never_run(ZOOM_SUITE), ["ci"]);
}

#[test]
fn the_zoom_walk_names_a_job_whose_step_runs_on_one_system() {
    let narrowed = format!(
        "{ZOOM_SUITE}\n{}",
        zoom_step("if: ${{ !cancelled() && runner.os == 'Linux' }}")
    );
    assert_eq!(zoom_cells_stood_down_and_never_run(&narrowed), ["ci"]);
}

#[test]
fn the_zoom_walk_names_a_job_whose_step_never_runs() {
    let off = format!("{ZOOM_SUITE}\n{}", zoom_step("if: false"));
    assert_eq!(zoom_cells_stood_down_and_never_run(&off), ["ci"]);
}

#[test]
fn the_zoom_walk_names_a_job_standing_the_cells_down_in_its_env() {
    let job_env = "name: CI\n\njobs:\n  ci:\n    env:\n      VIEW_ZOOM_TEST_OWN_STEP: 1\n    \
         steps:\n      - name: Run CI suite\n        run: task ci\n";
    assert_eq!(zoom_cells_stood_down_and_never_run(job_env), ["ci"]);
    let workflow_env = "name: CI\n\nenv:\n  VIEW_ZOOM_TEST_OWN_STEP: \"1\"\n\njobs:\n  ci:\n    \
         steps:\n      - name: Run CI suite\n        run: task ci\n";
    assert_eq!(zoom_cells_stood_down_and_never_run(workflow_env), ["ci"]);
}

#[test]
fn the_zoom_target_walk_names_each_fault() {
    let good = "tasks:\n  test:zoom:\n    env:\n      VIEW_ZOOM_TEST_REQUIRE: \"1\"\n    \
         cmd: bash scripts/hold-awake.sh cargo test --workspace --test window_zoom_matrix_live \
         -- --test-threads=16\n\n  next:\n    cmd: VIEW_ZOOM_MATRIX=full true\n";
    assert!(zoom_target_faults(good).is_empty());
    assert_eq!(
        zoom_target_faults(&good.replace("--test-threads=16", "--test-threads=16 s04::")),
        ["no --test-threads=N ending the command"]
    );
    assert_eq!(
        zoom_target_faults(&good.replace("--workspace", "-p view-oracle")),
        ["no workspace run of the zoom binary"]
    );
    assert_eq!(
        zoom_target_faults(
            &good.replace("VIEW_ZOOM_TEST_REQUIRE: \"1\"", "VIEW_ZOOM_MATRIX: full")
        ),
        ["no VIEW_ZOOM_TEST_REQUIRE", "VIEW_ZOOM_MATRIX set"]
    );
    assert_eq!(zoom_target_faults("tasks:\n"), ["no test:zoom target"]);
}

/// The step that clears the editors' per-run folders before anything in
/// the job starts one, as `ci.yml` writes its `run` line.
const VIEW_RUN_CLEAR: &str = "run: rm -rf target/view-run";

/// The jobs of `ci` that restore `Swatinem/rust-cache` and run `task ci` or
/// a `task test` target with no [`VIEW_RUN_CLEAR`] step before the first
/// such step, each named.
fn cached_jobs_keeping_view_run(ci: &str) -> Vec<String> {
    let runs_suite = |step: &str| {
        step.lines().any(|line| {
            let line = line.trim();
            let cmd = line.strip_prefix("run: ").unwrap_or(line);
            cmd == "task ci"
                || cmd.starts_with("task ci ")
                || cmd == "task test"
                || cmd.starts_with("task test ")
                || cmd.starts_with("task test:")
        })
    };
    ci_jobs(ci)
        .into_iter()
        .filter(|(_, text)| text.contains("uses: Swatinem/rust-cache@"))
        .filter_map(|(job, text)| {
            let steps = job_steps(text);
            let first = steps.iter().position(|step| runs_suite(step))?;
            let cleared = steps[..first]
                .iter()
                .any(|step| step_has_line(step, VIEW_RUN_CLEAR));
            (!cleared).then(|| job.to_owned())
        })
        .collect()
}

/// `target/view-run` holds per-run folders an editor refuses once another
/// user may write to them, and a Windows cache restore brings them back
/// that way, so every cached job clears it before its suite starts one.
#[test]
fn every_cached_suite_job_clears_the_per_run_folders_first() {
    let ci = std::fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    assert!(
        ci.contains(VIEW_RUN_CLEAR),
        "ci.yml clears no per-run folder"
    );
    let missing = cached_jobs_keeping_view_run(&ci);
    assert!(
        missing.is_empty(),
        "these jobs restore a rust-cache and run the suite with no `{VIEW_RUN_CLEAR}` \
         step before it: {missing:?}"
    );
}

#[test]
fn the_per_run_walk_names_a_cached_job_that_clears_too_late_or_never() {
    let cache = "      - uses: Swatinem/rust-cache@v2\n";
    let clear = "      - name: Remove the per-run folders\n        run: rm -rf target/view-run\n";
    let suite = "      - name: Run CI suite\n        run: |\n          task ci\n";
    let zoom = "      - run: task test:zoom\n";
    let job = |steps: &str| format!("name: CI\n\njobs:\n  ci:\n    steps:\n{steps}");
    assert!(cached_jobs_keeping_view_run(&job(&format!("{cache}{clear}{suite}"))).is_empty());
    assert_eq!(
        cached_jobs_keeping_view_run(&job(&format!("{cache}{suite}"))),
        ["ci"]
    );
    assert_eq!(
        cached_jobs_keeping_view_run(&job(&format!("{cache}{suite}{clear}"))),
        ["ci"]
    );
    assert_eq!(
        cached_jobs_keeping_view_run(&job(&format!("{cache}{zoom}"))),
        ["ci"]
    );
    assert!(cached_jobs_keeping_view_run(&job(suite)).is_empty());
}

/// The release stages no bundle without the adapter tarball, and every leg
/// that asks the staged binary for its engine pin asks it for the adapter it
/// ships with in the same arm, so the name the tarball is staged under and
/// the name the binary reads are proven to agree wherever the binary runs.
/// The same arm installs the archive the step wrote into an empty folder.
#[test]
fn every_release_leg_that_checks_its_engine_checks_its_adapter() {
    let release =
        std::fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    let stage = release
        .find("package-bundle.sh stage")
        .expect("release.yml stages no bundle");
    let required = release
        .find(": \"${VIEW_ADAPTER_TARBALL:?")
        .expect("the bundle step does not require VIEW_ADAPTER_TARBALL");
    assert!(
        required < stage,
        "VIEW_ADAPTER_TARBALL is required only after the stage ran"
    );
    let archived = release
        .find("package-bundle.sh archive \"$root\" \"$PWD/$out\"")
        .expect("the bundle step archives no bundle");
    let mut arms = 0;
    for (at, _) in release.match_indices("--version | head -1 | grep -F \"${ENGINE_PIN#v}\"") {
        let arm = &release[at..];
        let arm = &arm[..arm.find(";;").expect("the engine check's arm closes")];
        assert!(
            arm.contains("/bin/view${suffix}\" doctor ai)")
                && arm.contains("grep -F 'bundled with this install' <<<"),
            "an arm checks the engine and not the adapter: {arm}"
        );
        assert!(
            arm.contains(
                "cargo run --locked -p view-harness --bin install-artifact -- \
                 --artifact \"$PWD/$out\" --unsigned"
            ) && archived < at,
            "an arm checks the engine and does not install the archive it \
             made into an empty folder with a dev build of the harness: {arm}"
        );
        assert!(
            !arm.contains("--this-machine-only"),
            "a release arm accepts a bundle that loads libraries from this \
             runner's own folders: {arm}"
        );
        arms += 1;
    }
    assert!(arms > 0, "release.yml checks no staged engine");
}

/// Each job under `jobs:` in `ci`, by its key, with its text up to the next
/// job's key.
fn ci_jobs(ci: &str) -> Vec<(&str, &str)> {
    let Some(jobs) = ci.find("\njobs:\n").map(|at| at + "\njobs:\n".len()) else {
        return Vec::new();
    };
    let mut starts: Vec<usize> = Vec::new();
    let mut at = jobs;
    for line in ci[jobs..].split_inclusive('\n') {
        let key = line
            .strip_prefix("  ")
            .filter(|rest| !rest.starts_with([' ', '#']) && rest.trim_end().ends_with(':'));
        if key.is_some() {
            starts.push(at);
        }
        at += line.len();
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| {
            let text = &ci[start..starts.get(n + 1).copied().unwrap_or(ci.len())];
            let name = text.trim_start().split(':').next().unwrap_or_default();
            (name, text)
        })
        .collect()
}

/// The offset and `path` of every `actions/upload-artifact` step in `ci`,
/// the path empty for one that names none.
fn upload_paths(ci: &str) -> Vec<(usize, String)> {
    let mut paths = Vec::new();
    let mut lines = ci.split_inclusive('\n');
    let mut at = 0;
    while let Some(line) = lines.next() {
        let start = at;
        at += line.len();
        if !line.trim().starts_with("uses: actions/upload-artifact") {
            continue;
        }
        let path = lines
            .by_ref()
            .inspect(|line| at += line.len())
            .take_while(|line| !line.trim_start().starts_with("- "))
            .find_map(|line| line.trim().strip_prefix("path:"))
            .map_or_else(String::new, |path| path.trim().to_string());
        paths.push((start, path));
    }
    paths
}

/// Every `.sh` file under `dir`, recursively.
fn shell_scripts(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            found.extend(shell_scripts(&path));
        } else if path.extension().is_some_and(|ext| ext == "sh") {
            found.push(path);
        }
    }
    found
}

/// Every capture in `text` whose command can exit non-zero and whose guard
/// below it therefore never runs, as (line number, the assignment's first
/// line trimmed).
fn guards_behind_an_errexit(text: &str) -> Vec<(usize, String)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    for (index, line) in text.lines().enumerate() {
        let start = at;
        at += line.len() + 1;
        let Some(name) = captured_name(line) else {
            continue;
        };
        let open = start + line.find("=$(").unwrap_or_default() + 1;
        let Some(end) = substitution_end(bytes, open) else {
            continue;
        };
        if !FALLIBLE.iter().any(|cmd| text[open..end].contains(cmd)) {
            continue;
        }
        // either side of the closing paren: `$(... || true)` forces the
        // substitution's own status the same way `$(...) || true` forces
        // the assignment's
        let rest_of_line = text[end..].lines().next().unwrap_or_default();
        if rest_of_line.contains("||") || text[open..end].contains("|| true") {
            continue;
        }
        let after = &text[end..text.len().min(end + GUARD_REACH)];
        if [format!("-n \"${name}\""), format!("-z \"${name}\"")]
            .iter()
            .any(|test| after.contains(test.as_str()))
        {
            found.push((index + 1, line.trim().to_string()));
        }
    }
    found
}

/// Every reader in `text` that exits at its first match while a pipe feeds
/// it, as (the line its pipeline opens on, the offending segment trimmed).
///
/// A pipeline is read as the shell reads it: comments dropped, a trailing
/// `|` or `\` continuing onto the next line, and a `|` inside quotes
/// splitting nothing -- an alternation in a pattern is not a pipeline.
fn quiet_readers_behind_a_pipe(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut statement = String::new();
    let mut opened_at = 0;
    for (index, line) in text.lines().enumerate() {
        let code = code_before_comment(line);
        if statement.is_empty() {
            if code.trim().is_empty() {
                continue;
            }
            opened_at = index + 1;
        }
        statement.push_str(code);
        if continues_onto_the_next_line(code) {
            statement.push(' ');
            continue;
        }
        found.extend(
            pipeline_segments(&statement)
                .into_iter()
                .skip(1)
                .filter(|segment| reads_quietly(segment))
                .map(|segment| (opened_at, segment.trim().to_string())),
        );
        statement.clear();
    }
    found
}

/// `line` up to the `#` that starts a comment on it, if one does.
///
/// Quote state is per line rather than carried across them, which is the
/// walk's one stated ceiling: a quoted `#` inside a string a statement
/// continues past would end the reading of that line early. Carrying the
/// state instead would desync the whole file on the first heredoc, so the
/// narrower reading is the safer one -- the truncation can only lose code
/// from the line, never add any.
///
/// What the statement walk built on it then reports can go either way: a
/// heredoc body or a quoted block whose line reads as a pipeline is read
/// as one, and can be reported where no condition exists. That direction
/// is loud -- a named line in a failing assertion, not a silent miss -- so
/// it is the safe one to be wrong in; a second, differently-written sweep
/// of the population is what says nothing is being missed today.
fn code_before_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    for (index, &byte) in bytes.iter().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'\'' || byte == b'"' => quote = Some(byte),
            // a `#` is a comment only where a word can start, which is why
            // `$x#y` and `a#b` are not comments
            None if byte == b'#'
                && index
                    .checked_sub(1)
                    .is_none_or(|before| bytes[before].is_ascii_whitespace()) =>
            {
                return &line[..index];
            }
            None => {}
        }
    }
    line
}

/// Whether the shell would read the next line as part of this statement: a
/// line ending in a backslash, or in the `|` a pipeline is continued past.
fn continues_onto_the_next_line(code: &str) -> bool {
    let trimmed = code.trim_end();
    trimmed.ends_with('\\') || (trimmed.ends_with('|') && !trimmed.ends_with("||"))
}

/// `statement` split at the `|` characters the shell would, so segment `n`
/// reads what segment `n - 1` writes.
fn pipeline_segments(statement: &str) -> Vec<&str> {
    let bytes = statement.as_bytes();
    let mut segments = Vec::new();
    let mut quote: Option<u8> = None;
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') if byte == b'\\' => index += 1,
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'\'' || byte == b'"' => quote = Some(byte),
            // `||` runs a command on a status, it does not feed one
            None if byte == b'|' => {
                if bytes.get(index + 1) == Some(&b'|') {
                    index += 1;
                } else if index == 0 || bytes[index - 1] != b'|' {
                    segments.push(&statement[start..index]);
                    start = index + 1;
                }
            }
            None => {}
        }
        index += 1;
    }
    segments.push(&statement[start..]);
    segments
}

/// Whether `segment` runs a grep that exits at its first match, which is
/// what leaves the pipeline's status describing the producer's death rather
/// than the search's answer.
///
/// The reader is looked for past what can stand in front of it and change
/// nothing about it: a negation, a `NAME=value` the command runs with, and
/// the wrappers that run another command. A wrapper's own flags are where
/// this stops -- `sudo -n grep -q` reads as no grep at all -- which is the
/// second stated ceiling of the walk, beside the per-line quote state at
/// [`code_before_comment`]. This one can only under-report; the population
/// carries neither spelling today.
fn reads_quietly(segment: &str) -> bool {
    let mut words = segment.split_whitespace().skip_while(|word| {
        matches!(*word, "!" | "sudo" | "env" | "command" | "nice" | "stdbuf")
            || word.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            })
    });
    if !words
        .next()
        .is_some_and(|word| matches!(word, "grep" | "egrep" | "fgrep" | "zgrep"))
    {
        return false;
    }
    words.any(|word| word.starts_with('-') && word != "--" && word.contains('q'))
}

/// The name `line` captures a command substitution into, if it does.
fn captured_name(line: &str) -> Option<&str> {
    let head = line.split("=$(").next()?;
    if head.len() == line.len() {
        return None;
    }
    let name = head
        .trim()
        .rsplit(' ')
        .next()
        .filter(|name| !name.is_empty())?;
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
        .then_some(name)
}

/// The byte just past the `)` closing the `$(` at `open`, tracking the
/// quotes a shell tracks -- a `)` inside `"^($A|$B)$"` closes nothing.
fn substitution_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 1_usize;
    let mut quote: Option<u8> = None;
    let mut index = open + 2;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') if byte == b'\\' => index += 1,
            Some(open_quote) if byte == open_quote => quote = None,
            Some(_) => {}
            None => match byte {
                b'\'' | b'"' => quote = Some(byte),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                _ => {}
            },
        }
        index += 1;
    }
    None
}
