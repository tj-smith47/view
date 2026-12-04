//! The open hand-off against bare nvim over every way a `SwapExists`
//! handler can answer, report and fail, and every way the edit it answers
//! is made.
//!
//! A case is one handler, one swap file and one edit: [`population`] builds
//! the axes (handler language, failure shape, reporter, answer and when it
//! is set, invocation, pattern spelling, engine state and swap state), and
//! `fixtures/open_handoff_population/probes.txt` adds the shapes reviews
//! probed by hand. A cell is a case typed or sent as a request, run once in
//! bare nvim and once in nvim with the chunk `docs/open-handoff-wire-capture.md`
//! publishes, and its verdict is the set of fields that differ between the
//! two, or `SAME`. `fixtures/open_handoff_population/verdicts.tsv` holds every
//! cell's expected verdict and the cause it is ledgered under. A run fails on
//! any cell whose verdict is another, which includes a cell that now matches
//! nvim where a difference was expected, so a fix moves its cells to `SAME` in
//! the file in the commit that makes it.
//! `every_cause_fits_the_cells_it_labels` holds each cause to the cells its
//! row in the plan's ledger can describe, from the request, answer,
//! invocation, reporter and differing fields, and
//! `every_hand_checked_cell_carries_the_cause_its_values_show` holds the
//! causes read by hand off recorded values.
//!
//! `task test` runs the cells marked `cover`: every pair of axis values, a
//! cell of every cause, and the probes, which
//! `every_pair_of_axis_values_and_every_probe_is_in_the_cover_set` and
//! `every_cause_has_a_cell_in_the_cover_set` hold the file to.
//! `task handoff:population` runs every cell.
//! `VIEW_HANDOFF_POPULATION_RANGE=a..b` narrows a run to the cases with those
//! indices, `VIEW_HANDOFF_POPULATION_MATCH=<text>` to the cases whose id
//! holds that text, `VIEW_HANDOFF_POPULATION_RECORD=<file>` writes each cell's
//! differing values to `<file>` as JSON lines, and
//! `VIEW_HANDOFF_POPULATION_WORKERS` sets how many cases run at once.
//!
//! The verdicts are Linux nvim's at the version `.engine-pin` names; no other
//! platform has been recorded.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use rmpv::Value;
use view_test_support::{host_deadline, ScratchDir};

const PAGE: &str = include_str!("../../../docs/open-handoff-wire-capture.md");
const PROBES: &str = include_str!("fixtures/open_handoff_population/probes.txt");
const VERDICTS: &str = include_str!("fixtures/open_handoff_population/verdicts.tsv");

/// The hand-off's chunk, out of the fence the wire capture publishes it in,
/// which `nvim_api.rs`'s fence walk holds byte for byte to the shipped const.
fn chunk() -> &'static str {
    let (_, rest) = PAGE
        .split_once("verbatim `OPEN_HANDOFF_CHUNK`:\n\n```lua\n")
        .expect("the capture publishes OPEN_HANDOFF_CHUNK");
    rest.split_once("\n```\n").expect("the fence closes").0
}

// ---- the population -------------------------------------------------------

