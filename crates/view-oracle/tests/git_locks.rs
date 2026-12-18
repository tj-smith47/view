//! Every git command view runs passes `--no-optional-locks`.
//!
//! `git status` and its siblings take `.git/index.lock` to write back a
//! refreshed index whenever they can. view runs them inside the user's own
//! repository, and one killed while holding the lock (at its deadline, or
//! with view) leaves the lock behind, so the user's next commit fails until
//! they remove it by hand.
//!
//! The walk reads the production region of every `crates/*/src/**/*.rs`
//! file, the Lua chunks those files carry included, for a `"git"` or
//! `'git'` literal. Git refuses the flag after a subcommand, so each
//! literal is followed by the flag with nothing but punctuation,
//! `.arg(`, `.args(` and git's global options between them, or is listed
//! in [`NOT_A_GIT_COMMAND`] with its grounds.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

/// The flag every git command view runs carries.
const FLAG: &str = "--no-optional-locks";

/// A `git` literal that runs no git command here, as (path under `crates/`,
/// its whole line with the indentation trimmed, the grounds). Each entry
/// matches exactly one line, so a second git call written beside one of
/// these is read like any other.
const NOT_A_GIT_COMMAND: &[(&str, &str, &str)] = &[
    (
        "view-native/src/tree/git.rs",
        "status_bounded_with(root, Path::new(\"git\"), GIT_STATUS_TIMEOUT)",
        "the program `run_git_status` runs, whose argument list carries the \
         flag; `a_status_killed_at_its_deadline_leaves_no_index_lock_behind` \
         runs it",
    ),
    (
        "view-engine/src/handle/decode.rs",
        "\"git\" => Some(Msg::GitBranchChanged {",
        "the name of the bridge event carrying the branch",
    ),
    (
        "view-engine/src/nvim_api/bridge.rs",
        "pcall(vim.rpcnotify, channel, 'view_bridge', 'git', name)",
        "the name of the bridge event carrying the branch",
    ),
    (
        "view-engine/src/nvim_api/far_picker.rs",
        "tried[#tried + 1] = 'git'",
        "the name a search lists among the programs it tried, when the \
         config read that guards every git it runs failed",
    ),
    (
        "view-core/src/native/devicons.rs",
        "(\"git\", \"\\u{e702}\", 0x00f1_4c28),",
        "the icon for a file named `git`",
    ),
];

#[test]
fn every_git_command_view_runs_takes_no_optional_locks() {
    let mut unflagged = Vec::new();
    let mut used = vec![0_usize; NOT_A_GIT_COMMAND.len()];
    let sources = production_sources();
    assert!(
        sources.len() > 100,
        "the walk found only {} sources, so it is not looking where the \
         workspace keeps them",
        sources.len()
    );
    for (name, text) in &sources {
        for (number, after) in git_sites(text) {
            if flag_leads(after) {
                continue;
            }
            let line = text.lines().nth(number - 1).unwrap_or_default();
            let exempt = NOT_A_GIT_COMMAND
                .iter()
                .position(|(file, exact, _)| name == file && line.trim() == *exact);
            match exempt {
                Some(at) => used[at] += 1,
                None => unflagged.push(format!("{name}:{number}: {}", line.trim())),
            }
        }
    }
    assert!(
        unflagged.is_empty(),
        "a git command without {FLAG} can leave .git/index.lock in the \
         user's repository when it is killed; pass the flag before the \
         subcommand:\n{}",
        unflagged.join("\n")
    );
    let miscounted: Vec<_> = NOT_A_GIT_COMMAND
        .iter()
        .zip(&used)
        .filter(|(_, used)| **used != 1)
        .map(|((file, exact, _), used)| format!("{file}: {exact} (matched {used} times)"))
        .collect();
    assert!(
        miscounted.is_empty(),
        "each exemption names exactly one git literal; remove one that \
         matches none, and give a second line its own entry or the flag:\n{}",
        miscounted.join("\n")
    );
}

