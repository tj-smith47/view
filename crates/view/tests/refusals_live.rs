//! What the view binary prints when it refuses to start, and when it ends
//! because the editor could not run: one line `view: <sentence>` on stderr,
//! with any cause joined on, and status 1.
//!
//! Unix only: the cases build their environments and their non-UTF-8
//! arguments the Unix way.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::ffi::{OsStr, OsString};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use view_oracle::PtySession;
use view_test_support::{host_deadline, ScratchDir};

/// How long a refusal or a failed launch may take.
const BUDGET: Duration = Duration::from_secs(20);

/// `view args` in `home`, every XDG root under it, with no terminal and
/// stdin at the null device. `wrapper` runs in front of view when given.
fn refused_with(home: &ScratchDir, wrapper: Option<&str>, args: &[&OsStr]) -> Output {
    let view = env!("CARGO_BIN_EXE_view");
    let mut cmd = match wrapper {
        Some(wrapper) => {
            let mut cmd = Command::new(wrapper);
            cmd.arg(view);
            cmd
        }
        None => Command::new(view),
    };
    cmd.args(args)
        .current_dir(home.path())
        .env("HOME", home.path())
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY");
    for name in common::view_variables() {
        cmd.env_remove(name);
    }
    for (name, dir) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_RUNTIME_DIR", "runtime"),
    ] {
        let path = home.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        cmd.env(name, path);
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let Ok(output) = rx.recv_timeout(host_deadline(BUDGET)) else {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
        panic!("view {args:?} did not exit");
    };
    output.unwrap()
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

#[test]
fn an_empty_remote_destination_is_one_view_line() {
    assert_refused(
        "empty",
        &["--remote="],
        "`--remote` was given an empty destination, so there is no host to start the \
         editor on. Name one as `[user@]host[:path]`.",
    );
}

#[test]
fn a_dashed_remote_destination_is_one_view_line() {
    assert_refused(
        "dashed",
        &["--remote=-x"],
        "`--remote -x` names no host: a destination beginning with a dash is read by the \
         ssh client as one of its own options, so it would configure the connection \
         instead of naming its far end. Give the destination as `[user@]host[:path]`, and \
         pass client options through --ssh-opt.",
    );
}

#[test]
fn a_reserved_ssh_option_is_one_view_line() {
    assert_refused(
        "batchmode",
        &["--remote", "h", "--ssh-opt", "BatchMode=no"],
        "`--ssh-opt BatchMode=no` cannot take effect, and is refused rather than accepted \
         and discarded: view sets `BatchMode=yes` so a connection that needs a password or \
         a host-key answer fails fast: an embedded editor owns the terminal and has none to \
         spare for a prompt. Arrange the credential the connection needs, whether an agent, \
         a key or a known_hosts entry, rather than re-arming a prompt nothing can answer.",
    );
    assert_refused(
        "requesttty",
        &["--remote", "h", "--ssh-opt", "RequestTTY=yes"],
        "`--ssh-opt RequestTTY=yes` cannot take effect, and is refused rather than accepted \
         and discarded: view runs the client with `-T`, and the remote command's own \
         standard input and output are the RPC channel this session talks to the editor \
         over: a pty placed between them would rewrite those bytes in flight.",
    );
}

#[test]
fn two_ports_are_one_view_line() {
    assert_refused(
        "port",
        &["--remote", "h", "--ssh-port", "2", "--ssh-opt", "Port=3"],
        "`--ssh-opt Port=3` and `--ssh-port 2` both set the port, and view's own `-p` \
         leads the ssh command line, so the client would keep 2 and discard this entry. \
         Set the port once, through either flag.",
    );
}

#[test]
fn a_remote_with_piped_stdin_is_one_view_line() {
    assert_refused(
        "dash",
        &["--remote", "h", "-"],
        "`--remote h` and `-` (read piped stdin into the first buffer) cannot be combined: \
         the ssh client's own standard input is already the RPC channel this session talks \
         to the remote editor over, so there is no descriptor left to carry the piped \
         content to the far side. Pipe into a local session (`... | view -`), or send the \
         content over first (`... | ssh h 'cat > /tmp/piped'`) and open it with `view \
         --remote h:/tmp/piped`.",
    );
}

#[test]
fn a_remote_with_a_non_utf8_editor_name_is_one_view_line() {
    use std::os::unix::ffi::OsStringExt;
    let home = ScratchDir::for_sockets("refusals-utf8").unwrap();
    let bin = OsString::from_vec(b"/view/\xffv".to_vec());
    let args = [
        OsStr::new("--remote"),
        OsStr::new("h"),
        OsStr::new("--nvim-bin"),
        &bin,
    ];
    assert_lines(
        &refused_with(&home, None, &args),
        1,
        &[
            "`--nvim-bin /view/\u{fffd}v` is not valid UTF-8, and `--remote h` sends the \
           editor's name to the far side as text: an ssh command line carries no encoding \
           a byte sequence like this survives. Name the remote editor with a UTF-8 path, \
           or drop --nvim-bin to run the `nvim` on the remote PATH.",
        ],
    );
}

/// A session with no terminal anywhere is told so, and the terminal it
/// could not open ends it with the cause on the same line.
#[cfg(target_os = "linux")]
#[test]
fn no_terminal_at_all_is_view_lines_with_the_cause_joined_on() {
    let home = ScratchDir::for_sockets("refusals-noterm").unwrap();
    let args = [OsStr::new("--clean")];
    assert_lines(
        &refused_with(&home, Some("setsid"), &args),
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