/// The Vimscript lines a handler reports through, `rep` standing for the text.
const VIM_REPORTERS: &[(&str, &str)] = &[
    ("v-echoerr", "echoerr 'rep'"),
    ("v-throw", "throw 'rep'"),
    ("v-nosuchfn", "call NoSuch()"),
    ("v-let-undef", "let g:x = g:nosuch"),
    ("v-set-bad", "set nosuchoption"),
    ("v-echomsg", "echomsg 'rep'"),
    ("v-echo", "echo 'rep'"),
    ("v-errwriteln", "call nvim_err_writeln('rep')"),
    ("v-errwriteln-ml", r#"call nvim_err_writeln("l1\nl2")"#),
    ("v-errwriteln-empty", "call nvim_err_writeln('')"),
    (
        "v-echo-err",
        "call nvim_echo([['rep']], v:true, {'err': v:true})",
    ),
    ("v-notify", "call v:lua.vim.notify('rep', 4)"),
    ("v-lua-errwriteln", "lua vim.api.nvim_err_writeln('rep')"),
    ("v-lua-error", "lua error('rep')"),
    ("v-execute-echoerr", r#"execute 'echoerr "rep"'"#),
    ("v-func-echoerr", "call F()"),
    ("v-user-au", "doautocmd User Boom"),
    ("v-silent-echoerr", "silent! echoerr 'rep'"),
    ("v-set-errmsg", "let v:errmsg = 'rep'"),
    ("v-none", ""),
];

/// The Lua statements a handler reports through.
const LUA_REPORTERS: &[(&str, &str)] = &[
    ("l-error", "error('rep')"),
    (
        "l-error-tbl",
        "error(setmetatable({}, {__tostring = function() return 'rep' end}))",
    ),
    ("l-error-nil", "error(nil)"),
    ("l-errwriteln", "vim.api.nvim_err_writeln('rep')"),
    ("l-errwriteln-ml", r"vim.api.nvim_err_writeln('l1\nl2')"),
    ("l-errwriteln-empty", "vim.api.nvim_err_writeln('')"),
    ("l-errwrite-nl", r"vim.api.nvim_err_write('rep\n')"),
    ("l-errwrite-nonl", "vim.api.nvim_err_write('rep')"),
    (
        "l-echo-err",
        "vim.api.nvim_echo({{'rep'}}, true, {err = true})",
    ),
    (
        "l-echo-err-nohist",
        "vim.api.nvim_echo({{'rep'}}, false, {err = true})",
    ),
    (
        "l-echo-err-chunks",
        "vim.api.nvim_echo({{'a', 'WarningMsg'}, {'b'}}, true, {err = true})",
    ),
    ("l-echo", "vim.api.nvim_echo({{'rep'}}, true, {})"),
    ("l-notify-err", "vim.notify('rep', vim.log.levels.ERROR)"),
    ("l-notify-warn", "vim.notify('rep', vim.log.levels.WARN)"),
    ("l-print", "print('rep')"),
    ("l-vimprint", "vim.print('rep')"),
    ("l-cmd-echoerr", r#"vim.cmd('echoerr "rep"')"#),
    ("l-cmd-echomsg", r#"vim.cmd('echomsg "rep"')"#),
    ("l-outwrite", r"vim.api.nvim_out_write('rep\n')"),
    ("l-cached-errwriteln", "_G.AX_W('rep')"),
    ("l-cached-echo", "_G.AX_E({{'rep'}}, true, {err = true})"),
    ("l-cached-notify", "_G.AX_N('rep', 4)"),
    ("l-nvim-command", r#"vim.api.nvim_command('echoerr "rep"')"#),
    ("l-exec2", r#"vim.api.nvim_exec2('echoerr "rep"', {})"#),
    ("l-set-errmsg", "vim.v.errmsg = 'rep'"),
    ("l-none", ""),
];

/// Reporters taken before the hand-off loads, for the `l-cached-*` rows.
const PRELUA: &str =
    "_G.AX_W = vim.api.nvim_err_writeln _G.AX_E = vim.api.nvim_echo _G.AX_N = vim.notify";

const VIM_SHAPES: &[&str] = &["top", "top2", "func", "func2", "abort", "trync", "tryfin"];
const LUA_SHAPES: &[&str] = &["top", "twice", "then-error", "pcall", "sched"];

/// `b:` set before the report, `a:` after it (with `o` before), `n:` none,
/// the key typed at nvim's prompt.
const ANSWERS: &[&str] = &[
    "b:o", "b:e", "b:r", "b:d", "b:q", "b:a", "a:e", "a:q", "n:o", "n:e", "n:q",
];

const INVOCATIONS: &[(&str, &str)] = &[
    ("plain", "edit {f}"),
    ("silent", "silent edit {f}"),
    ("silent!", "silent! edit {f}"),
    ("keepalt", "keepalt edit {f}"),
    ("redir", "redir => g:cap | edit {f} | redir END"),
    (
        "try",
        "try | edit {f} | catch | let g:caught = v:exception | endtry",
    ),
    ("feedkeys", r#"call feedkeys(":edit {f}\r", "x")"#),
    ("normal", r#"execute "normal :edit {f}\r""#),
    ("bufload", "call bufload(bufadd('{q}'))"),
    ("second", "edit {f} | bwipe! | edit {f}"),
];

/// The reporters tiers B and C cross with their own axis.
const FEW_REPORTERS: &[&str] = &[
    "v-echoerr",
    "v-throw",
    "v-nosuchfn",
    "v-echomsg",
    "v-func-echoerr",
    "v-notify",
    "l-error",
    "l-errwriteln",
    "l-notify-err",
    "l-echo-err",
    "l-print",
    "v-none",
];

/// Pattern, file, and the option the pattern needs.
const PATTERNS: &[(&str, &str, &str)] = &[
    ("*", "s/.png", ""),
    ("s/*", "s/.png", ""),
    ("*.png", "s/.png", ""),
    ("S/*", "s/.png", "set fileignorecase"),
    ("s/{.png,x}", "s/.png", ""),
    ("S/{.PNG,x}", "s/.png", "set fileignorecase"),
    ("s/[.]png", "s/.png", ""),
    ("S/[[:alpha:].]PNG", "s/.png", "set fileignorecase"),
    ("S/[]x.]PNG", "s/.png", "set fileignorecase"),
    ("**/s/*", "s/.png", ""),
    ("$PD/s/*", "s/.png", ""),
    ("s/[!x]png", "s/.png", ""),
    (r"s/a\,b/*", "s/a,b/.png", ""),
    ("*/s/*", "s/.png", ""),
    ("s/?png", "s/.png", ""),
    ("S/[[=.=]]PNG", "s/.png", "set fileignorecase"),
];

/// Engine state: the command run before the edit, and whether the UI takes
/// `ext_messages`.
const STATES: &[(&str, &str, bool)] = &[
    ("base", "", true),
    ("ei", "set eventignore=BufReadPre", true),
    ("eiw", "setlocal eventignorewin=BufReadPre", true),
    ("brp", "autocmd BufReadPre * let g:brp = 1", true),
    ("ch0", "set cmdheight=0", true),
    ("noext", "", false),
    ("fic", "set fileignorecase", true),
    ("shmA", "set shortmess+=A", true),
    ("rofile", "call setfperm('s/.png', 'r--r--r--')", true),
];

const SWAPS: &[&str] = &["orphan", "live", "stale", "none"];

#[derive(Clone, Debug, Default)]
struct Case {
    id: String,
    file: String,
    pat: String,
    swap: String,
    edit: String,
    key: Option<String>,
    /// A handler command after `let g:h += 1 | `.
    hraw: String,
    /// A Lua handler.
    cb: String,
    /// A handler command after the default answer `o`.
    h: String,
    pre: String,
    prelua: String,
    ext: bool,
    link: bool,
}

#[derive(Default)]
struct Handler {
    hraw: String,
    cb: String,
    pre: String,
    key: Option<String>,
}

fn reporter(name: &str) -> &'static str {
    VIM_REPORTERS
        .iter()
        .chain(LUA_REPORTERS)
        .find(|(id, _)| *id == name)
        .map(|(_, line)| *line)
        .expect("a reporter the tables name")
}

/// The answer set before the report, after it, and the key typed at nvim's
/// prompt.
fn answer(spec: &str) -> (String, String, Option<String>) {
    let (when, x) = spec.split_once(':').expect("when:answer");
    let before = match when {
        "b" => x,
        "a" => "o",
        _ => "",
    };
    let after = if when == "a" { x } else { "" };
    let key = (when == "n").then(|| x.to_owned());
    (before.to_owned(), after.to_owned(), key)
}

/// The handler for one reporter, shape and answer, or why that member is
/// the same case as another.
fn handler(rep_id: &str, shape: &str, spec: &str) -> Result<Handler, &'static str> {
    let rep = reporter(rep_id);
    let vim = rep_id.starts_with("v-");
    if rep.is_empty() && shape != "top" {
        return Err(
            "no report: the shape has nothing to stop or repeat, so it equals the top shape",
        );
    }
    if rep.is_empty() && spec.starts_with("a:") {
        return Err("no report: an answer after nothing equals the same answer before");
    }
    if !vim && matches!(shape, "twice" | "then-error") && rep_id.starts_with("l-error") {
        return Err(
            "the line after a Lua error() is unreachable, so the shape equals the top shape",
        );
    }
    let (before, after, key) = answer(spec);
    let set = |x: &str, vim: bool| {
        if x.is_empty() {
            Vec::new()
        } else if vim {
            vec![format!("let v:swapchoice = '{x}'")]
        } else {
            vec![format!("vim.v.swapchoice = '{x}'")]
        }
    };
    let (pre_b, post) = (set(&before, vim), set(&after, vim));
    if !vim {
        let mut body = pre_b;
        match shape {
            "top" => body.push(rep.to_owned()),
            "twice" => body.extend([rep.to_owned(), rep.replace("'rep'", "'rep2'")]),
            "then-error" => body.extend([rep.to_owned(), "error('z')".to_owned()]),
            "pcall" => body.push(format!("pcall(function() {rep} end)")),
            _ => body.push(format!("vim.schedule(function() {rep} end)")),
        }
        body.extend(post);
        let body: Vec<String> = body.into_iter().filter(|x| !x.is_empty()).collect();
        return Ok(Handler {
            cb: format!("vim.g.h = vim.g.h + 1 {}", body.join(" ")),
            key,
            ..Handler::default()
        });
    }
    let two = matches!(shape, "top2" | "func2");
    let mut body = pre_b.clone();
    if !rep.is_empty() {
        body.push(rep.to_owned());
    }
    if two {
        body.push(rep.replace("rep", "rep2"));
    }
    body.extend(post.iter().cloned());
    if matches!(shape, "top" | "top2") {
        if rep.starts_with("lua ") && (two || !post.is_empty()) {
            return Err(":lua takes the rest of a bar-joined line, so nothing can follow it on the handler line");
        }
        let hraw = if body.is_empty() {
            "let g:h += 0".to_owned()
        } else {
            body.join(" | ")
        };
        return Ok(Handler {
            hraw,
            key,
            ..Handler::default()
        });
    }
    let tail = if post.is_empty() {
        vec!["let g:ran = 1".to_owned()]
    } else {
        post
    };
    let lines = match shape {
        "trync" => [
            pre_b,
            vec!["try".into(), rep.into()],
            tail,
            vec!["endtry".into()],
        ]
        .concat(),
        "tryfin" => [
            pre_b,
            vec!["try".into(), rep.into(), "finally".into()],
            tail,
            vec!["endtry".into()],
        ]
        .concat(),
        _ => body,
    };
    let abort = if shape == "abort" { " abort" } else { "" };
    Ok(Handler {
        hraw: "call G()".into(),
        pre: format!("function! G(){abort}\n{}\nendfunction", lines.join("\n")),
        key,
        ..Handler::default()
    })
}

fn invocation(name: &str, file: &str) -> String {
    let (_, edit) = INVOCATIONS
        .iter()
        .find(|(id, _)| *id == name)
        .expect("an invocation the table names");
    edit.replace("{f}", &file.replace(',', r"\,"))
        .replace("{q}", file)
}

struct Shape<'a> {
    file: &'a str,
    pat: &'a str,
    swap: &'a str,
    pre: &'a str,
    ext: bool,
}

const PLAIN: Shape<'static> = Shape {
    file: "s/.png",
    pat: "*",
    swap: "orphan",
    pre: "",
    ext: true,
};

fn case(id: String, h: Handler, edit: String, shape: &Shape) -> Case {
    let pre = match (h.pre.is_empty(), shape.pre.is_empty()) {
        (_, true) => h.pre,
        (true, false) => shape.pre.to_owned(),
        (false, false) => format!("{}\n{}", h.pre, shape.pre),
    };
    Case {
        id,
        file: shape.file.into(),
        pat: shape.pat.into(),
        swap: shape.swap.into(),
        edit,
        key: h.key,
        hraw: h.hraw,
        cb: h.cb,
        pre,
        prelua: format!("{PRELUA} "),
        ext: shape.ext,
        ..Case::default()
    }
}

/// Every case of the three tiers, in a fixed order, then the probes. A member
/// that is the same case as one kept is left out, with its reason, by
/// [`handler`] and the two checks here.
fn population() -> Vec<Case> {
    let mut cases = Vec::new();
    let reporters = VIM_REPORTERS.iter().chain(LUA_REPORTERS).map(|(id, _)| *id);
    for rep in reporters {
        let shapes = if rep.starts_with("v-") {
            VIM_SHAPES
        } else {
            LUA_SHAPES
        };
        for shape in shapes {
            for spec in ANSWERS {
                for (inv, _) in INVOCATIONS {
                    // bufload() gives no prompt (SEA_NONE), so a key at it is n:o
                    if *inv == "bufload" && spec.starts_with("n:") && *spec != "n:o" {
                        continue;
                    }
                    let Ok(h) = handler(rep, shape, spec) else {
                        continue;
                    };
                    let id = format!("A|{rep}|{shape}|{spec}|{inv}");
                    cases.push(case(id, h, invocation(inv, "s/.png"), &PLAIN));
                }
            }
        }
    }
    // the hand-off never runs under :noautocmd, so one member stands for all
    let h = handler("l-error", "top", "b:o").expect("a kept member");
    cases.push(case(
        "A|l-error|top|b:o|noautocmd".into(),
        h,
        "noautocmd edit s/.png".into(),
        &PLAIN,
    ));
    for (pat, file, pre) in PATTERNS {
        for rep in FEW_REPORTERS {
            for spec in ["b:o", "b:e", "n:o"] {
                for inv in ["plain", "silent!", "try", "bufload"] {
                    let h = handler(rep, "top", spec).expect("a top member");
                    let shape = Shape {
                        file,
                        pat,
                        pre,
                        ..PLAIN
                    };
                    let id = format!("B|{pat}|{rep}|{spec}|{inv}");
                    cases.push(case(id, h, invocation(inv, file), &shape));
                }
            }
        }
    }
    for (state, pre, ext) in STATES {
        for swap in SWAPS {
            // with no swap file SwapExists never fires, so one member stands
            let combos: Vec<(&str, &str)> = if *swap == "none" {
                vec![("l-error", "b:o")]
            } else {
                FEW_REPORTERS
                    .iter()
                    .flat_map(|rep| ["b:o", "b:e", "b:r", "b:q", "n:o"].map(|a| (*rep, a)))
                    .collect()
            };
            for (rep, spec) in combos {
                for inv in ["plain", "silent!", "try", "bufload"] {
                    let h = handler(rep, "top", spec).expect("a top member");
                    let shape = Shape {
                        swap,
                        pre,
                        ext: *ext,
                        ..PLAIN
                    };
                    let id = format!("C|{state}|{swap}|{rep}|{spec}|{inv}");
                    cases.push(case(id, h, invocation(inv, "s/.png"), &shape));
                }
            }
        }
    }
    cases.extend(probes());
    cases
}

/// The shapes earlier reviews probed by hand. `{P}` in a pattern is the
/// directory the case's files are in.
fn probes() -> Vec<Case> {
    PROBES
        .split("\n\n")
        .filter(|block| block.lines().any(|line| !line.starts_with('#')))
        .map(|block| {
            let mut p: HashMap<&str, String> = block
                .lines()
                .filter(|line| !line.starts_with('#'))
                .map(|line| {
                    let (name, value) = line.split_once(' ').expect("a field and its value");
                    (name, unescape(value))
                })
                .collect();
            let mut field = |name: &str| p.remove(name).unwrap_or_default();
            Case {
                id: field("id"),
                file: field("file"),
                pat: field("pat"),
                swap: Some(field("swap"))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "orphan".to_owned()),
                edit: field("edit"),
                cb: field("cb"),
                h: field("h"),
                pre: field("pre"),
                ext: true,
                link: field("link") == "true",
                ..Case::default()
            }
        })
        .collect()
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('s') => out.push(' '),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

// ---- one engine -----------------------------------------------------------

#[derive(Debug)]
enum Fail {
    /// The method that had no answer in time.
    Timeout(String),
    Error(String),
    Closed(String),
}

/// An `nvim --embed` on its stdio, killed and reaped on drop.
struct Nvim {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next: u64,
    answered: HashMap<u64, Result<Value, String>>,
    drawn: Vec<String>,
}

impl Nvim {
    /// The socket goes in `run`, which the worker empties after each case,
    /// since a killed nvim leaves it behind.
    fn spawn(run: &Path) -> Self {
        static SOCKETS: AtomicUsize = AtomicUsize::new(0);
        let socket = run.join(format!("n{}", SOCKETS.fetch_add(1, Ordering::Relaxed)));
        let mut command = Command::new("nvim");
        command
            .args(["--clean", "--headless", "--embed", "--listen"])
            .arg(&socket)
            // the swap file of a buffer opened before a case names its own
            // directory goes to the state home, and one a killed nvim leaves
            // there is found by every later run of the same path
            .env("XDG_STATE_HOME", run.join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = view_proc::spawn_tied_to_this_process(command).expect("spawn nvim");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(message) = rmpv::decode::read_value(&mut reader) {
                if tx.send(message).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            rx,
            next: 0,
            answered: HashMap::new(),
            drawn: Vec::new(),
        }
    }

    fn send(&mut self, method: &str, args: Vec<Value>) -> u64 {
        self.next += 1;
        let message = Value::Array(vec![
            Value::from(0),
            Value::from(self.next),
            Value::from(method),
            Value::Array(args),
        ]);
        let mut bytes = Vec::new();
        rmpv::encode::write_value(&mut bytes, &message).expect("encode");
        // a write to an nvim that has gone is read as its closed channel
        let _ = self
            .stdin
            .write_all(&bytes)
            .and_then(|()| self.stdin.flush());
        self.next
    }

    fn take(&mut self, message: Value) {
        let Value::Array(parts) = message else { return };
        match parts.first().and_then(Value::as_u64) {
            Some(1) => {
                let id = parts.get(1).and_then(Value::as_u64).unwrap_or_default();
                let answer = match parts.get(2) {
                    Some(Value::Nil) | None => Ok(parts.get(3).cloned().unwrap_or(Value::Nil)),
                    Some(Value::Array(e)) => Err(e.get(1).map(text).unwrap_or_default()),
                    Some(e) => Err(text(e)),
                };
                self.answered.insert(id, answer);
            }
            Some(2) if parts.get(1).and_then(Value::as_str) == Some("redraw") => {
                for batch in parts.get(2).and_then(Value::as_array).into_iter().flatten() {
                    let Some(batch) = batch.as_array() else {
                        continue;
                    };
                    if batch.first().and_then(Value::as_str) != Some("msg_show") {
                        continue;
                    }
                    for shown in &batch[1..] {
                        let Some(shown) = shown.as_array() else {
                            continue;
                        };
                        let kind = shown.first().and_then(Value::as_str).unwrap_or_default();
                        let body: String = shown
                            .get(1)
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|chunk| chunk.as_array()?.get(1).map(text))
                            .collect();
                        self.drawn.push(format!("{kind}:{body}"));
                    }
                }
            }
            _ => {}
        }
    }

    fn wait(&mut self, id: u64, within: Duration) -> Result<Value, Fail> {
        let end = Instant::now() + within;
        loop {
            if let Some(answer) = self.answered.remove(&id) {
                return answer.map_err(Fail::Error);
            }
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(message) => self.take(message),
                Err(RecvTimeoutError::Timeout) => return Err(Fail::Timeout(String::new())),
                Err(RecvTimeoutError::Disconnected) => return Err(Fail::Closed(format!("{id}"))),
            }
        }
    }

    fn request(&mut self, method: &str, args: Vec<Value>) -> Result<Value, Fail> {
        let id = self.send(method, args);
        self.wait(id, host_deadline(ANSWER)).map_err(|e| match e {
            Fail::Timeout(_) => Fail::Timeout(method.to_owned()),
            e => e,
        })
    }

    fn lua(&mut self, code: &str, args: Vec<Value>) -> Result<Value, Fail> {
        self.request("nvim_exec_lua", vec![Value::from(code), Value::Array(args)])
    }

    fn input(&mut self, keys: &str) -> Result<(), Fail> {
        self.request("nvim_input", vec![Value::from(keys)])
            .map(drop)
    }

    /// `(mode, blocking)`.
    fn mode(&mut self) -> Result<(String, bool), Fail> {
        let reply = self.request("nvim_get_mode", Vec::new())?;
        let get = |name: &str| {
            reply
                .as_map()
                .into_iter()
                .flatten()
                .find(|(k, _)| k.as_str() == Some(name))
                .map(|(_, v)| v.clone())
        };
        let mode = get("mode").map(|m| text(&m)).unwrap_or_default();
        let blocking = get("blocking").and_then(|b| b.as_bool()).unwrap_or(false);
        Ok((mode, blocking))
    }
}

impl Drop for Nvim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = view_proc::wait(&mut self.child);
    }
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => String::from_utf8_lossy(s.as_bytes()).into_owned(),
        Value::Binary(b) => String::from_utf8_lossy(b).into_owned(),
        other => other.to_string(),
    }
}

