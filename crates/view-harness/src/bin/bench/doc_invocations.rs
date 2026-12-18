//! Every bench invocation `docs/benchmarking.md` shows, in a fenced block or
//! in backticks, parses with the environment it sets and selects cells it
//! can run, and a class from the `CLASS` environment variable is read and
//! refused the way `--class` is.
//!
//! The environment a run reads cannot be handed to clap in process, so each
//! invocation is parsed by this test binary run again with that environment
//! set, in [`a_documented_invocation_parses_in_this_process`]. That child
//! runs the cell selection `main` runs and stops there, so no measurement
//! starts.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;

use clap::{CommandFactory as _, FromArgMatches as _};

use super::selection::{class_line, select_cells};
use super::{require_class, Cli};

const PAGE: &str = include_str!("../../../../../docs/benchmarking.md");

/// The variable that hands the child run its arguments, separated by
/// [`ARG_SEPARATOR`].
const ARGS_ENV: &str = "VIEW_BENCH_DOC_ARGS";
const ARG_SEPARATOR: char = '\u{1f}';
const CHILD: &str = "doc_invocations::a_documented_invocation_parses_in_this_process";

/// What names the bench in a command, and what a backticked span carries
/// when it is an invocation of it.
const TASK: [&str; 2] = ["task", "bench"];

/// One `$ ... task bench ...` line of a fenced block, its continuation
/// lines joined on, or one backticked span invoking `task bench --`.
#[derive(Debug)]
struct Invocation {
    line: usize,
    fenced: bool,
    text: String,
    env: Vec<(String, String)>,
    args: Vec<String>,
}

/// Every command on the page that runs `task bench`: the fenced `$` lines,
/// and the backticked spans outside a fence, which may wrap.
fn invocations() -> Vec<Invocation> {
    let lines: Vec<&str> = PAGE.lines().collect();
    let mut fenced = false;
    let mut found = Vec::new();
    let mut prose = String::new();
    let mut prose_lines = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        at += 1;
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if !fenced {
            prose_lines.push((prose.len(), at));
            prose.push_str(line);
            prose.push('\n');
            continue;
        }
        let Some(command) = line.trim_start().strip_prefix("$ ") else {
            continue;
        };
        let start = at;
        let mut text = command.trim().to_string();
        while let Some(head) = text.strip_suffix('\\') {
            text = format!("{} {}", head.trim_end(), lines[at].trim());
            at += 1;
        }
        found.extend(invocation(start, true, text));
    }
    let inline = format!("{} --", TASK.join(" "));
    let mut offset = 0;
    for (index, span) in prose.split('`').enumerate() {
        if index % 2 == 1 && span.contains(&inline) {
            let line = prose_lines
                .iter()
                .take_while(|(start, _)| *start <= offset)
                .last()
                .map_or(0, |(_, line)| *line);
            let text = span.split_whitespace().collect::<Vec<_>>().join(" ");
            found.extend(invocation(line, false, text));
        }
        offset += span.len() + 1;
    }
    found.sort_by_key(|run| run.line);
    found
}

/// `text` read as a command where it runs the bench: the variables set
/// ahead of it and the arguments after its `--`, up to a comment.
fn invocation(line: usize, fenced: bool, text: String) -> Option<Invocation> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let task = words.windows(2).position(|pair| pair == TASK)?;
    let env = words[..task]
        .iter()
        .filter_map(|word| word.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let args = words[task + 2..]
        .iter()
        .skip_while(|word| **word == "--")
        .take_while(|word| !word.starts_with('#'))
        .map(|word| (*word).to_string())
        .collect();
    Some(Invocation {
        line,
        fenced,
        text,
        env,
        args,
    })
}

/// The environment variables some bench flag reads.
fn read_variables() -> Vec<String> {
    Cli::command()
        .get_arguments()
        .filter_map(|arg| arg.get_env())
        .map(|name| name.to_string_lossy().into_owned())
        .collect()
}

/// This test binary run again as [`a_documented_invocation_parses_in_this_process`]
/// on `args`, with `env` set and no other variable a flag reads.
fn run_child(env: &[(String, String)], args: &[String]) -> std::process::Output {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args([CHILD, "--exact", "--nocapture", "--test-threads=1"]);
    for name in read_variables() {
        child.env_remove(name);
    }
    let joined: Vec<&str> = args.iter().map(String::as_str).collect();
    let separator = ARG_SEPARATOR.to_string();
    child
        .envs(env.iter().map(|(name, value)| (name, value)))
        .env(ARGS_ENV, joined.join(&separator))
        .output()
        .unwrap()
}

