//! `view doctor --remote` run as a person runs it, against stand-ins for the
//! ssh client and the far editor: a host that answers with each version, a
//! client that cannot connect, a host that never answers, one with no
//! editor, one whose editor cannot run, and one whose editor answers with
//! escape sequences and a planted credential.
//!
//! No sshd is needed: `ssh` on view's `PATH` is a committed fixture that runs
//! the far command on this machine after the far shell's own re-parse.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use view_test_support::ScratchDir;

/// How long one run may take: the far machine is given the longest wait
/// any session gives it, and the rest of the report asks nothing that
/// waits.
const BUDGET: Duration = Duration::from_secs(45);

/// How long the report waits for the far machine.
fn far_bound() -> Duration {
    view_engine::sessions::far_launch_within(view_engine::process::DEFAULT_HANDSHAKE_TIMEOUT)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures")
        .join(name)
        .canonicalize()
        .unwrap()
}

/// A folder whose `ssh` is the committed client `client`, kept beside the
/// home the run uses.
struct Host {
    home: ScratchDir,
    bin: ScratchDir,
}

impl Host {
    fn new(label: &str, client: &str) -> Self {
        let home = ScratchDir::for_sockets(label).unwrap();
        let bin = ScratchDir::new(&format!("{label}-bin")).unwrap();
        std::os::unix::fs::symlink(fixture(client), bin.join("ssh")).unwrap();
        Self { home, bin }
    }