/// How long one request to an nvim that is not at a prompt may take, before
/// the host's load is added.
const ANSWER: Duration = Duration::from_secs(10);
/// The pace of the drive's look at nvim's mode.
const TICK: Duration = Duration::from_millis(50);

// ---- one cell -------------------------------------------------------------

const SETUP: &str = r#"
local D, with, chunk, pat, hcmd, pre, cb, hraw, prelua = ...
vim.cmd('cd ' .. vim.fn.fnameescape(D .. '/p'))
vim.o.swapfile = true
vim.o.directory = D .. '/swp//'
vim.env.PD = D .. '/p'
if with then assert(loadstring(chunk))(0, { '*.[pP][nN][gG]' }) end
vim.g.h, vim.g.c1 = 0, 0
if prelua ~= '' then assert(loadstring(prelua))() end
local opts = { pattern = pat }
if cb ~= '' then
  opts.callback = assert(loadstring(cb))
elseif hraw ~= '' then
  opts.command = 'let g:h += 1 | ' .. hraw
elseif hcmd == '' then
  opts.callback = function()
    vim.g.h = vim.g.h + 1
    vim.v.swapchoice = 'o'
    error('one\ntwo\tthree')
  end
else
  opts.command = 'let g:h += 1 | let v:swapchoice = "o" | ' .. hcmd
