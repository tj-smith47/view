//! A remote spawn through the system `ssh` client to a real host, where the
//! far side's editor binds the socket view places for it, cannot bind it,
//! cannot listen anywhere, cannot bind it after a flood of standard error,
//! or hangs on the start-up sweep's check.
//!
//! Every test here but the Windows stand-in one is ignored, since it needs
//! a host that answers ssh without a prompt.
//! `scripts/acceptance/remote-socket.sh` copies the stand-ins to that host
//! and runs them, naming it in `VIEW_REMOTE_TEST_HOST`, the stand-ins'
//! directory there in `VIEW_REMOTE_FIXTURES`, and the host's editor in
//! `VIEW_REMOTE_TEST_NVIM`. The far side's runtime directory is `rt` beside
//! the stand-ins. The client side builds on every platform, so a Windows
//! client runs the same cases against a unix host.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;
use view_engine::process::{Engine, EngineConfig, RemoteSpec};

fn var(name: &str) -> String {
    std::env::var(name).expect("set by scripts/acceptance/remote-socket.sh")
}

/// A path in the stand-ins' directory on the far side.
fn far(name: &str) -> String {
    format!("{}/{name}", var("VIEW_REMOTE_FIXTURES"))
}

fn remote(bin: &str) -> EngineConfig {
    remote_in(bin, &far("rt"))
}

/// [`remote`] with the far side's runtime directory at `runtime`.
fn remote_in(bin: &str, runtime: &str) -> EngineConfig {
    EngineConfig::default()
        .with_arg("--clean")
        .with_remote(
            RemoteSpec::new(var("VIEW_REMOTE_TEST_HOST")).with_remote_nvim_bin(bin.to_owned()),
        )
        .with_env("XDG_RUNTIME_DIR", runtime)
        .with_handshake_timeout(view_test_support::host_deadline(Duration::from_secs(15)))
}

fn servername(engine: &Engine) -> String {
    engine
        .handle
        .request_timeout(
            "nvim_get_vvar",
            vec![rmpv::Value::from("servername")],
            view_test_support::host_deadline(Duration::from_secs(10)),
        )
        .expect("v:servername must answer")
        .as_str()
        .expect("v:servername is a string")
        .to_owned()
}

/// The far side's editor started on its own address after refusing the
/// placed socket, with `noise` bytes of standard error before the refusal.
fn assert_retried_on_its_own_address(noise: &str) {
    let engine = Engine::spawn(
        remote(&far("nvim-unbindable"))
            .with_env("VIEW_UNBINDABLE_NVIM", var("VIEW_REMOTE_TEST_NVIM"))
            .with_env("VIEW_UNBINDABLE_NOISE", noise),
    )
    .expect("a far side's editor refused its socket never started");
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .expect("the editor started on its own address refused a UI");
    let socket = servername(&engine);
    assert!(
        !socket.is_empty() && !socket.ends_with("/nvim.sock"),
        "v:servername {socket:?} is not the editor's own address"
    );
}

#[test]
#[ignore = "needs a host answering ssh; run by scripts/acceptance/remote-socket.sh"]
fn a_far_side_editor_binds_the_socket_view_places() {
    let engine = Engine::spawn(remote(&var("VIEW_REMOTE_TEST_NVIM"))).expect("a remote spawn");
    let socket = servername(&engine);
    assert!(
        socket.starts_with(&far("rt/view/")) && socket.ends_with("/nvim.sock"),
        "v:servername {socket:?} is not in the far side's view directory"
    );
}

#[test]
#[ignore = "needs a host answering ssh; run by scripts/acceptance/remote-socket.sh"]
fn a_far_side_editor_that_cannot_bind_its_socket_starts_on_its_own_address() {
    assert_retried_on_its_own_address("0");
}

#[test]
#[ignore = "needs a host answering ssh; run by scripts/acceptance/remote-socket.sh"]
fn a_far_side_editor_that_floods_its_standard_error_and_cannot_bind_still_starts() {
    assert_retried_on_its_own_address("300000");
}

