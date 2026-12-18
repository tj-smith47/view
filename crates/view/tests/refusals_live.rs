//! What the view binary prints when it refuses to start, and when it ends
//! because the editor could not run: one line `view: <sentence>` on stderr,
//! with any cause joined on, and status 1. A wrong command line is clap's
//! usage error instead, with status 2.
//!
//! Unix only: the cases build their environments and their non-UTF-8
//! arguments the Unix way.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::ffi::{OsStr, OsString};
use std::process::Output;
use std::time::Duration;

use view_oracle::PtySession;
use view_test_support::{host_deadline, ScratchDir};

/// How long a refusal or a failed launch may take.
const BUDGET: Duration = Duration::from_secs(20);

/// `view args` in `home`, with no terminal. `wrapper` runs in front of
/// view when given.
fn refused_with(home: &ScratchDir, wrapper: Option<&str>, args: &[&OsStr]) -> Output {
    common::run_view(home, wrapper, args, BUDGET)
}

/// Asserts `out` is status `code` with exactly `lines` on stderr, each
/// prefixed `view: `, and nothing on stdout.
fn assert_lines(out: &Output, code: i32, lines: &[&str]) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(code), "stderr: {err}");
    let expected: String = lines.iter().map(|line| format!("view: {line}\n")).collect();
    assert_eq!(err, expected);
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
}

/// `view args` with no terminal is refused with the one line `line`.
fn assert_refused(label: &str, args: &[&str], line: &str) {
    let home = ScratchDir::for_sockets(&format!("refusals-{label}")).unwrap();
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    assert_lines(&refused_with(&home, None, &args), 1, &[line]);
}

/// `view args` with no terminal is a usage error: status 2, and clap's
/// `error: <line>` with the usage under it.
fn assert_usage(label: &str, args: &[&OsStr], line: &str) {
    let home = ScratchDir::for_sockets(&format!("refusals-{label}")).unwrap();
    let out = refused_with(&home, None, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {err}");
    assert!(err.starts_with(&format!("error: {line}\n")), "{err}");
    assert!(err.contains("\nUsage: view"), "{err}");
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
}

fn usage(label: &str, args: &[&str], line: &str) {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    assert_usage(label, &args, line);
}

#[test]
fn an_empty_remote_destination_is_a_usage_error() {
    usage(
        "empty",
        &["--remote="],
        "--remote was given an empty destination: name the host as --remote \
         [USER@]HOST[:PATH]",
    );
}

#[test]
fn a_dashed_remote_destination_is_a_usage_error() {
    usage(
        "dashed",
        &["--remote=-x"],
        "--remote -x names no host: ssh reads a destination starting with a dash as one \
         of its options. Name the host as --remote [USER@]HOST[:PATH], and pass ssh \
         options with --ssh-opt",
    );
}

#[test]
fn a_reserved_ssh_option_is_a_usage_error() {
    usage(
        "batchmode",
        &["--remote", "h", "--ssh-opt", "BatchMode=no"],
        "--ssh-opt BatchMode=no cannot take effect: view sets BatchMode=yes, so a \
         connection that would ask for a password or a host key fails at once. Set up an \
         ssh agent, a key or a known_hosts entry for the host, and leave this option out",
    );
    usage(
        "requesttty",
        &["--remote", "h", "--ssh-opt", "RequestTTY=yes"],
        "--ssh-opt RequestTTY=yes cannot take effect: view runs ssh with -T, because the \
         session travels over the remote command's input and output. Leave this option out",
    );
}

#[test]
fn two_ports_are_a_usage_error() {
    usage(
        "port",
        &["--remote", "h", "--ssh-port", "2", "--ssh-opt", "Port=3"],
        "--ssh-opt Port=3 and --ssh-port 2 both set the port. Keep one of the two",
    );
}

#[test]
fn a_remote_with_piped_stdin_is_a_usage_error() {
    usage(
        "dash",
        &["--remote", "h", "-"],
        "--remote h cannot read standard input (-): ssh's own input carries the session. \
         Copy the input to the host first and open the copy: ... | ssh h 'cat > \
         piped.txt' && view --remote h:piped.txt",
    );
}

#[test]
fn a_remote_with_a_non_utf8_editor_name_is_a_usage_error() {
    use std::os::unix::ffi::OsStringExt;
    let bin = OsString::from_vec(b"/view/\xffv".to_vec());
    let args = [
        OsStr::new("--remote"),
        OsStr::new("h"),
        OsStr::new("--nvim-bin"),
        &bin,
    ];
    assert_usage(
        "utf8",
        &args,
        "--nvim-bin /view/\u{fffd}v is not valid UTF-8, and --remote h sends the editor's \
         name to the remote host as text. Name the remote editor with a UTF-8 path, or \
         leave --nvim-bin out to run nvim from the remote PATH",
    );
}

#[test]
fn a_config_flag_naming_no_file_is_one_view_line() {
    assert_refused(
        "config",
        &["--config", "/view/no-such-dir/view.toml"],
        "no config file at /view/no-such-dir/view.toml; create it, or name a file that exists \
         with --config",
    );
}

/// A session with no terminal anywhere is told so, and the terminal it
/// could not open ends it with the cause on the same line. `run_view`
/// starts view in a session of its own, so it has no `/dev/tty` either.
#[cfg(target_os = "linux")]
#[test]
fn no_terminal_at_all_is_view_lines_with_the_cause_joined_on() {
    let home = ScratchDir::for_sockets("refusals-noterm").unwrap();
    let args = [OsStr::new("--clean")];
    assert_lines(
        &refused_with(&home, None, &args),
        1,
        &[
            "no terminal on stdin, stdout, stderr or /dev/tty: this session takes no input; \
             start view with a terminal on one of them",
            "failed to initialize terminal backend: No such device or address (os error 6)",
        ],
    );
}

/// `--print-clipboard` with no display keeps its own status, 3, which the
/// clipboard round trip reads as a host with no clipboard to check.
#[cfg(target_os = "linux")]
#[test]
fn no_clipboard_is_one_view_line_with_status_3() {
    let home = ScratchDir::for_sockets("refusals-clipboard").unwrap();
    let out = refused_with(
        &home,
        None,
        &[OsStr::new("--print-clipboard"), OsStr::new("+")],
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "stderr: {err}");
    assert!(
        err.starts_with("view: no system clipboard available for register '+': ")
            && err.ends_with('\n')
            && err.lines().count() == 1,
        "{err:?}"
    );
}

/// An editor that cannot be started ends view once the terminal is given
/// back, with the one line naming it and the cause joined on.
#[test]
fn an_editor_that_cannot_start_is_one_view_line_after_the_restore() {
    let home = ScratchDir::for_sockets("refusals-spawn").unwrap();
    let init = common::fixture("refusals-spawn-init", "");
    let cmd = common::view_command_with(
        &home,
        &init.join("init.lua"),
        &["--nvim-bin", "/view/no-such-nvim"],
    );
    let mut session = PtySession::spawn_configured(cmd, 300, 20).unwrap();
    let line = "view: failed to spawn `/view/no-such-nvim`, the editor named by the flag: \
                No such file or directory (os error 2)";
    let shown = session.wait_for(line, host_deadline(BUDGET));
    let screen = session.screen();
    assert!(shown, "{screen}");
    let status = session.wait_for_exit(host_deadline(BUDGET));
    assert_eq!(status.map(|status| status.exit_code()), Some(1), "{screen}");
    assert!(
        !screen.contains("Error") && !screen.contains("Caused by"),
        "{screen}"
    );
}