end
if pat ~= '-' then vim.api.nvim_create_autocmd('SwapExists', opts) end
vim.cmd('autocmd User Boom echoerr "boom from user"')
vim.cmd('function! F()\n echoerr "from F"\nendfunction')
if pre ~= '' then vim.cmd(pre) end
vim.v.errmsg = 'PRIOR'
"#;

const HOLD: &str = "local D, file = ...
vim.cmd('cd ' .. vim.fn.fnameescape(D .. '/p'))
vim.o.directory = D .. '/swp//'
vim.o.swapfile = true
vim.cmd('e ' .. vim.fn.fnameescape(file))
vim.fn.setline(1, 'held')
vim.cmd('silent preserve')";

const STATE: &str = "return { vim.g.h, vim.v.errmsg, vim.fn.execute('messages'),
  vim.bo.readonly, vim.fn.bufname(), table.concat(vim.fn.getline(1, '$'), '|'),
  vim.fn.exists(':ViewOpenRaised'), vim.g.caught or '', vim.g.cap or '',
  vim.g.ran or '', vim.api.nvim_get_mode().mode, vim.bo.modified }";

const FIELDS: [&str; 14] = [
    "rpc", "h", "errmsg", "messages", "ro", "name", "text", "cmdleft", "caught", "cap", "ran",
    "mode", "mod", "drawn",
];

/// A worker's directory: the files of the case it runs (`p`), their swap
/// files (`swp`) and the sockets of its nvims (`run`).
struct Bench {
    dir: PathBuf,
}

impl Bench {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn fresh(&self, name: &str) {
        let _ = std::fs::remove_dir_all(self.path(name));
        std::fs::create_dir_all(self.path(name)).unwrap();
    }

    /// Writes the case's file, and a swap file for it left by an nvim that
    /// has gone, or by one still running, which is returned.
    fn prepare(&self, case: &Case) -> Result<Option<Nvim>, Fail> {
        self.fresh("p");
        self.fresh("swp");
        self.fresh("run");
        let file = self.path("p").join(&case.file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "one\ntwo\n").unwrap();
        let mut holder = None;
        if case.swap != "none" {
            let mut nvim = Nvim::spawn(&self.path("run"));
            let args = vec![
                Value::from(self.dir.display().to_string()),
                Value::from(case.file.as_str()),
            ];
            nvim.lua(HOLD, args)?;
            if case.swap == "live" {
                holder = Some(nvim);
            }
        }
        let now = SystemTime::now();
        let stamp = match case.swap.as_str() {
            "stale" => Some(now + Duration::from_secs(86_400)),
            "fresh" => None,
            _ => Some(now - Duration::from_secs(100)),
        };
        if let Some(stamp) = stamp {
            let times = std::fs::FileTimes::new()
                .set_accessed(stamp)
                .set_modified(stamp);
            std::fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_times(times)
                .unwrap();
        }
        if case.link {
            std::os::unix::fs::symlink(self.path("p").join("s"), self.path("p").join("link"))
                .unwrap();
        }
        Ok(holder)
    }

    /// One engine's reading of `case`: the field values [`FIELDS`] names.
    fn run(
        &self,
        case: &Case,
        with: bool,
        request: bool,
    ) -> Result<BTreeMap<&'static str, Value>, Fail> {
        let _holder = self.prepare(case)?;
        let mut nvim = Nvim::spawn(&self.path("run"));
        let mut ui = vec![(Value::from("ext_linegrid"), Value::from(true))];
        if case.ext {
            ui.push((Value::from("ext_messages"), Value::from(true)));
        }
        nvim.request(
            "nvim_ui_attach",
            vec![Value::from(160), Value::from(40), Value::Map(ui)],
        )?;
        let dir = self.dir.display().to_string();
        let pat = case.pat.replace("{P}", &format!("{dir}/p"));
        let args = [
            dir.as_str(),
            "",
            chunk(),
            &pat,
            &case.h,
            &case.pre,
            &case.cb,
            &case.hraw,
            &case.prelua,
        ]
        .iter()
        .enumerate()
        .map(|(n, s)| {
            if n == 1 {
                Value::from(with)
            } else {
                Value::from(*s)
            }
        })
        .collect();
        nvim.lua(SETUP, args)?;
        nvim.drawn.clear();
        let rpc = drive(&mut nvim, case, request)?;
        std::thread::sleep(Duration::from_millis(150));
        for _ in 0..8 {
            let (mode, blocking) = nvim.mode()?;
            if !blocking && mode != "r?" {
                break;
            }
            nvim.input("<CR>")?;
            std::thread::sleep(Duration::from_millis(100));
        }
        let state = nvim.lua(STATE, Vec::new())?;
        let state = state.as_array().cloned().unwrap_or_default();
        let mut fields = BTreeMap::new();
        fields.insert("rpc", Value::from(rpc));
        for (name, value) in FIELDS[1..13]
            .iter()
            .zip(state.iter().chain(std::iter::repeat(&Value::Nil)))
        {
            fields.insert(*name, value.clone());
        }
        let drawn = nvim.drawn.iter().map(|m| Value::from(m.as_str())).collect();
        fields.insert("drawn", Value::Array(drawn));
        Ok(fields.into_iter().map(|(k, v)| (k, scrub(v))).collect())
    }

    /// The fields that differ between bare nvim and the hand-off on one
    /// cell, with both values.
    fn cell(&self, case: &Case, request: bool) -> Result<Reading, Fail> {
        let nvim = self.run(case, false, request)?;
        let view = self.run(case, true, request)?;
        let mut differ = BTreeMap::new();
        for name in FIELDS {
            // a background load leaves a prompt the read-back lands before or
            // after, depending on when the Enter after it is taken
            if name == "mode" && request && case.edit.starts_with("call bufload") {
                continue;
            }
            if nvim.get(name) != view.get(name) {
                differ.insert(name, (nvim[name].clone(), view[name].clone()));
            }
        }
        Ok(Reading { differ })
    }
}

struct Reading {
    differ: BTreeMap<&'static str, (Value, Value)>,
}

impl Reading {
    fn verdict(&self) -> String {
        if self.differ.is_empty() {
            "SAME".into()
        } else {
            self.differ.keys().copied().collect::<Vec<_>>().join(",")
        }
    }
}