#[test]
fn a_git_literal_is_read_through_to_its_first_argument() {
    let flagged = "let c = Command::new(\"git\")\n    .args([\"--no-optional-locks\", \"status\"])\n    .spawn();\n";
    assert!(git_sites(flagged).iter().all(|(_, s)| flag_leads(s)));

    let bare = "let c = Command::new(\"git\").args([\"status\"]).spawn();\nlet d = [\"--no-optional-locks\"];\n";
    assert!(git_sites(bare).iter().all(|(_, s)| !flag_leads(s)));

    let after_subcommand = "let c = Command::new(\"git\")\n    .args([\"status\", \"--no-optional-locks\"])\n    .spawn();\n";
    assert!(
        git_sites(after_subcommand)
            .iter()
            .all(|(_, s)| !flag_leads(s)),
        "git refuses the flag after its subcommand"
    );

    let past_a_builder = "Command::new(\"git\").current_dir(r).args([\"--no-optional-locks\"]);\n";
    assert!(git_sites(past_a_builder)
        .iter()
        .all(|(_, s)| !flag_leads(s)));

    let in_a_comment =
        "Command::new(\"git\") // \"--no-optional-locks\"\n    .args([\"status\"]);\n";
    assert!(git_sites(in_a_comment).iter().all(|(_, s)| !flag_leads(s)));

    let lua = "  vim.system({ 'git', '--no-optional-locks', 'rev-parse' }, {})\n";
    let sites = git_sites(lua);
    assert_eq!(sites.len(), 1);
    assert!(flag_leads(sites[0].1));

    let one_arg =
        "Command::new(\"git\")\n    .arg(\"--no-optional-locks\")\n    .arg(\"status\");\n";
    assert!(git_sites(one_arg).iter().all(|(_, s)| flag_leads(s)));

    let after_a_global =
        "Command::new(\"git\").args([\"-C\", dir, \"--no-optional-locks\", \"status\"]);\n";
    assert!(git_sites(after_a_global).iter().all(|(_, s)| flag_leads(s)));

    let after_a_literal_global =
        "  vim.system({ 'git', '-C', root, '-c', 'a=b', '--no-optional-locks', 'log' })\n";
    assert!(git_sites(after_a_literal_global)
        .iter()
        .all(|(_, s)| flag_leads(s)));

    let value_is_not_the_flag =
        "Command::new(\"git\").args([\"-C\", \"--no-optional-locks\", \"status\"]);\n";
    assert!(
        git_sites(value_is_not_the_flag)
            .iter()
            .all(|(_, s)| !flag_leads(s)),
        "the flag in a global option's value position is that option's value"
    );

    let a_global_then_subcommand = "Command::new(\"git\").args([\"-C\", dir, \"status\"]);\n";
    assert!(git_sites(a_global_then_subcommand)
        .iter()
        .all(|(_, s)| !flag_leads(s)));

    let value_ends_the_statement =
        "Command::new(\"git\").arg(\"-C\").arg(dir);\nlet f = \"--no-optional-locks\";\n";
    assert!(git_sites(value_ends_the_statement)
        .iter()
        .all(|(_, s)| !flag_leads(s)));

    let commented = "// runs \"git\" status\n";
    assert!(git_sites(commented).is_empty());
}

/// Every `git` literal in `text` outside a comment line, as (1-based line,
/// the text after the literal to the end of `text`).
fn git_sites(text: &str) -> Vec<(usize, &str)> {
    let mut sites = Vec::new();
    let mut offset = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        if !line.trim_start().starts_with("//") {
            for literal in ["\"git\"", "'git'"] {
                for (at, _) in line.match_indices(literal) {
                    sites.push((index + 1, &text[offset + at + literal.len()..]));
                }
            }
        }
        offset += line.len();
    }
    sites
}

/// Git's global options that take their value as the next argument.
const VALUED_GLOBALS: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
];

/// Whether `after`, the text after a `git` literal, reaches the flag before
/// any argument that is not a global option. Between them stand only
/// whitespace, `)`, `,`, `[`, `{`, `.arg(`, `.args(`, global option
/// literals, and the value of one of [`VALUED_GLOBALS`], which may be an
/// expression running to the next `,` or `)`.
fn flag_leads(after: &str) -> bool {
    let mut rest = after;
    let mut value_due = false;
    loop {
        loop {
            rest = rest.trim_start();
            match [")", ",", "[", "{", ".arg(", ".args("]
                .iter()
                .find_map(|skip| rest.strip_prefix(skip))
            {
                Some(next) => rest = next,
                None => break,
            }
        }
        if let Some((literal, next)) = leading_literal(rest) {
            rest = next;
            if value_due {
                value_due = false;
            } else if literal == FLAG {
                return true;
            } else if literal.starts_with('-') {
                value_due = VALUED_GLOBALS.contains(&literal);
            } else {
                return false;
            }
        } else if value_due && !rest.is_empty() {
            value_due = false;
            rest = &rest[rest.find([',', ')', ';']).unwrap_or(rest.len())..];
            if rest.starts_with(';') {
                return false;
            }
        } else {
            return false;
        }
    }
}

/// The string literal `text` opens with, in either quote, and the text
/// after it.
fn leading_literal(text: &str) -> Option<(&str, &str)> {
    let quote = text.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let body = &text[1..];
    let end = body.find(quote)?;
    Some((&body[..end], &body[end + 1..]))
}

/// Every `crates/*/src/**/*.rs` file as (path under `crates/`, its text
/// with inline test modules blanked), leaving out whole-file test modules.
fn production_sources() -> Vec<(String, String)> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("this crate sits inside the workspace's crates directory")
        .to_owned();
    let mut found = Vec::new();
    for member in std::fs::read_dir(&crates).expect("crates is readable") {
        let mut stack = vec![member.expect("a crates entry").path().join("src")];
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
                    found.push((
                        relative(&crates, &path),
                        view_test_support::rust_source::without_test_modules(
                            &test_gates_as_cfg_test(&text),
                        ),
                    ));
                }
            }
        }
    }
    found.sort();
    found
}

/// `text` with every `#[cfg(all(test, ...))]` line written as `#[cfg(test)]`,
/// so a test module gated on a platform as well is blanked like any other.
fn test_gates_as_cfg_test(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.trim_start().starts_with("#[cfg(all(test,") {
                "#[cfg(test)]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_production_source(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "rs")
        && path.file_stem().is_some_and(|stem| stem != "tests")
}

fn relative(crates: &Path, path: &Path) -> String {
    path.strip_prefix(crates)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}