/// What [`run_child`] prints: `CLASS <class>`, then the run's class line,
/// then `REFUSED <message>` where the class is refused and
/// `UNRUNNABLE <message>` where the cell selection is. Panics naming `what`
/// if the parse fails.
fn parse_in_child(what: &str, env: &[(String, String)], args: &[String]) -> Vec<String> {
    let output = run_child(env, args);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{what} does not parse:\n{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // libtest prints the test's name on the line the first of these joins
    stdout
        .lines()
        .filter_map(|line| {
            ["CLASS ", "class ", "REFUSED ", "UNRUNNABLE "]
                .iter()
                .filter_map(|mark| line.find(mark))
                .min()
                .map(|at| line[at..].to_string())
        })
        .collect()
}

/// The child half of every test here: does nothing unless [`ARGS_ENV`] is
/// set, and then parses it as the bench binary's arguments under this
/// process's environment and selects the cells they name, every scenario
/// taken as one this host can run.
#[test]
fn a_documented_invocation_parses_in_this_process() {
    let Ok(joined) = std::env::var(ARGS_ENV) else {
        return;
    };
    let args = joined.split(ARG_SEPARATOR).filter(|arg| !arg.is_empty());
    let matches = Cli::command()
        .try_get_matches_from(std::iter::once("bench").chain(args))
        .unwrap_or_else(|e| panic!("{e}"));
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| panic!("{e}"));
    if cli.list {
        return;
    }
    println!("CLASS {}", cli.class);
    let env = std::env::var("CLASS").ok();
    println!(
        "{}",
        class_line(&cli.class, matches.value_source("class"), env.as_deref())
    );
    if let Err(refusal) = require_class(&cli.class, &matches) {
        println!("REFUSED {refusal:#}");
    }
    if let Err(refusal) = select_cells(&cli, |_| None, false) {
        println!("UNRUNNABLE {refusal:#}");
    }
}

/// Each bench invocation on `docs/benchmarking.md` parses with the
/// environment it sets, every variable it sets is one a flag reads, the
/// class it runs under names a platform, and the cells it names can run
/// with the binaries it names.
///
/// Disconfirm: `--class` reading no environment variable fails the
/// `CLASS=controlled-linux` line on the missing class, and `--view-bin`
/// beside a row that measures another build fails on the selection.
#[test]
fn every_bench_invocation_on_the_page_parses_and_selects() {
    let found = invocations();
    assert!(
        found
            .iter()
            .any(|run| run.env.iter().any(|(name, _)| name == "CLASS")),
        "the page shows no `CLASS=` invocation, so this reads the wrong page: {found:?}"
    );
    assert!(
        found.iter().any(|run| !run.fenced),
        "no backticked invocation was read: {found:?}"
    );
    let read = read_variables();
    for run in &found {
        let what = format!("docs/benchmarking.md line {}: `{}`", run.line, run.text);
        for (name, _) in &run.env {
            assert!(
                read.contains(name),
                "{what} sets {name}, which no bench flag reads"
            );
        }
        let printed = parse_in_child(&what, &run.env, &run.args);
        let class = printed
            .iter()
            .find_map(|line| line.strip_prefix("CLASS "))
            .unwrap_or_else(|| panic!("{what} printed no class: {printed:?}"));
        assert!(
            view_harness::baselines::class_platform(class).is_some(),
            "{what} runs under class {class:?}, which names no platform"
        );
        let unrunnable: Vec<_> = printed
            .iter()
            .filter(|line| line.starts_with("UNRUNNABLE "))
            .collect();
        assert!(unrunnable.is_empty(), "{what}: {unrunnable:?}");
    }
}

/// A run names its class, by `--class` or by the `CLASS` environment
/// variable standing in for it, and says which; the flag wins where both
/// are given and says it overrode the variable; and a class refused from
/// either source is refused with the same message naming that source.
#[test]
fn the_class_comes_from_the_flag_or_the_environment() {
    let env = |class: &str| vec![("CLASS".to_string(), class.to_string())];
    let args = |args: &[&str]| {
        args.iter()
            .map(|arg| (*arg).to_string())
            .collect::<Vec<_>>()
    };

    assert!(
        !run_child(&[], &args(&["--all"])).status.success(),
        "a run naming no class from either source parsed"
    );
    let from_env = parse_in_child("CLASS alone", &env("dev-linux"), &args(&["--all"]));
    assert_eq!(
        from_env[..2],
        ["CLASS dev-linux", "class dev-linux (from CLASS)"]
    );
    let both = parse_in_child(
        "CLASS beside --class",
        &env("dev-macos"),
        &args(&["--all", "--class", "dev-linux"]),
    );
    assert_eq!(
        both[..2],
        [
            "CLASS dev-linux",
            "class dev-linux (from --class, which overrode CLASS=dev-macos)"
        ]
    );
    let from_flag = parse_in_child(
        "--class alone",
        &[],
        &args(&["--all", "--class", "dev-linux"]),
    );
    assert_eq!(from_flag[1], "class dev-linux (from --class)");

    let refused = |printed: Vec<String>| {
        printed
            .into_iter()
            .find_map(|line| line.strip_prefix("REFUSED ").map(str::to_string))
            .unwrap_or_else(|| panic!("an unnamed platform was not refused"))
    };
    let by_env = refused(parse_in_child(
        "an unknown CLASS",
        &env("nowhere"),
        &args(&["--all"]),
    ));
    let by_flag = refused(parse_in_child(
        "an unknown --class",
        &[],
        &args(&["--all", "--class", "nowhere"]),
    ));
    assert!(
        by_env.contains("the CLASS environment variable"),
        "{by_env}"
    );
    assert!(by_flag.contains("--class"), "{by_flag}");
    assert_eq!(
        by_env.replace("the CLASS environment variable", "SOURCE"),
        by_flag.replace("--class", "SOURCE"),
        "the two refusals differ beyond their source"
    );
}