/// Types the edit, or sends it as a request, and answers nvim's prompt with
/// the case's key, Enter for anything else that blocks. Returns how the
/// request ended, or `typed`, with the Enters given.
fn drive(nvim: &mut Nvim, case: &Case, request: bool) -> Result<String, Fail> {
    let key = case.key.clone().unwrap_or_else(|| "<CR>".into());
    let (mut used, mut enters) = (0, 0);
    if request {
        let id = nvim.send(
            "nvim_exec_lua",
            vec![
                Value::from("return vim.cmd(...)"),
                Value::Array(vec![Value::from(case.edit.as_str())]),
            ],
        );
        let mut rpc = None;
        for _ in 0..160 {
            match nvim.wait(id, TICK) {
                Ok(v) => {
                    rpc = Some(format!("ok:{v}"));
                    break;
                }
                Err(Fail::Error(e)) => {
                    rpc = Some(format!("ERR:{e}"));
                    break;
                }
                Err(Fail::Closed(e)) => return Err(Fail::Closed(e)),
                Err(Fail::Timeout(_)) => {}
            }
            let (mode, blocking) = nvim.mode()?;
            if mode == "r?" && used < 3 {
                used += 1;
                nvim.input(&key)?;
            } else if blocking {
                enters += 1;
                nvim.input("<CR>")?;
            }
        }
        return Ok(format!(
            "{} enters={enters}",
            rpc.as_deref().unwrap_or("TIMEOUT")
        ));
    }
    nvim.input(&format!(":{}<CR>", case.edit))?;
    for _ in 0..40 {
        std::thread::sleep(TICK);
        let (mode, blocking) = nvim.mode()?;
        if mode == "r?" && used < 3 {
            used += 1;
            nvim.input(&key)?;
        } else if blocking {
            enters += 1;
            nvim.input("<CR>")?;
        } else if mode == "n" {
            break;
        }
    }
    Ok(format!("typed enters={enters}"))
}

/// A value with what changes from run to run taken out: process ids, dates,
/// addresses, and the hand-off's own `BufReadCmd` frame in a header, which
/// the chunk documents.
fn scrub(value: Value) -> Value {
    match value {
        Value::String(_) | Value::Binary(_) => Value::from(scrub_text(&text(&value))),
        Value::Array(items) => Value::Array(items.into_iter().map(scrub).collect()),
        other => other,
    }
}

fn scrub_text(s: &str) -> String {
    let s = s.replace("BufReadCmd Autocommands for \"*.[pP][nN][gG]\"..", "");
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("dated: ") {
            out.push_str("dated: X");
            rest = &after[after.find('\n').unwrap_or(after.len())..];
        } else if let Some(after) = ["process ID: ", "RUNNING: ", "process "]
            .iter()
            .find_map(|m| rest.strip_prefix(m).map(|after| (m, after)))
            .filter(|(_, after)| after.starts_with(|c: char| c.is_ascii_digit()))
        {
            out.push_str(after.0);
            out.push_str("PID");
            rest = after.1.trim_start_matches(|c: char| c.is_ascii_digit());
        } else if let Some(after) = rest
            .strip_prefix("0x")
            .filter(|a| a.starts_with(|c: char| c.is_ascii_hexdigit()))
        {
            out.push_str("ADDR");
            rest = after.trim_start_matches(|c: char| c.is_ascii_hexdigit());
        } else {
            let c = rest.chars().next().unwrap_or_default();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

// ---- the run --------------------------------------------------------------

struct Expected {
    verdict: String,
    cover: bool,
}

/// The columns of each case's line in `verdicts.tsv`: its id, then the typed
/// cell's verdict and cause, the request's verdict and cause, and `cover` or
/// `-`. `#` lines are left out.
fn verdict_rows() -> impl Iterator<Item = Vec<&'static str>> {
    VERDICTS
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|line| {
            let cols: Vec<&str> = line.split('\t').collect();
            assert_eq!(cols.len(), 6, "verdicts.tsv: {line}");
            cols
        })
}

/// Each cell's expected verdict, keyed by case id and `typed` or `request`.
fn expected() -> HashMap<(String, String), Expected> {
    let mut cells = HashMap::new();
    for cols in verdict_rows() {
        for (kind, verdict) in [("typed", cols[1]), ("request", cols[3])] {
            let cell = Expected {
                verdict: verdict.to_owned(),
                cover: cols[5] == "cover",
            };
            cells.insert((cols[0].to_owned(), kind.to_owned()), cell);
        }
    }
    cells
}

fn verdict(got: &Result<Reading, Fail>) -> String {
    match got {
        Ok(reading) => reading.verdict(),
        Err(Fail::Timeout(method)) => format!("ERROR no answer to {method}"),
        Err(e) => format!("ERROR {e:?}"),
    }
}

/// Runs every cell `pick` keeps, each up to three times until it reads as
/// expected, since a loaded host can delay a prompt past the drive's look
/// at it, and records the last reading. Returns the cells that never did.
fn sweep(pick: impl Fn(&Expected) -> bool + Sync) -> Vec<String> {
    let pin = include_str!("../../../.engine-pin").trim();
    let out = Command::new("nvim")
        .arg("--version")
        .output()
        .expect("nvim on PATH");
    let found = String::from_utf8_lossy(&out.stdout);
    let found = found.lines().next().unwrap_or_default();
    assert_eq!(
        found,
        format!("NVIM {pin}"),
        "the verdicts are nvim {pin}'s, and the nvim first on PATH is {found}; put nvim {pin} first on PATH"
    );
    let cases = population();
    let expected = expected();
    let mut ids: Vec<(&str, &str)> = cases
        .iter()
        .flat_map(|c| [(c.id.as_str(), "typed"), (c.id.as_str(), "request")])
        .collect();
    ids.sort_unstable();
    let mut listed: Vec<(&str, &str)> = expected
        .keys()
        .map(|(i, k)| (i.as_str(), k.as_str()))
        .collect();
    listed.sort_unstable();
    assert_eq!(
        ids.len(),
        listed.len(),
        "verdicts.tsv lists another population"
    );
    assert!(ids == listed, "verdicts.tsv lists another population");

    let range = std::env::var("VIEW_HANDOFF_POPULATION_RANGE")
        .ok()
        .map(|r| {
            let (a, b) = r.split_once("..").expect("RANGE is a..b");
            (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap())
        });
    let matching = std::env::var("VIEW_HANDOFF_POPULATION_MATCH").ok();
    let work: Vec<(usize, &Case)> = cases
        .iter()
        .enumerate()
        .filter(|(n, _)| range.is_none_or(|(a, b)| (a..b).contains(n)))
        .filter(|(_, c)| matching.as_ref().is_none_or(|m| c.id.contains(m.as_str())))
        .filter(|(_, c)| {
            ["typed", "request"]
                .iter()
                .any(|k| pick(&expected[&(c.id.clone(), (*k).to_owned())]))
        })
        .collect();
    let workers = std::env::var("VIEW_HANDOFF_POPULATION_WORKERS")
        .ok()
        .and_then(|w| w.parse().ok())
        .unwrap_or_else(|| view_test_support::cpus().clamp(1, 8) as usize);
    let record = std::env::var("VIEW_HANDOFF_POPULATION_RECORD")
        .ok()
        .map(|path| Mutex::new(std::fs::File::create(path).expect("record file")));
    let root = ScratchDir::for_sockets("handoff-population").expect("scratch");
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    let stalled = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for w in 0..workers {
            let bench = Bench {
                dir: root.join(format!("w{w}")),
            };
            let (work, expected, next) = (&work, &expected, &next);
            let (failed, stalled, record, pick) = (&failed, &stalled, &record, &pick);
            scope.spawn(move || {
                while let Some((_, case)) = work.get(next.fetch_add(1, Ordering::Relaxed)) {
                    for kind in ["typed", "request"] {
                        let want = &expected[&(case.id.clone(), kind.to_owned())];
                        if !pick(want) {
                            continue;
                        }
                        let got = settle(&bench, case, kind, want);
                        if matches!(got, Err(Fail::Timeout(_))) {
                            stalled.lock().unwrap().push((case, kind));
                        } else {
                            conclude(case, kind, want, &got, record.as_ref(), failed);
                        }
                    }
                }
            });
        }
    });
    // a cell that stalled every time stalled while the host did, which the
    // parallel workers make likelier; it runs again with the host to itself
    let bench = Bench {
        dir: root.join("stalled"),
    };
    for (case, kind) in stalled.into_inner().unwrap() {
        let want = &expected[&(case.id.clone(), kind.to_owned())];
        let got = settle(&bench, case, kind, want);
        conclude(case, kind, want, &got, record.as_ref(), &failed);
    }
    let mut failed = failed.into_inner().unwrap();
    failed.sort();
    failed
}

/// Runs one cell up to three times until it reads as expected.
fn settle(bench: &Bench, case: &Case, kind: &str, want: &Expected) -> Result<Reading, Fail> {
    let mut got = bench.cell(case, kind == "request");
    for _ in 1..3 {
        if verdict(&got) == want.verdict {
            break;
        }
        got = bench.cell(case, kind == "request");
    }
    got
}