    /// `view doctor` with `args` after it, the client first on `PATH` and
    /// each of `vars` set.
    fn doctor(&self, args: &[&str], vars: &[(&str, &str)]) -> (Option<i32>, String, String) {
        let mut path = OsString::from(self.bin.path());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let mut env: Vec<(&str, &OsStr)> = vec![("PATH", &path)];
        env.extend(vars.iter().map(|(name, value)| (*name, OsStr::new(value))));
        let args: Vec<&OsStr> = std::iter::once("doctor")
            .chain(args.iter().copied())
            .map(OsStr::new)
            .collect();
        let out = common::run_view_with(&self.home, None, &args, BUDGET, &env);
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

fn editor() -> String {
    fixture("nvim-version").display().to_string()
}

fn pin() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.engine-pin"))
        .unwrap()
        .trim()
        .to_owned()
}

/// The words of `report`, one space apart, so a wrapped hint reads whole.
fn words(report: &str) -> String {
    report.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn a_host_with_the_tested_editor_is_reported_ok() {
    let host = Host::new("doctor-remote-ok", "fake-ssh");
    let (code, out, err) = host.doctor(
        &["--remote", "ada@devbox", "--nvim-bin", &editor()],
        &[("FAKE_NVIM_VERSION", &pin())],
    );
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(
        out.contains("  ok       connection  ada@devbox answered\n"),
        "{out}"
    );
    assert!(
        words(&out).contains(&format!(
            "ok version {}, the version this release is tested with",
            pin()
        )),
        "{out}"
    );
    assert!(
        out.contains("off in a remote session: the files are on ada@devbox"),
        "{out}"
    );
    assert_eq!(
        out.matches("off in a remote session: the files are on ada@devbox")
            .count(),
        2,
        "{out}"
    );
    assert!(err.is_empty(), "{err}");
}

#[test]
fn a_far_editor_on_path_newer_or_older_than_the_pin_is_a_warning() {
    let host = Host::new("doctor-remote-versions", "fake-ssh");
    // the far shell's PATH is this one, so the far `nvim` is the stand-in
    std::os::unix::fs::symlink(fixture("nvim-version"), host.bin.join("nvim")).unwrap();
    for version in ["v0.99.0-dev-12+gabc", "v0.10.4"] {
        let (code, out, _) = host.doctor(
            &["--remote", "devbox", "engine"],
            &[("FAKE_NVIM_VERSION", version)],
        );
        assert_eq!(code, Some(0), "{out}");
        assert!(
            out.contains("  ok       editor   nvim on devbox  PATH\n"),
            "{out}"
        );
        let shown = version.split("-dev").next().unwrap();
        assert!(
            out.lines()
                .any(|line| line.starts_with("  warn     version") && line.contains(shown)),
            "{out}"
        );
    }
}

#[test]
fn a_client_that_cannot_connect_names_its_reason_and_the_line_to_run_by_hand() {
    let host = Host::new("doctor-remote-refused", "fake-ssh-reject");
    let (code, out, _) = host.doctor(&["--remote", "devbox", "--ssh-port", "2222"], &[]);
    assert_eq!(code, Some(1), "{out}");
    let said = words(&out);
    assert!(
        said.contains("PROBLEM connection ssh could not connect to devbox"),
        "{out}"
    );
    assert!(
        said.contains("ssh said \"view-test-host: Permission denied (publickey).\""),
        "{out}"
    );
    assert!(
        said.contains("known_hosts or presenting a changed key"),
        "{out}"
    );
    assert!(
        out.contains("\n             ssh -T -o BatchMode=yes -p 2222 devbox true\n"),
        "{out}"
    );
    assert!(
        said.contains("note editor nvim on devbox not asked"),
        "{out}"
    );
    assert!(
        said.contains("view doctor --remote devbox --ssh-port 2222 remote"),
        "{out}"
    );
    assert!(out.ends_with(", 1 problem (Remote: connection)\n"), "{out}");
}

/// The client's last line is quoted with nothing in it that moves the
/// cursor or reorders the text, and nothing it wrote reaches the report
/// unfiltered.
#[test]
fn a_reason_the_client_gives_is_quoted_filtered() {
    let host = Host::new("doctor-remote-hostile-reason", "fake-ssh-reject-hostile");
    let (code, out, err) = host.doctor(&["--remote", "devbox", "remote"], &[]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(
        words(&out).contains(
            "ssh said \"[2Jssh: connect to https://ada:PLANTED-9c1e@devbox port 22: Connection \
             refused\""
        ),
        "{out}"
    );
    for printed in [&out, &err] {
        assert!(!printed.contains('\u{202e}'), "{printed:?}");
        assert!(!printed.contains('\u{1b}'), "{printed:?}");
    }
    assert!(!err.contains("PLANTED-9c1e"), "{err}");
}

/// A far editor the host has and cannot run is the host answering: the
/// connection is ok and the editor is the problem.
#[test]
fn an_editor_the_host_cannot_run_is_the_problem_and_the_connection_ok() {
    let host = Host::new("doctor-remote-not-executable", "fake-ssh");
    let editor = fixture("nvim-not-executable").display().to_string();
    let (code, out, _) = host.doctor(&["--remote", "devbox", "--nvim-bin", &editor], &[]);
    assert_eq!(code, Some(1), "{out}");
    let said = words(&out);
    assert!(said.contains("ok connection devbox answered"), "{out}");
    assert!(
        said.contains(&format!(
            "PROBLEM editor {editor} on devbox ran and exited with 126"
        )),
        "{out}"
    );
    assert!(out.ends_with(", 1 problem (Engine: editor)\n"), "{out}");
}

/// The line printed to ask the far editor by hand, pasted into a shell,
/// runs that editor with its path as one word and runs none of the shell
/// syntax the path holds, on this machine or the far one.
#[test]
fn the_line_printed_to_run_by_hand_runs_the_editor_and_nothing_else() {
    let host = Host::new("doctor-remote-hand-line", "fake-ssh");
    let editor = host
        .home
        .join("my 'odd' \"nvim\";touch marker;$(touch marker)`touch marker`");
    std::os::unix::fs::symlink(fixture("remote-probe"), &editor).unwrap();
    let doctor_out = host.home.join("doctor-argv");
    let (code, out, _) = host.doctor(
        &["--remote", "devbox", "--nvim-bin", editor.to_str().unwrap()],
        &[
            ("VIEW_PROBE_OUT", doctor_out.to_str().unwrap()),
            ("VIEW_PROBE_VALUE", "doctor"),
        ],
    );
    assert_eq!(code, Some(1), "{out}");
    assert!(
        words(&out).contains("PROBLEM version named no version"),
        "{out}"
    );
    assert_eq!(
        std::fs::read_to_string(&doctor_out).unwrap(),
        "doctor\n--version\n"
    );
    let line = out
        .lines()
        .map(str::trim_start)
        .find(|line| line.starts_with("ssh -T"))
        .unwrap_or_else(|| panic!("no line to run by hand in {out}"));
    let by_hand = host.home.join("hand-argv");
    let mut path = OsString::from(host.bin.path());
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(line)
        .current_dir(host.home.path())
        .env("HOME", host.home.path())
        .env("PATH", path)
        .env("VIEW_PROBE_OUT", &by_hand)
        .env("VIEW_PROBE_VALUE", "by hand")
        .status()
        .unwrap();
    assert!(status.success(), "{line}");
    assert_eq!(
        std::fs::read_to_string(&by_hand).unwrap(),
        "by hand\n--version\n",
        "{line}"
    );
    assert!(!host.home.join("marker").exists(), "{line}");
}

/// Every section word with `--remote` prints the rows the full report
/// prints for that section, and only the Engine and Remote sections start
/// ssh. The words are the ones the binary lists, so a new section is
/// walked as soon as it exists.
#[test]
fn every_section_word_with_remote_prints_the_full_reports_rows() {
    let host = Host::new("doctor-remote-sections", "remote-probe");
    let ran = host.home.join("ssh-ran");
    let ran_str = ran.to_str().unwrap().to_owned();
    let vars = [
        ("VIEW_PROBE_OUT", ran_str.as_str()),
        ("VIEW_PROBE_VALUE", "ran"),
    ];
    let (code, _, err) = host.doctor(&["view-no-such-section"], &[]);
    assert_eq!(code, Some(2), "{err}");
    let list = err
        .split("The sections are ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .unwrap_or_else(|| panic!("no section list in {err}"));
    let sections: Vec<&str> = list
        .split(", ")
        .flat_map(|word| word.split(" and "))
        .collect();
    assert!(sections.len() >= 9, "{sections:?}");
    let base = ["--remote", "devbox", "--nvim-bin", "/opt/nvim/bin/nvim"];
    let (_, full, _) = host.doctor(&base, &vars);
    let blocks =
        |report: &str| -> Vec<String> { report.split("\n\n").map(str::to_owned).collect() };
    let full_blocks = blocks(&full);
    for word in sections {
        let _ = std::fs::remove_file(&ran);
        let mut args = base.to_vec();
        args.push(word);
        let (_, narrowed, err) = host.doctor(&args, &vars);
        let narrowed_blocks = blocks(&narrowed);
        let section = narrowed_blocks
            .get(1)
            .unwrap_or_else(|| panic!("{word}: no section in {narrowed}{err}"));
        let title = section.lines().next().unwrap();
        let whole = full_blocks
            .iter()
            .find(|block| block.lines().next() == Some(title))
            .unwrap_or_else(|| panic!("{word}: no {title} section in {full}"));
        // a section named alone may print more rows, and pads its columns
        // to those, so each row is compared by its words; the full report's
        // line pointing at the section named alone stands for those rows
        let pointer = format!("view doctor {word} lists");
        for line in whole
            .lines()
            .map(words)
            .filter(|line| !line.contains(&pointer))
        {
            assert!(
                section.lines().map(words).any(|seen| seen == line),
                "{word}: {line:?} is in the full report and not in\n{section}"
            );
        }
        assert_eq!(
            ran.exists(),
            matches!(word, "engine" | "remote"),
            "{word}: whether ssh ran"
        );
    }
}

#[test]
fn a_host_that_never_answers_is_reported_at_the_bound() {
    let host = Host::new("doctor-remote-silent", "fake-ssh-hang");
    let started = Instant::now();
    let (code, out, _) = host.doctor(&["--remote", "devbox", "remote"], &[]);
    let took = started.elapsed();
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains(&format!(
            "no answer from devbox within {} seconds",
            far_bound().as_secs()
        )),
        "{out}"
    );
    // the far machine's bound, then a report that asks nothing else
    let budget = view_test_support::HostBudget::new(far_bound(), Duration::from_secs(2));
    assert!(took < budget.total(), "{took:?}, over {budget}");
}

#[test]
fn a_host_with_no_editor_names_the_shell_profile_and_nvim_bin() {
    let host = Host::new("doctor-remote-no-nvim", "fake-ssh");
    let (code, out, _) = host.doctor(
        &["--remote", "devbox", "--nvim-bin", "view-no-such-nvim"],
        &[],
    );
    assert_eq!(code, Some(1), "{out}");
    let said = words(&out);
    assert!(
        said.contains("PROBLEM editor view-no-such-nvim not found on devbox"),
        "{out}"
    );
    assert!(said.contains("does not read your shell profile"), "{out}");
    assert!(
        out.contains("view doctor --remote devbox --nvim-bin /opt/homebrew/bin/nvim\n"),
        "{out}"
    );
}

#[test]
fn nothing_a_far_editor_writes_reaches_the_report() {
    let host = Host::new("doctor-remote-hostile", "fake-ssh");
    let hostile = fixture("nvim-hostile").display().to_string();
    let (code, out, err) = host.doctor(&["--remote", "devbox", "--nvim-bin", &hostile], &[]);
    assert_eq!(code, Some(1), "{out}");
    for printed in [&out, &err] {
        assert!(!printed.contains("PLANTED-7f3a"), "{printed}");
        assert!(!printed.contains('\u{202e}'), "{printed:?}");
    }
    assert!(!out.chars().any(|c| c.is_control() && c != '\n'), "{out:?}");
    assert!(
        out.lines().all(|line| !line.starts_with("PROBLEM  forged")),
        "{out}"
    );
    assert!(
        words(&out).contains("PROBLEM version named no version"),
        "{out}"
    );
}

#[test]
fn a_host_ssh_would_read_as_an_option_never_reaches_ssh() {
    let host = Host::new("doctor-remote-dash", "remote-probe");
    let ran = host.home.join("ssh-ran");
    let vars = [
        ("VIEW_PROBE_OUT", ran.to_str().unwrap()),
        ("VIEW_PROBE_VALUE", "ran"),
    ];
    for (remote, said) in [
        ("--remote=-oProxyCommand=touch x", "names no host"),
        ("--remote=$(touch x)", "names a destination ssh refuses"),
        ("--remote=devbox;touch x", "names a destination ssh refuses"),
        ("--remote=engine", "view doctor engine --remote HOST"),
    ] {
        let (code, out, err) = host.doctor(&[remote], &vars);
        assert_eq!(code, Some(2), "{remote}: {out}{err}");
        assert!(err.contains(said), "{remote}: {err}");
        assert!(out.is_empty(), "{remote}: {out}");
        assert!(!host.home.join("x").exists(), "{remote}");
        assert!(!ran.exists(), "{remote}: ssh was started");
    }
}
