//! Every ssh client view starts is built by `RemoteSpec::client_command`.
//!
//! The constructor removes a variable that makes an ssh client on Windows
//! hang on the pipes view gives it. A client started any other way hangs
//! there, and no test on another host can see it.
//!
//! The walk reads the production region of every `crates/*/src/**/*.rs`
//! file for two shapes: a command constructor whose argument names ssh, and
//! any use of the `ssh_bin` field. [`USES_OF_THE_CLIENTS_NAME`] lists the
//! uses that start nothing, and the constructor itself.
//!
//! A client named through a variable (`let p = "ssh"; Command::new(p)`) or
//! through a copy of the field (`Command::new(facts.client)`) is read past
//! here. `check_tied_spawns` in `scripts/check-style.sh` counts every
//! `Command::new`, so each of those still needs a row there. A constructor
//! renamed by its import (`use Command as Cmd`) is seen by neither.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use view_test_support::rust_source::{blank_non_code, closing, production_sources};

/// A line using the `ssh_bin` field that is no start of a client outside
/// the constructor, as (path under `crates/`, the whole line with the
/// indentation trimmed, the grounds). Each entry matches exactly one line.
const USES_OF_THE_CLIENTS_NAME: &[(&str, &str, &str)] = &[
    (
        "view-engine/src/process/remote.rs",
        "pub ssh_bin: PathBuf,",
        "the declaration",
    ),
    (
        "view-engine/src/process/remote.rs",
        "ssh_bin: PathBuf::from(\"ssh\"),",
        "the default",
    ),
    (
        "view-engine/src/process/remote.rs",
        "let mut command = Command::new(&self.ssh_bin);",
        "the constructor",
    ),
    (
        "view-engine/src/process/remote.rs",
        "self.ssh_bin = bin.into();",
        "the setter",
    ),
    (
        "view-engine/src/process/remote/far_sessions.rs",
        ".map_err(|err| format!(\"{}: {err}\", remote.ssh_bin.display()))?;",
        "the client named in the error of a failed start",
    ),
    (
        "view/src/doctor/facts/remote.rs",
        ".map_or_else(|| RemoteSpec::new(\"\").ssh_bin, |spec| spec.ssh_bin.clone());",
        "the name `view doctor` looks up on `PATH`",
    ),
    (
        "view/src/remote_guard.rs",
        "&remote.ssh_bin,",
        "the lookup on `PATH` ahead of a launch",
    ),
    (
        "view/src/remote_guard.rs",
        "client_lookup(&remote.ssh_bin, path_var.as_deref()),",
        "the wording of a client missing ahead of a launch",
    ),
    (
        "view/src/remote_guard.rs",
        "client_lookup(&remote.ssh_bin, std::env::var_os(\"PATH\").as_deref()),",
        "the wording of a client missing at the launch",
    ),
    (
        "view/src/remote_guard.rs",
        "let program = remote.ssh_bin.display();",
        "the client named in the missing-client message",
    ),
    (
        "view/src/remote_target.rs",
        "let mut words = vec![local_word(&spec.ssh_bin.to_string_lossy())];",
        "the line a person runs by hand",
    ),
];

#[test]
fn every_ssh_client_is_built_by_the_one_constructor() {
    let mut outside = Vec::new();
    let mut used = vec![0_usize; USES_OF_THE_CLIENTS_NAME.len()];
    for (name, text) in production_sources().expect("the crates are readable") {
        for number in client_lines(&text) {
            let line = text.lines().nth(number - 1).unwrap_or_default().trim();
            let listed = USES_OF_THE_CLIENTS_NAME
                .iter()
                .position(|(file, exact, _)| name == *file && line == *exact);
            match listed {
                Some(at) => used[at] += 1,
                None => outside.push(format!("{name}:{number}: {line}")),
            }
        }
    }
    assert!(
        outside.is_empty(),
        "start an ssh client through RemoteSpec::client_command, which \
         keeps it from hanging on Windows, or list a line that starts none \
         with its grounds:\n{}",
        outside.join("\n")
    );
    let miscounted: Vec<_> = USES_OF_THE_CLIENTS_NAME
        .iter()
        .zip(&used)
        .filter(|(_, used)| **used != 1)
        .map(|((file, exact, _), used)| format!("{file}: {exact} (matched {used} times)"))
        .collect();
    assert!(
        miscounted.is_empty(),
        "each entry names exactly one line; remove one that matches none:\n{}",
        miscounted.join("\n")
    );
}

#[test]
fn a_client_started_without_the_constructor_is_found_at_its_line() {
    for (text, lines) in [
        ("\nlet c = Command::new(\"ssh\");\n", vec![2]),
        (
            "let c = std::process::Command::new(\n    \"ssh.exe\",\n);\n",
            vec![1],
        ),
        ("let c = CommandBuilder::new(ssh_program());\n", vec![1]),
        ("let c = Command::new(&remote.ssh_bin);\n", vec![1]),
        (
            "let p = &remote.ssh_bin;\nlet c = Command::new(p);\n",
            vec![1],
        ),
        ("let RemoteSpec { ssh_bin, .. } = remote;\n", vec![1]),
        (
            "let RemoteSpec { ssh_bin: program, .. } = remote;\n\
             let c = Command::new(program);\n",
            vec![1],
        ),
        ("let c = remote.client_command();\n", vec![]),
        ("let c = remote.one_shot_command(line);\n", vec![]),
        ("let s = spec.with_ssh_bin(path);\n", vec![]),
        ("// Command::new(\"ssh\")\n/// `ssh_bin`\n", vec![]),
        ("let c = Command::new(\"git\").arg(\"ssh\");\n", vec![]),
    ] {
        assert_eq!(client_lines(text), lines, "{text}");
    }
}

/// The 1-based lines of `text` that build a command whose program names ssh
/// or use the `ssh_bin` field.
fn client_lines(text: &str) -> Vec<usize> {
    let code = blank_non_code(text);
    let line_of = |at: usize| code[..at].matches('\n').count() + 1;
    let mut lines = Vec::new();
    for constructor in ["Command::new(", "CommandBuilder::new("] {
        for (at, _) in code.match_indices(constructor) {
            let open = at + constructor.len() - 1;
            let end = closing(&code, open).unwrap_or(code.len());
            if text[open..end].to_ascii_lowercase().contains("ssh") {
                lines.push(line_of(at));
            }
        }
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    for (at, field) in code.match_indices("ssh_bin") {
        let after = &code[at + field.len()..];
        let whole = !code[..at].ends_with(word) && !after.starts_with(word);
        if whole {
            lines.push(line_of(at));
        }
    }
    lines.sort_unstable();
    lines.dedup();
    lines
}