#[test]
#[ignore = "needs a host answering ssh; run by scripts/acceptance/remote-socket.sh"]
fn a_far_side_editor_that_never_listens_fails_the_spawn_in_its_own_words() {
    let err = Engine::spawn(
        remote(&far("nvim-refusing"))
            .with_env("VIEW_REFUSING", "refused")
            .with_env("VIEW_REFUSING_LOG", far("starts")),
    )
    .err()
    .expect("a far side's editor that never started was reported started");
    assert!(
        err.to_string()
            .ends_with("start: Failed to --listen: permission denied"),
        "the spawn's error does not carry the refusal: {err}"
    );
}

/// Runs `command` on the far side through the system client, failing the
/// test on a failed command, and returns its standard output.
fn on_far_side(command: &str) -> String {
    let out = std::process::Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            &var("VIEW_REMOTE_TEST_HOST"),
            command,
        ])
        .output()
        .expect("the system ssh client runs");
    assert!(
        out.status.success(),
        "{command:?} failed on the far side: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Plants, under the runtime directory `argv[1]`, `argv[2]` directories of a
/// dead pid, each holding a socket nothing listens on.
///
/// The pid is one past the far side's own ceiling, as
/// `view_test_support::unholdable_pid` picks on the host: a reaped child's
/// pid can be handed out again before the sweep checks it.
const PLANT_REFUSED: &str = "\
import os, socket, sys
try:
    dead = int(open('/proc/sys/kernel/pid_max').read()) + 1
except OSError:
    dead = 100000
runtime, count = sys.argv[1], int(sys.argv[2])
views = os.path.join(runtime, 'view')
os.makedirs(views, 0o700)
os.chmod(runtime, 0o700)
for n in range(count):
    d = os.path.join(views, '%d.%d' % (dead, n))
    os.mkdir(d)
    socket.socket(socket.AF_UNIX).bind(os.path.join(d, 'nvim.sock'))\n";

/// Prints, for the stand-in's log `argv[1]` and the runtime directory
/// `argv[2]`: the checks logged, the planted directories left, and the
/// seconds between the first check's start and the editor's.
const READ_SWEEP: &str = "\
import os, sys
log, runtime = sys.argv[1], sys.argv[2]
print(open(log).read().split().count('check'))
print(sum('.' in name for name in os.listdir(os.path.join(runtime, 'view'))))
print(os.stat(log + '.embed').st_mtime - os.stat(log + '.first').st_mtime)\n";

/// The far side's sweep through a real sshd, when the host's editor hangs
/// on its headless check: eight dead directories holding a refused socket
/// are all kept, the editor is asked once, and its checking ends within a
/// poll of [`view_engine::process::REMOTE_SWEEP_BOUND`] on the host's own
/// clock.
#[test]
#[ignore = "needs a host answering ssh; run by scripts/acceptance/remote-socket.sh"]
fn a_far_side_editor_whose_check_hangs_costs_the_spawn_one_bound() {
    const UNCHECKED: usize = 8;
    let runtime = far("rt-hang");
    let checks = far("hang-checks");
    on_far_side(&format!(
        "rm -rf '{runtime}' '{checks}' '{checks}.first' '{checks}.embed' && \
         python3 - '{runtime}' {UNCHECKED} <<'EOF'\n{PLANT_REFUSED}EOF"
    ));
    let engine = Engine::spawn(
        remote_in(&far("nvim-hanging"), &runtime)
            .with_env("VIEW_HANGING_NVIM", var("VIEW_REMOTE_TEST_NVIM"))
            .with_env("VIEW_HANGING_LOG", &checks),
    );
    assert!(engine.is_ok(), "the spawn failed: {:?}", engine.err());
    drop(engine);
    let seen = on_far_side(&format!(
        "python3 - '{checks}' '{runtime}' <<'EOF'\n{READ_SWEEP}EOF"
    ));
    let seen: Vec<&str> = seen.lines().collect();
    assert_eq!(
        seen.first().copied(),
        Some("1"),
        "the sweep did not ask a hanging editor exactly once: {seen:?}"
    );
    assert_eq!(
        seen.get(1).copied(),
        Some(UNCHECKED.to_string().as_str()),
        "the sweep removed directories no check answered for: {seen:?}"
    );
    let checked_for = seen
        .get(2)
        .and_then(|secs| secs.parse::<f64>().ok())
        .map(Duration::from_secs_f64)
        .expect("the far side's checking span");
    let bound = view_test_support::HostBudget::new(
        view_engine::process::REMOTE_SWEEP_BOUND + view_engine::process::REMOTE_SWEEP_POLL,
        Duration::from_millis(200),
    );
    assert!(
        checked_for < bound.total(),
        "the far side checked for {checked_for:?} against a bound of {bound}"
    );
}

/// A Windows client whose far side answers the first handshake request and
/// then exits closes the second request, and the spawn names the client and
/// the whole first answer it relayed.
#[cfg(windows)]
#[test]
fn a_windows_client_that_closes_after_the_first_answer_names_what_it_relayed() {
    let ssh = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels under the workspace root")
        .join(r"scripts\test-fixtures\fake-ssh-answered-closed.cmd");
    let cfg = EngineConfig::default()
        .with_remote(RemoteSpec::new("view-test-host").with_ssh_bin(&ssh))
        .with_handshake_timeout(view_test_support::host_deadline(Duration::from_secs(15)));
    let err = Engine::spawn(cfg)
        .err()
        .expect("a client that exited after one answer was reported started");
    assert!(
        matches!(
            &err,
            view_engine::EngineError::RemoteHandshakeClosed { ssh: ran, relayed: 30 } if *ran == ssh
        ),
        "{err:?}"
    );
}

/// The startup chunk sent over the connection's standard input, run by the
/// far account's own `sh`, `mktemp`, `dd` and `wc`: the editor starts at
/// the size the spawn named with the whole chunk run, keeps neither the
/// reader's variable nor its file, and writes a far file with what is typed
/// into it.
#[test]
#[ignore = "needs a host answering ssh; run by scripts/acceptance/remote-socket.sh"]
fn a_far_side_editor_runs_a_startup_chunk_sent_over_standard_input() {
    let spec = RemoteSpec::new(var("VIEW_REMOTE_TEST_HOST"))
        .with_remote_nvim_bin(var("VIEW_REMOTE_TEST_NVIM"))
        .with_startup_over_stdin(true);
    let engine = Engine::spawn(
        EngineConfig::default()
            .with_arg("--clean")
            .with_remote(spec)
            .with_late_attach(97, 31)
            .with_handshake_timeout(view_test_support::host_deadline(Duration::from_secs(15))),
    )
    .expect("a remote spawn");
    let read = |expr: &str| engine.handle.eval_str(expr).unwrap();
    assert_eq!(
        read("join([g:view, &columns, &lines, exists(':View')], ' ')"),
        "1 97 31 2",
        "the chunk did not run whole"
    );
    assert_eq!(read("string(getenv('VIEW_STARTUP_FILE'))"), "v:null");
    let left = read(
        "join(glob(fnamemodify(empty($TMPDIR) ? '/tmp' : $TMPDIR, ':p') \
         .. 'view-startup.*', 0, 1), ',')",
    );
    assert_eq!(left, "", "the reader's directory was kept");
    let file = read("tempname() .. '.txt'");
    engine.handle.command(&format!("tabedit {file}")).unwrap();
    engine
        .handle
        .command(r#"call feedkeys("ityped from the near side\<Esc>:wq\r", 'xt')"#)
        .unwrap();
    let typed = read(&format!("join(readfile('{file}'), '|')"));
    eprintln!("the far file {file} held: {typed}");
    assert_eq!(typed, "typed from the near side");
}