/// Records the cell's reading and keeps it in `failed` where it reads other
/// than expected.
fn conclude(
    case: &Case,
    kind: &str,
    want: &Expected,
    got: &Result<Reading, Fail>,
    record: Option<&Mutex<std::fs::File>>,
    failed: &Mutex<Vec<String>>,
) {
    if let Some(record) = record {
        write_record(record, &case.id, kind, got);
    }
    if verdict(got) == want.verdict {
        return;
    }
    let mut line = format!(
        "{} {kind}: expected {} got {}",
        case.id,
        want.verdict,
        verdict(got)
    );
    if let Ok(reading) = got {
        for (name, (n, v)) in &reading.differ {
            let _ = write!(
                line,
                "\n  {name} nvim {:.300}\n  {name} view {:.300}",
                n.to_string(),
                v.to_string()
            );
        }
    }
    failed.lock().unwrap().push(line);
}

fn write_record(record: &Mutex<std::fs::File>, id: &str, kind: &str, got: &Result<Reading, Fail>) {
    let json = |v: &Value| match v {
        Value::Nil => "null".to_owned(),
        Value::Boolean(b) => b.to_string(),
        Value::Integer(i) => i.as_i64().map_or("null".to_owned(), |i| i.to_string()),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|i| json_str(&text(i)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => json_str(&text(other)),
    };
    let head = format!("\"id\":{},\"kind\":{}", json_str(id), json_str(kind));
    let line = match got {
        Ok(reading) => {
            let status = if reading.differ.is_empty() {
                "SAME"
            } else {
                "DIFF"
            };
            let fields: Vec<String> = reading.differ.keys().map(|k| json_str(k)).collect();
            let nv: Vec<String> = reading
                .differ
                .iter()
                .map(|(k, (n, v))| format!("{}:[{},{}]", json_str(k), json(n), json(v)))
                .collect();
            format!(
                "{{{head},\"status\":\"{status}\",\"fields\":[{}],\"nv\":{{{}}}}}",
                fields.join(","),
                nv.join(",")
            )
        }
        Err(e) => format!(
            "{{{head},\"status\":\"ERROR\",\"error\":{}}}",
            json_str(&format!("{e:?}"))
        ),
    };
    let mut file = record.lock().unwrap();
    writeln!(file, "{line}").unwrap();
}

fn json_str(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn report(failed: &[String]) {
    assert!(
        failed.is_empty(),
        "{} cells read other than verdicts.tsv expects:\n{}",
        failed.len(),
        failed
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn the_cover_set_differs_from_nvim_only_where_its_verdicts_say() {
    if std::env::var("VIEW_HANDOFF_POPULATION").is_ok_and(|m| m == "full") {
        return;
    }
    report(&sweep(|e| e.cover));
}

#[test]
fn every_cell_differs_from_nvim_only_where_its_verdicts_say() {
    if !std::env::var("VIEW_HANDOFF_POPULATION").is_ok_and(|m| m == "full") {
        view_test_support::announce_skip(
            "every_cell_differs_from_nvim_only_where_its_verdicts_say",
            "the full population runs under task handoff:population",
        );
        return;
    }
    report(&sweep(|_| true));
}

#[test]
fn every_cause_has_a_cell_in_the_cover_set() {
    let (mut all, mut covered) = (BTreeSet::new(), BTreeSet::new());
    for cols in verdict_rows() {
        for cause in [cols[2], cols[4]].into_iter().filter(|c| *c != "-") {
            all.insert(cause);
            if cols[5] == "cover" {
                covered.insert(cause);
            }
        }
    }
    let missing: Vec<_> = all.difference(&covered).collect();
    assert!(missing.is_empty(), "causes with no cover cell: {missing:?}");
}

/// Reporters that leave the handler with no error: bare nvim's `try`
/// catches none of them.
const QUIET_REPORTERS: &[&str] = &[
    "v-echomsg",
    "v-echo",
    "v-silent-echoerr",
    "v-set-errmsg",
    "v-none",
    "l-cmd-echomsg",
    "l-echo",
    "l-errwrite-nonl",
    "l-notify-warn",
    "l-outwrite",
    "l-print",
    "l-vimprint",
    "l-set-errmsg",
    "l-none",
];

/// Lua errors a `pcall` swallows. The error message an API call writes
/// is shown through one.
const LUA_ERRORS: &[&str] = &[
    "l-error",
    "l-error-tbl",
    "l-error-nil",
    "l-cmd-echoerr",
    "l-nvim-command",
    "l-exec2",
];

/// Pattern spellings that match the picture in neither engine, so no
/// handler answers whatever the case sets.
const UNMATCHED_PATTERNS: &[&str] = &["$PD/s/*", "s/[!x]png", "S/[[=.=]]PNG"];

/// One cell as its row in `verdicts.tsv` names it.
struct LabelledCell<'a> {
    request: bool,
    rep: &'a str,
    shape: &'a str,
    answer: &'a str,
    inv: &'a str,
    state: &'a str,
    fields: BTreeSet<&'a str>,
}

impl LabelledCell<'_> {
    /// Whether the handler leaves with an error, which `D2`, `D1-second`,
    /// `D1-try`, `N-3` and `D13/D16` state that it did.
    fn raised(&self) -> bool {
        self.shape == "then-error"
            || !QUIET_REPORTERS.contains(&self.rep)
                && !(self.shape == "pcall" && LUA_ERRORS.contains(&self.rep))
    }

    fn unanswered(&self) -> bool {
        self.answer.starts_with("n:")
    }

    fn key(&self) -> char {
        self.answer.chars().last().unwrap_or_default()
    }

    /// Whether `cause` can describe this cell, from the request, answer,
    /// invocation, reporter and fields its ledger row states; `None` for a
    /// cause the ledger has no row for.
    fn fits(&self, cause: &str) -> Option<bool> {
        let typed = !self.request;
        let has = |f: &str| self.fields.contains(f);
        let silent = matches!(self.inv, "silent" | "silent!");
        let second = matches!(self.shape, "top2" | "func2" | "twice" | "then-error");
        let try_no_catch = matches!(self.shape, "trync" | "tryfin");
        Some(match cause {
            "D15" => self.unanswered() && (self.request || self.inv == "try"),
            "D5/D11" => self.inv == "bufload",
            "D13" => self.unanswered(),
            "D13/D16" => self.unanswered() && self.raised(),
            "D10" => {
                (matches!(self.shape, "func" | "func2" | "abort")
                    || try_no_catch
                    || matches!(self.rep, "v-func-echoerr" | "v-user-au" | "v-set-bad"))
                    && self.fields.iter().any(|f| *f != "cap")
            }
            "D10-thrown" => typed && second && self.rep == "v-throw",
            "D2" => typed && self.key() == 'a' && self.raised(),
            "D3" => self.request && self.answer == "b:r",
            "D9" | "N-2" => self.inv == "redir" && has("cap"),
            "N-7" => self.request && self.inv == "redir" && self.key() == 'r' && has("cap"),
            "D1-second" => typed && second && self.raised(),
            "D1-after" => typed && self.answer.starts_with("a:"),
            "D1-try" | "N-3" => typed && try_no_catch && self.raised(),
            "D14" => self.inv == "silent!" && self.rep == "v-echomsg",
            "D6" => self.state == "noext" && has("rpc"),
            "N-1" => {
                self.inv == "second" && matches!(self.key(), 'q' | 'a' | 'r') && !self.unanswered()
            }
            "N-4" => self.key() == 'r' && self.inv == "try",
            "N-6" => self.rep == "v-echo" && silent,
            "N-8" => self.request && self.key() == 'a' && self.inv == "try",
            "N-9" => self.shape == "sched" && self.unanswered() && has("errmsg"),
            "N-10" => self.request && self.inv == "silent!" && try_no_catch && has("rpc"),
            "N-11" => {
                typed
                    && self.inv == "silent"
                    && self.key() == 'r'
                    && (has("messages") || has("drawn"))
            }
            "V-1" => typed && self.shape == "abort",
            "V-2" => self.inv == "silent!" && self.unanswered() && has("errmsg"),
            "C-1" => matches!(self.rep, "l-cached-echo" | "l-cached-notify"),
            "C-1-class" => self.rep == "v-echo-err" && !silent,
            "C-2" => matches!(self.rep, "l-errwriteln-ml" | "v-errwriteln-ml"),
            "C-3" => {
                self.inv == "silent"
                    && matches!(
                        self.rep,
                        "l-print" | "l-vimprint" | "l-notify-err" | "l-notify-warn"
                    )
            }
            "C-3-class" => {
                matches!(self.rep, "v-echo-err" | "l-echo-err" | "l-echo-err-nohist") && silent
            }
            "C-4" => self.inv == "silent" && self.rep == "v-echomsg",
            "C-6" => self.shape == "then-error",
            "C-7" => matches!(self.rep, "l-cmd-echomsg" | "l-outwrite"),
            "C-8" => self.rep == "l-echo-err-chunks",
            "C-9" => self.rep == "v-notify",
            "C-10" => self.rep == "v-lua-errwriteln",
            "C-11" => matches!(self.rep, "l-errwriteln-empty" | "v-errwriteln-empty"),
            _ => return None,
        })
    }
}

/// The cell a population row names, or `None` for a probe, whose shape no
/// axis states.
fn labelled_cell<'a>(id: &'a str, request: bool, verdict: &'a str) -> Option<LabelledCell<'a>> {
    let a: Vec<&str> = id.split('|').collect();
    let (rep, shape, answer, inv, state) = match a.as_slice() {
        ["A", rep, shape, answer, inv] => (*rep, *shape, *answer, *inv, "base"),
        ["B", pat, rep, answer, inv] => {
            let answer = if UNMATCHED_PATTERNS.contains(pat) {
                "n:\r"
            } else {
                answer
            };
            (*rep, "top", answer, *inv, "base")
        }
        ["C", state, _, rep, answer, inv] => (*rep, "top", *answer, *inv, *state),
        _ => return None,
    };
    Some(LabelledCell {
        request,
        rep,
        shape,
        answer,
        inv,
        state,
        fields: verdict.split(',').collect(),
    })
}

#[test]
fn every_cause_fits_the_cells_it_labels() {
    let mut misfits = BTreeMap::<&str, (usize, String)>::new();
    for cols in verdict_rows() {
        for (request, verdict, label) in [(false, cols[1], cols[2]), (true, cols[3], cols[4])] {
            if matches!(label, "-" | "open") {
                continue;
            }
            let Some(cell) = labelled_cell(cols[0], request, verdict) else {
                continue;
            };
            for cause in label.split('+') {
                let fits = cell
                    .fits(cause)
                    .unwrap_or_else(|| panic!("{cause} on {} has no ledger row", cols[0]));
                if !fits {
                    let kind = if request { "request" } else { "typed" };
                    let e = misfits
                        .entry(cause)
                        .or_insert((0, format!("{} {kind} {verdict} {label}", cols[0])));
                    e.0 += 1;
                }
            }
        }
    }
    assert!(
        misfits.is_empty(),
        "causes on cells their ledger row cannot describe (cause: count, first cell): {misfits:?}"
    );
}

/// Cells whose cause was read off their whole recorded values by hand: one
/// per cause the `v:errmsg` reporters carry, one or more per pair of causes a
/// relabelling moved cells between, cells holding a value longer than 600
/// characters, and cells a chained command's run keeps at `N-1` though the
/// `D1-second` arm admits them.
const HAND_CHECKED: &[(&str, &str, &str)] = &[
    ("A|v-set-errmsg|top|b:o|redir", "typed", "D9"),
    ("A|v-set-errmsg|top|b:o|bufload", "typed", "D5/D11"),
    ("A|v-set-errmsg|top|b:q|second", "typed", "N-1"),
    ("A|v-set-errmsg|top|b:a|bufload", "typed", "D5/D11"),
    ("A|v-set-errmsg|top|n:o|plain", "typed", "D13"),
    ("A|v-set-errmsg|top|n:o|plain", "request", "D15"),
    ("A|v-set-errmsg|top|n:o|redir", "request", "N-2"),
    ("A|v-set-errmsg|top|n:o|bufload", "typed", "D5/D11"),
    ("A|v-set-errmsg|top2|b:o|bufload", "typed", "D5/D11"),
    ("A|v-set-errmsg|top2|b:q|second", "typed", "N-1"),
    ("A|v-set-errmsg|func|b:o|redir", "typed", "D9"),
    ("A|l-set-errmsg|then-error|b:r|plain", "request", "D3"),
    ("A|l-set-errmsg|then-error|b:r|silent", "typed", "N-11"),
    ("A|l-set-errmsg|then-error|b:r|redir", "request", "N-7"),
    ("A|l-set-errmsg|then-error|b:a|plain", "typed", "C-6"),
    ("A|l-set-errmsg|then-error|b:a|try", "typed", "D2"),
    ("A|l-set-errmsg|then-error|b:a|try", "request", "N-8"),
    ("A|l-set-errmsg|sched|n:o|plain", "typed", "D13"),
    ("A|l-set-errmsg|sched|n:q|silent!", "typed", "N-9"),
    ("A|v-set-errmsg|top|b:r|redir", "typed", "D9"),
    ("A|v-set-errmsg|top2|n:o|keepalt", "typed", "D13"),
    ("A|v-set-errmsg|func|n:e|keepalt", "typed", "D13"),
    ("A|v-set-errmsg|func2|n:q|keepalt", "request", "D15"),
    ("A|v-set-errmsg|trync|b:e|bufload", "typed", "D5/D11"),
    ("A|v-set-errmsg|tryfin|a:e|bufload", "typed", "D5/D11"),
    ("A|l-set-errmsg|top|n:o|feedkeys", "request", "D15"),
    ("A|l-set-errmsg|twice|n:e|feedkeys", "typed", "D13"),
    ("A|l-set-errmsg|then-error|n:q|silent", "request", "D15"),
    ("A|l-set-errmsg|sched|b:e|redir", "typed", "D9"),
    ("A|v-set-errmsg|abort|b:q|second", "typed", "N-1"),
    ("A|v-set-errmsg|abort|a:q|second", "typed", "N-1"),
    ("A|v-set-errmsg|abort|n:o|plain", "typed", "D13"),
    ("A|v-set-errmsg|abort|n:o|plain", "request", "D15"),
    ("A|l-cmd-echomsg|top|n:e|silent!", "typed", "C-7"),
    ("A|l-cmd-echomsg|twice|b:r|silent", "typed", "C-7"),
    ("A|l-cmd-echomsg|twice|n:o|silent!", "typed", "C-7"),
    ("A|l-none|top|b:d|bufload", "request", "D5/D11"),
    ("A|l-none|top|n:o|feedkeys", "request", "D15"),
    ("A|l-none|top|n:q|try", "request", "D15"),
    ("A|l-outwrite|pcall|b:e|bufload", "request", "D5/D11"),
    ("A|l-outwrite|sched|n:e|second", "request", "D15"),
    ("A|l-outwrite|top|b:a|bufload", "request", "D5/D11"),
    ("A|l-outwrite|twice|b:r|silent", "typed", "C-7"),
    ("A|l-outwrite|twice|n:q|try", "request", "D15"),
    ("A|l-set-errmsg|pcall|n:o|bufload", "request", "D5/D11"),
    ("A|l-set-errmsg|pcall|n:o|normal", "request", "D15"),
    ("A|l-set-errmsg|top|a:e|bufload", "typed", "D5/D11"),
    ("A|v-echo|func2|a:q|second", "typed", "N-1"),
    ("A|v-echo|func2|n:o|second", "typed", "D13"),
    ("A|v-echo|func2|n:q|silent!", "typed", "N-6"),
    ("A|v-echo|top2|n:o|plain", "typed", "D13"),
    ("A|v-echo|tryfin|a:q|second", "request", "N-1"),
    ("A|v-echo|trync|n:o|silent!", "typed", "N-6"),
    ("A|v-echomsg|abort|n:o|silent", "request", "C-4"),
    ("A|v-echomsg|func|n:o|silent!", "request", "D14"),
    ("A|v-echomsg|func2|b:r|silent", "typed", "C-4"),
    ("A|v-echomsg|func2|n:o|silent!", "typed", "D14"),
    ("A|v-echomsg|top|n:e|silent", "request", "C-4"),
    ("A|v-echomsg|top2|b:r|silent", "typed", "C-4"),
    ("A|v-echomsg|tryfin|b:a|silent", "typed", "C-4"),
    ("A|v-echomsg|tryfin|n:e|silent", "typed", "C-4"),
    ("A|v-echomsg|tryfin|n:o|silent", "typed", "C-4"),
    ("A|v-echomsg|tryfin|n:q|silent", "typed", "C-4"),
    ("A|v-echomsg|trync|b:a|silent", "typed", "C-4"),
    ("A|v-echomsg|trync|n:e|silent", "typed", "C-4"),
    ("A|v-echomsg|trync|n:o|silent", "typed", "C-4"),
    ("A|v-echomsg|trync|n:q|silent", "typed", "C-4"),
    ("A|v-none|top|b:q|second", "request", "N-1"),
    ("A|v-none|top|b:q|second", "typed", "N-1"),
    ("A|v-none|top|n:q|keepalt", "typed", "D13"),
    ("A|v-set-errmsg|func|n:o|normal", "typed", "D13"),
    ("A|v-set-errmsg|trync|b:q|second", "typed", "N-1"),
    ("A|v-set-errmsg|trync|n:e|redir", "typed", "D13"),
    ("A|v-silent-echoerr|func2|b:r|redir", "typed", "D9"),
    ("A|v-silent-echoerr|top2|b:r|redir", "typed", "D9"),
    ("A|v-user-au|func|b:r|silent", "typed", "N-11"),
    ("A|v-nosuchfn|func|b:r|silent", "typed", "N-11"),
    (
        "A|l-errwriteln-ml|then-error|b:r|redir",
        "typed",
        "D1-second",
    ),
    ("A|l-notify-err|then-error|b:r|normal", "typed", "D1-second"),
    ("A|v-notify|top2|b:r|feedkeys", "typed", "C-9"),
    ("A|v-notify|func2|b:r|silent", "typed", "C-9"),
    ("A|v-throw|trync|b:r|second", "typed", "D10"),
    ("A|v-throw|func|b:r|second", "typed", "D10"),
    ("A|v-echo-err|top|b:r|normal", "typed", "C-1-class"),
    ("A|v-echo-err|top2|b:r|normal", "typed", "C-1-class"),
    ("A|v-user-au|abort|b:r|redir", "typed", "D10+D9"),
    ("A|v-func-echoerr|top|b:r|redir", "typed", "D10+D9"),
    (
        "A|l-echo-err-nohist|then-error|b:r|second",
        "typed",
        "D1-second",
    ),
    (
        "A|l-cached-errwriteln|then-error|b:r|second",
        "typed",
        "D1-second",
    ),
    ("A|v-errwriteln-ml|abort|b:r|redir", "typed", "C-2"),
    ("A|v-errwriteln-ml|func|b:r|normal", "typed", "C-2"),
    ("A|v-throw|func|b:r|keepalt", "typed", "D10"),
    ("A|v-throw|abort|b:r|feedkeys", "typed", "D10"),
    ("A|v-echomsg|trync|b:o|silent", "typed", "C-4"),
    ("A|l-outwrite|then-error|b:r|silent", "typed", "C-6"),
    ("A|v-lua-error|top|b:r|redir", "typed", "D9"),
    ("A|l-errwrite-nl|pcall|b:r|redir", "typed", "D9"),
    ("A|v-let-undef|top2|b:r|redir", "typed", "D9"),
    ("A|l-cmd-echoerr|twice|b:r|redir", "typed", "D9"),
    ("A|l-cached-echo|pcall|b:r|redir", "typed", "C-1"),
    ("A|l-cached-echo|top|b:r|feedkeys", "typed", "C-1"),
    ("A|l-echo-err-nohist|top|b:r|silent", "typed", "N-11"),
    (
        "A|l-echo-err-nohist|then-error|b:r|silent",
        "typed",
        "C-6+N-11",
    ),
    ("A|v-throw|tryfin|b:r|plain", "typed", "D10"),
    ("A|v-errwriteln-empty|func|b:r|silent", "typed", "N-11"),
    ("A|l-notify-warn|then-error|b:r|silent", "typed", "N-11"),
    ("A|l-echo-err-chunks|pcall|b:r|redir", "typed", "C-8"),
    ("A|l-vimprint|sched|n:q|second", "typed", "D13"),
    ("A|l-cmd-echomsg|sched|n:q|second", "typed", "D13"),
    ("A|l-echo|sched|n:q|second", "typed", "D13"),
    ("A|l-notify-warn|sched|n:q|second", "typed", "D13"),
    ("A|l-outwrite|sched|n:q|second", "typed", "D13"),
    ("A|l-print|sched|n:q|second", "typed", "D13"),
    ("A|v-echomsg|abort|b:r|silent", "typed", "C-4"),
    ("A|v-throw|func2|b:r|normal", "typed", "D10"),
    ("A|v-silent-echoerr|top2|n:o|redir", "typed", "D13"),
    ("A|l-error|top|b:r|redir", "typed", "D9"),
    ("A|v-throw|trync|b:r|redir", "typed", "D10+D9"),
    ("A|v-lua-error|func2|b:e|second", "typed", "D1-second"),
    ("A|v-silent-echoerr|trync|b:r|redir", "typed", "D9"),
    ("A|l-exec2|top|b:r|redir", "typed", "D9"),
    ("A|v-throw|func2|b:r|redir", "typed", "D10+D9"),
    ("A|v-throw|func2|b:r|second", "typed", "D10"),
    ("A|v-errwriteln-empty|func2|a:q|second", "typed", "N-1"),
    ("A|l-errwriteln|twice|b:q|second", "typed", "N-1"),
    ("A|v-nosuchfn|top2|b:q|second", "typed", "N-1"),
    (
        "A|v-lua-error|func2|a:e|second",
        "typed",
        "D1-after+D1-second",
    ),
    (
        "A|v-lua-error|func2|a:q|second",
        "typed",
        "D1-after+D1-second",
    ),
    ("A|v-nosuchfn|func2|b:r|feedkeys", "typed", "D1-second"),
    ("A|v-lua-error|abort|b:r|plain", "typed", "D10"),
    ("A|v-throw|top2|b:r|redir", "typed", "D9"),
    ("A|v-lua-error|abort|b:r|redir", "typed", "D10+D9"),
    ("A|v-lua-error|abort|b:r|silent", "typed", "N-11"),
    ("A|v-notify|abort|b:r|redir", "typed", "C-9"),
    ("A|v-echo-err|abort|b:r|redir", "typed", "C-1-class"),
    ("A|v-echomsg|top|b:o|redir", "typed", "D9"),
    ("A|v-echoerr|top|b:o|redir", "typed", "D9"),
    ("A|v-echoerr|top|b:q|redir", "typed", "D9"),
    ("A|v-silent-echoerr|top|b:q|redir", "typed", "D9"),
    ("A|l-echo-err|top|b:q|redir", "typed", "D9"),
];

#[test]
fn every_hand_checked_cell_carries_the_cause_its_values_show() {
    let labels: HashMap<(&str, &str), &str> = verdict_rows()
        .flat_map(|cols| {
            [
                ((cols[0], "typed"), cols[2]),
                ((cols[0], "request"), cols[4]),
            ]
        })
        .collect();
    let wrong: Vec<_> = HAND_CHECKED
        .iter()
        .filter(|(id, kind, cause)| labels.get(&(*id, *kind)) != Some(cause))
        .map(|(id, kind, cause)| (id, kind, cause, labels.get(&(*id, *kind))))
        .collect();
    assert!(
        wrong.is_empty(),
        "(cell, kind, checked cause, label): {wrong:?}"
    );
}

#[test]
fn every_pair_of_axis_values_and_every_probe_is_in_the_cover_set() {
    let (mut all, mut covered) = (BTreeSet::new(), BTreeSet::new());
    let mut probes_left_out = Vec::new();
    for cols in verdict_rows() {
        let cover = cols[5] == "cover";
        let mut axes = cols[0].split('|');
        let tier = axes.next().unwrap_or_default();
        if !matches!(tier, "A" | "B" | "C") {
            if !cover {
                probes_left_out.push(cols[0]);
            }
            continue;
        }
        let axes: Vec<&str> = axes.collect();
        for (i, a) in axes.iter().enumerate() {
            for (j, b) in axes.iter().enumerate().skip(i + 1) {
                let pair = (tier, i, *a, j, *b);
                if cover {
                    covered.insert(pair);
                }
                all.insert(pair);
            }
        }
    }
    let missing: Vec<_> = all.difference(&covered).collect();
    assert!(
        missing.is_empty(),
        "axis pairs (tier, axis, value, axis, value) with no cover case: {missing:?}"
    );
    assert!(
        probes_left_out.is_empty(),
        "probes left out of the cover set: {probes_left_out:?}"
    );
}
