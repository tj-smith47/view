//! A remote spawn must hand the engine the same thing a local one does: a
//! child whose two pipes carry an msgpack-RPC session, reached through the
//! system `ssh` client instead of a local `nvim`.
//!
//! Every test here runs against `scripts/test-fixtures/fake-ssh`, a stand-in
//! that reproduces the one client behaviour this path turns on: the client
//! joins everything trailing the destination into a single string and hands
//! it to the remote user's shell to re-parse, rather than preserving the
//! caller's argument boundaries. A double that preserved them would run a
//! caller whose quoting is wrong and a real host would reject, so the
//! assertions below about what the far side observed are assertions about a
//! string that really was re-parsed by a shell.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};
use view_engine::handle::byte_count;
use view_engine::process::{Engine, EngineConfig, RemoteSpec};
use view_engine::{EngineError, Liveness, HEARTBEAT_PROBE_INTERVAL};
use view_test_support::ScratchDir;

fn fixture(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures")
        .join(name)
        .canonicalize()
        .expect("the test fixtures are committed alongside the crate");
    assert!(path.is_file(), "{path:?} is not a file");
    path
}

fn fake_ssh() -> PathBuf {
    fixture("fake-ssh")
}

fn stub_spec() -> RemoteSpec {
    RemoteSpec::new("view-test-host").with_ssh_bin(fake_ssh())
}

/// The stand-in client behind a byte relay, which is the shape a caller's
/// own descriptors take on a real connection: the client process holds both
/// pipes and the editor on the far side holds neither of them.
///
/// The relay wraps [`fake_ssh`] rather than replacing it, so the argument
/// handling every other test here asserts against is the same one this
/// spawn goes through.
fn relay_spec() -> RemoteSpec {
    RemoteSpec::new("view-test-host").with_ssh_bin(fixture("delay-relay"))
}

/// A scratch directory of this test's own, removed when the guard drops.
///
/// Directories only. An executable a test writes and then runs is a race in
/// a parallel test binary: a sibling test's `fork` between the write and the
/// `exec` still holds the file open, and the `exec` fails with `ETXTBSY`.
/// The programs these tests run are committed fixtures for that reason.
fn scratch(name: &str) -> ScratchDir {
    ScratchDir::new(&format!("remote-{name}")).expect("a scratch directory for this test")
}

/// A config whose child ignores the host's own editor configuration without
/// the hermetic plan. Plain `--clean` rather than
/// [`EngineConfig::isolated`], because the tests below are about what a
/// caller's own overrides do on the far side and the hermetic layer applies
/// after them: it removes the redirect variables outright, which is the
/// whole subject of the isolated test further down and would make an
/// override test assert the wrong thing.
fn remote_clean() -> EngineConfig {
    EngineConfig::default()
        .with_arg("--clean")
        .with_arg("-n")
        .with_remote(stub_spec())
        .with_handshake_timeout(common::rpc_deadline_for(2))
}

/// The stub's own fidelity, proven before anything is asserted through it:
/// a double that exec'd its trailing arguments directly would be strictly
/// more forgiving than the client it stands in for, and would pass a caller
/// whose quoting a real remote shell would break.
#[test]
fn the_stub_client_flattens_and_reparses_exactly_as_the_real_one_does() {
    let output = std::process::Command::new(fake_ssh())
        .arg("-T")
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-p")
        .arg("22")
        .arg("view-test-host")
        .arg("echo")
        .arg("$((1+1))  spaced")
        .output()
        .expect("the stub client runs");
    let seen = String::from_utf8_lossy(&output.stdout).trim().to_string();
    assert_eq!(
        seen,
        "2 spaced",
        "the stub must join its trailing arguments and let a shell re-parse \
         the result: arithmetic expands and a double space collapses. \
         Preserved argv boundaries would leave `$((1+1))  spaced` verbatim, \
         and every quoting assertion made through this stub would then be \
         vacuous. stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The stub's option parser against the real client's own. Real `ssh` reads
/// a dash argument with `getopt`, one character at a time: `-Tfoo` is
/// `-T -f -o o`, where the value-taking flag consumes the rest of its own
/// cluster and no following argument (confirmed against the installed
/// client, which reports the cluster's tail as `-o`'s value). A double that
/// matched the whole cluster with a glob would shift it away, promote the
/// next argument to destination, and run a shifted command.
#[test]
fn the_stub_client_cluster_parses_its_flags_the_way_getopt_does() {
    let run = |args: &[&str]| {
        std::process::Command::new(fake_ssh())
            .args(args)
            .output()
            .expect("the stub client runs")
    };

    let clustered = run(&["-Tfoo", "view-test-host", "echo", "parsed"]);
    assert_eq!(
        String::from_utf8_lossy(&clustered.stdout).trim(),
        "parsed",
        "the cluster's own tail must be `-o`'s value, leaving the destination \
         and command where the caller put them. stderr: {}",
        String::from_utf8_lossy(&clustered.stderr)
    );

    let refused = run(&["-Tz", "view-test-host", "echo", "parsed"]);
    assert!(
        !refused.status.success(),
        "an unrecognized flag inside a cluster was accepted, where the real \
         client reports `unknown option -- z` and exits; stdout: {}",
        String::from_utf8_lossy(&refused.stdout)
    );

    let starved = run(&["-T", "-o"]);
    assert!(
        !starved.status.success(),
        "a value-taking flag with nothing to take it from was accepted; \
         stdout: {}",
        String::from_utf8_lossy(&starved.stdout)
    );
}

/// The whole path end to end: `Engine::spawn` completes its handshake and
/// serves requests through a child reached over the client, with no change
/// to the spawn sequence beyond which program it starts.
#[test]
fn a_remote_spawn_handshakes_and_serves_requests_like_a_local_one() {
    let engine = Engine::spawn(remote_clean()).expect("a remote spawn must handshake");
    assert!(engine.api_info.channel_id >= 1);
    assert!(
        (engine.api_info.version_major, engine.api_info.version_minor) >= (0, 11),
        "nvim >= 0.11 required, found {}.{}",
        engine.api_info.version_major,
        engine.api_info.version_minor
    );
    let echoed = engine
        .handle
        .request("nvim_eval", vec![rmpv::Value::from("21 * 2")])
        .unwrap();
    assert_eq!(
        echoed.as_u64(),
        Some(42),
        "the RPC session must run over the client's pipes unchanged"
    );
    assert_eq!(
        engine.addr(),
        None,
        "a remote editor's socket is on the far host"
    );
}

/// The far editor's standard streams are let go of once it answers, and the
/// programs it starts still find all three open.
#[test]
fn a_program_the_far_editor_starts_can_write_to_its_standard_error() {
    let engine = Engine::spawn(remote_clean()).expect("a remote spawn must handshake");
    for (call, answer) in [
        ("os.execute('echo x >&2')", "0"),
        (
            "io.popen('{ cat <&0; echo out; echo x >&2; } && echo ok'):read('*a')",
            "out\nok\n",
        ),
        ("vim.fn.system('echo x >&2')", "x\n"),
    ] {
        let seen = engine.handle.eval_str(&format!("luaeval(\"{call}\")"));
        assert_eq!(seen.unwrap(), answer, "{call}");
    }
    assert_eq!(engine.handle.eval_str("g:view_far_engine").unwrap(), "1");
}

/// The argument vector looking right proves nothing on its own: this asks
/// the process that actually started what its own environment holds, on the
/// far side of a real join-and-re-parse.
#[test]
fn an_environment_override_reaches_the_executed_remote_process() {
    let engine = Engine::spawn(remote_clean().with_env("NVIM_APPNAME", "work"))
        .expect("a remote spawn must handshake");
    assert_eq!(
        engine.handle.eval_str("getenv('NVIM_APPNAME')").unwrap(),
        "work",
        "the override did not cross the client boundary"
    );
}

/// The values that break a design passing them as separate arguments, or
/// escaping only what it judges to need escaping. Both shapes are what an
/// engine actually forwards: `view_engine::env`'s redirect variables are
/// path-shaped, and a path with a space in it is ordinary.
#[test]
fn adversarial_values_survive_the_remote_shells_reparse_byte_for_byte() {
    const SPACED: &str = "/home/a user/config/init.lua";
    const QUOTED: &str = "it's a value";
    const SHELLY: &str = "$(id); `id`; ; rm -rf /";
    let engine = Engine::spawn(
        remote_clean()
            .with_env("VIEW_REMOTE_SPACED", SPACED)
            .with_env("VIEW_REMOTE_QUOTED", QUOTED)
            .with_env("VIEW_REMOTE_SHELLY", SHELLY),
    )
    .expect("a remote spawn must handshake");
    for (name, expected) in [
        ("VIEW_REMOTE_SPACED", SPACED),
        ("VIEW_REMOTE_QUOTED", QUOTED),
        ("VIEW_REMOTE_SHELLY", SHELLY),
    ] {
        let seen = engine
            .handle
            .eval_str(&format!("getenv('{name}')"))
            .unwrap();
        assert_eq!(
            seen, expected,
            "{name} did not survive the remote shell's re-parse: a value \
             word-split, truncated at a quote, or expanded as syntax is a \
             value the remote editor never received"
        );
    }
}

/// The root `--remote` named reaches the far editor's `g:view_remote_root`
/// byte for byte through the remote shell's re-parse, carrying a single
/// quote, a double quote, a space, a backslash and Lua and Vimscript syntax
/// that runs nothing.
#[test]
fn the_remote_root_reaches_the_far_editor_as_data() {
    const ROOT: &str = "it's \"a\" sp\\ace ]] .. os.exit(3) .. [[ | qa!";
    let engine = Engine::spawn(remote_clean().with_remote_root(Some(ROOT)))
        .expect("a remote spawn must handshake");
    // an embedded editor runs its `--cmd` chunks once a UI attaches
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    assert_eq!(
        engine.handle.eval_str("g:view_remote_root").unwrap(),
        ROOT,
        "the root did not survive the remote shell's re-parse"
    );
}

/// A removal must reach the far side, because the far side has something to
/// remove: a remote editor started over ssh inherits the remote user's login
/// environment (sshd and PAM, then the login shell's own startup files), and
/// a redirect variable set there reaches it exactly as one set here would.
/// The wrapper below stands in for that login environment, which is the only
/// part of a real connection the stub client does not already reproduce.
#[test]
fn an_environment_removal_unsets_what_the_remote_login_environment_exported() {
    let spec = || RemoteSpec::new("view-test-host").with_ssh_bin(fixture("fake-ssh-login-env"));
    let base = || {
        EngineConfig::default()
            .with_arg("--clean")
            .with_arg("-n")
            .with_handshake_timeout(common::rpc_deadline_for(2))
    };

    let inherited =
        Engine::spawn(base().with_remote(spec())).expect("a remote spawn must handshake");
    assert_eq!(
        inherited
            .handle
            .eval_str("getenv('VIEW_REMOTE_PLANTED')")
            .unwrap(),
        "from-the-remote-login-shell",
        "the far side must actually export this, or the removal below \
         proves nothing"
    );

    let removed = Engine::spawn(
        base()
            .with_env_remove("VIEW_REMOTE_PLANTED")
            .with_remote(spec()),
    )
    .expect("a remote spawn must handshake");
    assert_eq!(
        removed
            .handle
            .eval_str("string(getenv('VIEW_REMOTE_PLANTED'))")
            .unwrap(),
        "v:null",
        "a removal was accepted and dropped: the remote editor still reads a \
         variable the caller asked to be rid of, and can be redirected by it"
    );
}

/// An isolated config now reaches the far side, and this is what arrives
/// there: the login environment's redirect variable gone, the two search
/// paths pointed at something no plugin can be planted under, and the
/// remote user's own home left standing.
///
/// Read out of the started editor rather than off the command line, for the
/// reason every other test here does: the line looking right proves the
/// caller's intent, not what survived a shell's re-parse.
#[test]
fn an_isolated_remote_spawn_neutralizes_the_far_sides_login_environment() {
    let spec = || RemoteSpec::new("view-test-host").with_ssh_bin(fixture("fake-ssh-login-env"));
    let planted = Engine::spawn(
        EngineConfig::default()
            .with_arg("--clean")
            .with_arg("-n")
            .with_handshake_timeout(common::rpc_deadline_for(2))
            .with_remote(spec()),
    )
    .expect("a remote spawn must handshake");
    assert_eq!(
        planted.handle.eval_str("getenv('NVIM_APPNAME')").unwrap(),
        "from-the-remote-login-shell",
        "the far side must actually export this, or the isolated spawn below \
         proves nothing"
    );

    let isolated = Engine::spawn(
        EngineConfig::isolated()
            .with_handshake_timeout(common::rpc_deadline_for(2))
            .with_remote(spec()),
    )
    .expect("an isolated remote spawn must handshake");
    assert_eq!(
        isolated
            .handle
            .eval_str("string(getenv('NVIM_APPNAME'))")
            .unwrap(),
        "v:null",
        "the hermetic plan's removals did not cross: the remote editor still \
         reads a redirect variable the far side's own login shell exported"
    );
    for name in ["XDG_CONFIG_DIRS", "XDG_DATA_DIRS"] {
        assert_eq!(
            isolated
                .handle
                .eval_str(&format!("getenv('{name}')"))
                .unwrap(),
            view_engine::env::REMOTE_UNPLANTABLE_PATH,
            "{name} reached the far side as something other than the \
             substitute: a path this host prepared names an unknown directory \
             there, and an unset value selects the remote system's own"
        );
    }
    // the stub runs the "remote" command on this host, so the far side's
    // login environment is this process's own, and its `HOME` is the value
    // the exemption promises to leave alone
    let login_home = std::env::var("HOME").expect("a unix test process has a home");
    assert_eq!(
        isolated.handle.eval_str("getenv('HOME')").unwrap(),
        login_home,
        "the far side did not keep its own home; removed or replaced, the \
         remote editor resolves `~` to somewhere this host chose or to \
         nothing at all"
    );
}

/// The other direction of the same plan, asserted so it cannot be mistaken
/// for coverage nobody checked: a variable the far side's login environment
/// exports that no list in `view_engine::env` names reaches the remote
/// editor intact.
///
/// A command line can only remove names somebody enumerated, and no
/// enumeration written here can be complete about a shell this host has
/// never seen -- `EngineConfig::env_plan` says so, and this is that sentence
/// as an observation. A change that closed the class (neutralization running
/// on the far side rather than riding a command line) fails here, which is
/// the point: the boundary moves deliberately, not by accident.
#[test]
fn a_far_side_variable_no_list_names_survives_an_isolated_remote_spawn() {
    let isolated = Engine::spawn(
        EngineConfig::isolated()
            .with_handshake_timeout(common::rpc_deadline_for(2))
            .with_remote(
                RemoteSpec::new("view-test-host").with_ssh_bin(fixture("fake-ssh-login-env")),
            ),
    )
    .expect("an isolated remote spawn must handshake");
    assert_eq!(
        isolated
            .handle
            .eval_str("getenv('VIEW_REMOTE_PLANTED')")
            .unwrap(),
        "from-the-remote-login-shell",
        "a far-side variable outside every list here no longer reaches the \
         remote editor: either the plan gained a way to neutralize what it \
         cannot enumerate, in which case its documentation is now wrong, or \
         the fixture stopped planting one"
    );
}

/// The local path carries an `OsStr` to its child untouched, and the remote
/// path must not be less faithful. A filename that is not valid UTF-8 is
/// ordinary on a POSIX filesystem; a lossy decode would open, and on write
/// create, a different path than the caller named, silently.
///
/// Observed on the far side of a real join-and-re-parse rather than in the
/// argument vector: the probe records what the executed process itself
/// received. It speaks no RPC, so the spawn fails afterwards, which is not
/// what this test is about.
#[test]
fn a_non_utf8_argument_and_value_reach_the_executed_process_byte_for_byte() {
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let scratch = scratch("raw-bytes");
    let out = scratch.join("observed");
    let probe = fixture("remote-probe");

    // a latin-1 e-acute, in a filename and in a path-shaped value: both are
    // the shape `view_engine::env`'s redirect variables actually carry
    let file = OsString::from_vec(b"caf\xe9.md".to_vec());
    let value = OsString::from_vec(b"/home/caf\xe9/config/init.lua".to_vec());
    let cfg = EngineConfig::default()
        .with_env("VIEW_PROBE_OUT", &out)
        .with_env("VIEW_PROBE_VALUE", &value)
        .with_arg(&file)
        .with_handshake_timeout(common::rpc_deadline())
        .with_remote(stub_spec().with_remote_nvim_bin(probe.display().to_string()));
    // the probe answers no handshake; what it does before exiting is the
    // subject here
    let _ = Engine::spawn(cfg);

    let observed = std::fs::read(&out).expect("the probe must have run on the far side");
    for needle in [value.as_bytes(), file.as_bytes()] {
        assert!(
            observed
                .windows(needle.len())
                .any(|window| window == needle),
            "{:?} did not reach the executed process unchanged; it observed \
             {:?}",
            std::ffi::OsStr::from_bytes(needle),
            std::ffi::OsStr::from_bytes(&observed)
        );
    }
    assert!(
        !observed
            .windows(3)
            .any(|window| window == [0xef, 0xbf, 0xbd]),
        "a replacement character reached the far side, so the remote editor \
         was pointed somewhere the caller did not name; it observed {:?}",
        std::ffi::OsStr::from_bytes(&observed)
    );
}

/// Batch mode's guarantee, proven rather than assumed: a remote spawn that
/// cannot start an editor fails, and fails promptly. A client permitted to
/// prompt would sit on a question nothing embedded can answer, and the
/// caller would see a spawn that never returns rather than an error.
#[test]
fn a_missing_remote_editor_fails_loudly_instead_of_hanging() {
    let handshake = common::rpc_deadline_for(2);
    let cfg = EngineConfig::default()
        .with_remote(stub_spec().with_remote_nvim_bin("/nonexistent/view-remote-nvim"))
        .with_handshake_timeout(handshake);
    let started = Instant::now();
    let refused = Engine::spawn(cfg);
    let elapsed = started.elapsed();
    let outcome = match refused {
        Ok(_) => String::from("the spawn was accepted"),
        // the variant, not its rendering: a timeout here means the failure
        // was waited out rather than reported, which is the hang this
        // disproves and is invisible in a message
        Err(EngineError::Timeout { method, timeout }) => {
            format!("the spawn waited out {timeout:?} for {method}")
        }
        Err(EngineError::RemoteHandshakeTimeout { timeout, .. }) => {
            format!("the spawn waited out {timeout:?} for the handshake")
        }
        Err(err) => err.to_string(),
    };
    assert!(
        !outcome.starts_with("the spawn was accepted") && !outcome.starts_with("the spawn waited"),
        "a remote target with no editor on it must fail the spawn, and fail \
         by report rather than by timeout: {outcome}"
    );
    // bounded well below the handshake timeout on purpose: a bound of the
    // timeout itself would pass a regression that hangs until just short of
    // it, which is the failure this test exists to catch
    let prompt = view_test_support::host_deadline(Duration::from_secs(2));
    assert!(
        elapsed < prompt && prompt < handshake,
        "the failure took {elapsed:?}: the far side's own refusal must reach \
         the caller immediately, not be waited for"
    );
}

/// A handshake that times out names the client that ran and the bytes it
/// passed back from the far side: none from a client that relays nothing,
/// and the one byte of an answer a client relayed before it stalled.
#[test]
fn a_remote_handshake_that_times_out_names_the_client_and_what_it_relayed() {
    for (client, relayed) in [("fake-ssh-hang", 0), ("fake-ssh-partial", 1)] {
        let ssh = fixture(client);
        let cfg = EngineConfig::default()
            .with_remote(RemoteSpec::new("view-test-host").with_ssh_bin(&ssh))
            .with_handshake_timeout(view_test_support::host_deadline(Duration::from_millis(500)));
        let err = Engine::spawn(cfg)
            .err()
            .expect("a client that never answered was reported started");
        assert!(
            matches!(
                &err,
                EngineError::RemoteHandshakeTimeout { ssh: ran, relayed: count, .. }
                    if *ran == ssh && *count == relayed
            ),
            "{client}: {err:?}"
        );
        let message = err.to_string();
        assert!(
            message.contains(&ssh.display().to_string())
                && message.contains(&format!("which relayed {} back", byte_count(relayed))),
            "{client}: {message}"
        );
    }
}

/// A connection that closes before the handshake completes names the
/// client that ran and the bytes it passed back: none from a client that
/// exits at once, the one byte of an answer a client relayed before it
/// exited, and the whole first answer from a far side that closed before
/// answering the request after it.
#[test]
fn a_remote_handshake_that_closes_names_the_client_and_what_it_relayed() {
    for (client, relayed) in [
        ("fake-ssh-closed", 0),
        ("fake-ssh-partial-closed", 1),
        ("fake-ssh-answered-closed", 30),
    ] {
        let ssh = fixture(client);
        let cfg = EngineConfig::default()
            .with_remote(RemoteSpec::new("view-test-host").with_ssh_bin(&ssh))
            .with_handshake_timeout(view_test_support::host_deadline(Duration::from_secs(5)));
        let err = Engine::spawn(cfg)
            .err()
            .expect("a client that exited before answering was reported started");
        assert!(
            matches!(
                &err,
                EngineError::RemoteHandshakeClosed { ssh: ran, relayed: count }
                    if *ran == ssh && *count == relayed
            ),
            "{client}: {err:?}"
        );
        let message = err.to_string();
        assert!(
            message.contains(&ssh.display().to_string())
                && message.contains(&format!("which relayed {} back", byte_count(relayed))),
            "{client}: {message}"
        );
    }
}

/// nvim's refusal of its listen address reaches the caller in nvim's own
/// words through a handshake that closed, whether the far side refused
/// before answering anything or after answering the first request.
#[test]
fn a_far_side_refusal_wins_over_the_closed_handshake_it_ends_in() {
    for client in ["fake-ssh-refuse-closed", "fake-ssh-refuse-answered"] {
        let ssh = fixture(client);
        let cfg = EngineConfig::default()
            .with_remote(RemoteSpec::new("view-test-host").with_ssh_bin(&ssh))
            .with_handshake_timeout(view_test_support::host_deadline(Duration::from_secs(5)));
        let err = Engine::spawn(cfg)
            .err()
            .expect("a far side that refused its address was reported started");
        let message = err.to_string();
        assert!(
            message.contains("Failed to --listen: address already in use"),
            "{client}: the refusal must be reported in nvim's words: {err:?}"
        );
    }
}

/// A client that answers the first request, then closes its standard input
/// and holds its standard output open, ends the spawn within two handshake
/// timeouts, naming the client and the whole first answer it relayed.
#[test]
fn a_client_that_closes_its_input_and_holds_its_output_ends_the_spawn_in_bounded_time() {
    let ssh = fixture("fake-ssh-answered-stdin-closed");
    let handshake = view_test_support::host_deadline(Duration::from_secs(2));
    let cfg = EngineConfig::default()
        .with_remote(RemoteSpec::new("view-test-host").with_ssh_bin(&ssh))
        .with_handshake_timeout(handshake);
    let started = Instant::now();
    let err = Engine::spawn(cfg)
        .err()
        .expect("a client that closed its input was reported started");
    let elapsed = started.elapsed();
    assert!(
        elapsed < handshake * 2,
        "the spawn took {elapsed:?} against a {handshake:?} handshake timeout"
    );
    assert!(
        matches!(
            &err,
            EngineError::RemoteHandshakeClosed { ssh: ran, relayed: 30 } if *ran == ssh
        ),
        "{err:?}"
    );
    let message = err.to_string();
    assert!(
        message.contains(&ssh.display().to_string())
            && message.contains(&format!("which relayed {} back", byte_count(30))),
        "{message}"
    );
}

/// The failure mode a remote session actually meets: the connection drops
/// mid-session. Nothing in the remote path special-cases it, and that is the
/// claim under test -- a client process killed out from under a live session
/// closes the pipes the RPC channel runs over, which the read side reads as
/// ordinary EOF and reports as [`Liveness::Dead`], exactly as it does for a
/// local child that died.
///
/// Driven through the byte-relay double rather than the plain stand-in
/// client, and the difference is what makes the kill mean anything: a real
/// client owns the caller's two pipes and reaches the editor over a socket
/// no descriptor of the caller's crosses, while the plain stand-in `exec`s
/// its remote command over its own inherited stdio -- so the editor there
/// holds the very pipes the RPC channel runs over and killing the client
/// closes nothing at all. The relay keeps the process boundary a real
/// connection has.
///
/// Bounded by the probe interval rather than by the wedge threshold: a
/// closed connection is not a silence to be waited out, so a verdict that
/// took the threshold's patience would be one this path reached for the
/// wrong reason.
#[test]
fn a_killed_client_process_reads_as_a_dead_connection() {
    let engine = Engine::spawn(remote_clean().with_remote(relay_spec()))
        .expect("a remote spawn must handshake");
    assert_eq!(
        engine.heartbeat.observe(engine.handle.is_closed()),
        Liveness::Alive,
        "the session must be live before the kill, or the verdict below \
         reports a connection that was never up"
    );

    let killed = std::process::Command::new("kill")
        .args(["-KILL", &engine.pid().to_string()])
        .status()
        .expect("kill must run for a dropped connection to be simulable");
    assert!(killed.success(), "kill -KILL failed: {killed:?}");

    let deadline = Instant::now() + HEARTBEAT_PROBE_INTERVAL;
    while engine.heartbeat.observe(engine.handle.is_closed()) != Liveness::Dead {
        assert!(
            Instant::now() < deadline,
            "the read side still reports a live connection \
             {HEARTBEAT_PROBE_INTERVAL:?} after the client process was killed: \
             a dropped connection no longer surfaces as EOF, and every \
             recovery built on that verdict is unreachable"
        );
    }
}

/// A remote editor listens in a directory named for its own pid under the
/// far side's `view/` directory, and the next remote spawn there removes the
/// directory of an editor that is gone, since no process on this side can see
/// the far side's.
#[cfg(unix)]
#[test]
fn a_remote_editors_socket_directory_is_swept_by_the_next_remote_spawn() {
    let first = Engine::spawn(remote_clean()).expect("a remote spawn must handshake");
    let socket = first
        .handle
        .request_timeout(
            "nvim_get_vvar",
            vec![rmpv::Value::from("servername")],
            common::rpc_deadline(),
        )
        .expect("v:servername must answer");
    let socket = PathBuf::from(socket.as_str().expect("v:servername is a string"));
    let dir = socket
        .parent()
        .expect("a socket path has a parent")
        .to_path_buf();
    let pid: u32 = dir
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.parse().ok())
        .expect("v:servername is not in a directory named by a pid");
    assert!(
        socket.ends_with("nvim.sock") && dir.parent().is_some_and(|views| views.ends_with("view")),
        "v:servername {socket:?} is not in the far side's view directory"
    );
    assert!(
        std::os::unix::net::UnixStream::connect(&socket).is_ok(),
        "v:servername {socket:?} names no live socket"
    );
    drop(first);
    let deadline = common::rpc_poll_deadline();
    while common::pid_running(pid) {
        assert!(
            Instant::now() < deadline,
            "the remote editor {pid} outlived its client"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let second = Engine::spawn(remote_clean()).expect("a remote spawn must handshake");
    let swept = !dir.exists();
    drop(second);
    assert!(
        swept,
        "the next remote spawn left the dead editor's {dir:?}"
    );
}

/// A runtime directory for the far side, private and short enough for a
/// socket path on every platform, removed with the guard.
#[cfg(unix)]
fn far_runtime(name: &str) -> (ScratchDir, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let scratch = ScratchDir::for_sockets(&format!("far-{name}")).unwrap();
    let runtime = scratch.path().join("rt");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    (scratch, runtime)
}

/// The starts a stand-in logged, `listen` or `default` each.
#[cfg(unix)]
fn starts(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A far side's editor that cannot bind the socket view places for it is
/// started once more on its own address, through the stand-in client and
/// through the relay, whose process boundary is the real client's: it exits
/// once the far side has, carrying the far side's standard error. Each also
/// after 300 kB of that standard error, more than a pipe holds.
#[cfg(unix)]
#[test]
fn a_far_side_editor_that_cannot_bind_its_socket_starts_on_its_own_address() {
    for (spec, noise) in [
        (stub_spec(), "0"),
        (relay_spec(), "0"),
        (stub_spec(), "300000"),
        (relay_spec(), "300000"),
    ] {
        let (scratch, runtime) = far_runtime("unbindable");
        let log = scratch.path().join("starts");
        let cfg = EngineConfig::default()
            .with_arg("--clean")
            .with_remote(
                spec.with_remote_nvim_bin(fixture("nvim-unbindable").display().to_string()),
            )
            .with_env("VIEW_UNBINDABLE_NVIM", EngineConfig::default().nvim_bin)
            .with_env("VIEW_UNBINDABLE_LOG", &log)
            .with_env("VIEW_UNBINDABLE_NOISE", noise)
            .with_env("XDG_RUNTIME_DIR", &runtime)
            .with_handshake_timeout(common::rpc_deadline_for(2));
        let engine =
            Engine::spawn(cfg).expect("a far side's editor refused its socket never started");
        assert_eq!(
            starts(&log),
            ["listen", "default"],
            "the far side's editor was not started once more on its own address"
        );
        engine
            .handle
            .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
            .expect("the editor started on its own address refused a UI");
        let socket = engine
            .handle
            .request_timeout(
                "nvim_get_vvar",
                vec![rmpv::Value::from("servername")],
                common::rpc_deadline(),
            )
            .expect("v:servername must answer");
        let socket = PathBuf::from(socket.as_str().expect("v:servername is a string"));
        assert!(
            socket.starts_with(&runtime)
                && std::os::unix::net::UnixStream::connect(&socket).is_ok(),
            "v:servername {socket:?} is not a live socket on the far side's own address"
        );
    }
}

/// A far side's editor that cannot bind any address fails the spawn with
/// nvim's own words, after the one retry on its own address.
#[cfg(unix)]
#[test]
fn a_far_side_editor_that_never_listens_anywhere_fails_the_spawn_in_its_own_words() {
    for spec in [stub_spec(), relay_spec()] {
        let (scratch, runtime) = far_runtime("refusing");
        let log = scratch.path().join("starts");
        let cfg = EngineConfig::default()
            .with_remote(spec.with_remote_nvim_bin(fixture("nvim-refusing").display().to_string()))
            .with_env("VIEW_REFUSING", "refused")
            .with_env("VIEW_REFUSING_LOG", &log)
            .with_env("XDG_RUNTIME_DIR", &runtime)
            .with_handshake_timeout(common::rpc_deadline_for(2));
        let err = Engine::spawn(cfg)
            .err()
            .expect("a far side's editor that never started was reported started");
        assert_eq!(starts(&log), ["listen", "default"]);
        assert!(
            err.to_string()
                .ends_with("start: Failed to --listen: permission denied"),
            "the spawn's error does not carry the refusal: {err}"
        );
    }
}

/// The far side's sweep removes a directory whose pid it cannot see only
/// once its socket is missing or refuses a connection: an editor in another
/// pid namespace answers on its socket under a pid that reads as gone.
#[cfg(unix)]
#[test]
fn the_far_sides_sweep_keeps_a_directory_whose_socket_a_server_answers_on() {
    let (_scratch, runtime) = far_runtime("sweep");
    let views = runtime.join("view");
    std::fs::create_dir(&views).unwrap();
    let dead = view_test_support::unholdable_pid();
    let answering = views.join(dead.to_string());
    let refused = views.join(format!("{dead}.1"));
    let empty = views.join(format!("{dead}.2"));
    let not_a_socket = views.join(format!("{dead}.3"));
    for dir in [&answering, &refused, &empty, &not_a_socket] {
        std::fs::create_dir(dir).unwrap();
    }
    let _server = std::os::unix::net::UnixListener::bind(answering.join("nvim.sock")).unwrap();
    drop(std::os::unix::net::UnixListener::bind(refused.join("nvim.sock")).unwrap());
    std::fs::write(not_a_socket.join("nvim.sock"), b"").unwrap();

    let engine = Engine::spawn(remote_clean().with_env("XDG_RUNTIME_DIR", &runtime))
        .expect("a remote spawn must handshake");
    drop(engine);
    assert!(
        answering.exists(),
        "a directory whose socket a server answers on was swept"
    );
    assert!(
        !refused.exists(),
        "a directory whose socket refuses survived"
    );
    assert!(!empty.exists(), "a directory with no socket survived");
    assert!(
        !not_a_socket.exists(),
        "a directory whose socket is a plain file survived"
    );
}

/// A remote spawn whose far side finds `UNCHECKED` dead directories holding
/// a refused socket and one holding none, with `nvim-hanging` in `mode`
/// standing in for the far side's editor.
#[cfg(unix)]
struct HangingSweep {
    /// The spawn's own wall clock.
    took: Duration,
    /// The far side's checking, on its own clock: from the first check's
    /// start to the editor's.
    checked_for: Duration,
    /// The checks the editor was asked for.
    checks: Vec<String>,
    /// The refused directories the sweep removed.
    swept: Vec<PathBuf>,
    /// Whether the directory with no socket survived.
    empty_kept: bool,
}

#[cfg(unix)]
const UNCHECKED: usize = 8;

#[cfg(unix)]
fn hanging_config(runtime: &std::path::Path, log: &std::path::Path, mode: &str) -> EngineConfig {
    EngineConfig::default()
        .with_arg("--clean")
        .with_arg("-n")
        .with_remote(
            stub_spec().with_remote_nvim_bin(fixture("nvim-hanging").display().to_string()),
        )
        .with_env("VIEW_HANGING_NVIM", EngineConfig::default().nvim_bin)
        .with_env("VIEW_HANGING_LOG", log)
        .with_env("VIEW_HANGING_MODE", mode)
        .with_env("XDG_RUNTIME_DIR", runtime)
        .with_handshake_timeout(common::rpc_deadline_for(2) + Duration::from_secs(2))
}

#[cfg(unix)]
fn hanging_sweep(mode: &str) -> HangingSweep {
    let (scratch, runtime) = far_runtime(&format!("hang-{mode}"));
    let checks = scratch.path().join("checks");
    let views = runtime.join("view");
    std::fs::create_dir(&views).unwrap();
    let dead = view_test_support::unholdable_pid();
    let refused: Vec<PathBuf> = (0..UNCHECKED)
        .map(|n| views.join(format!("{dead}.{n}")))
        .collect();
    for dir in &refused {
        std::fs::create_dir(dir).unwrap();
        drop(std::os::unix::net::UnixListener::bind(dir.join("nvim.sock")).unwrap());
    }
    let empty = views.join(format!("{dead}.{UNCHECKED}"));
    std::fs::create_dir(&empty).unwrap();

    let started = Instant::now();
    let engine = Engine::spawn(hanging_config(&runtime, &checks, mode));
    let took = started.elapsed();
    assert!(
        engine.is_ok(),
        "the spawn failed after {took:?}: {:?}",
        engine.as_ref().err()
    );
    drop(engine);
    let stamp = |suffix: &str| {
        let mut path = checks.clone().into_os_string();
        path.push(suffix);
        std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .expect("the stand-in leaves a stamp for each end of the checking")
    };
    let checked_for = stamp(".embed")
        .duration_since(stamp(".first"))
        .expect("the editor started before its first check");
    HangingSweep {
        took,
        checked_for,
        checks: starts(&checks),
        swept: refused.into_iter().filter(|dir| !dir.exists()).collect(),
        empty_kept: empty.exists(),
    }
}

/// The far side's checking ended within one poll of the sweep's bound.
///
/// Read on the far side's own clock, since the spawn's wall clock carries
/// the handshake and the host's load on top of it and so cannot tell one
/// bound from two.
#[cfg(unix)]
fn assert_one_bound(sweep: &HangingSweep) {
    let bound = view_test_support::HostBudget::new(
        view_engine::process::REMOTE_SWEEP_BOUND + view_engine::process::REMOTE_SWEEP_POLL,
        Duration::from_millis(200),
    );
    assert!(
        sweep.checked_for < bound.total(),
        "the far side checked for {:?} against a bound of {bound}",
        sweep.checked_for
    );
}

/// The far side's sweep gives its socket checks
/// [`view_engine::process::REMOTE_SWEEP_BOUND`] in all. An editor whose
/// headless start hangs is asked once and costs a spawn that bound once,
/// however many directories wait on a check, and every directory it could
/// not check is kept for a later start; a directory with no socket needs no
/// check and is still removed.
#[cfg(unix)]
#[test]
fn a_far_side_editor_whose_check_hangs_costs_the_spawn_one_bound_for_the_whole_sweep() {
    let (control_scratch, control_runtime) = far_runtime("hang-control");
    let started = Instant::now();
    drop(
        Engine::spawn(hanging_config(
            &control_runtime,
            &control_scratch.path().join("checks"),
            "",
        ))
        .expect("a remote spawn must handshake"),
    );
    let control = started.elapsed();

    let sweep = hanging_sweep("");
    assert_one_bound(&sweep);
    // a wedge guard only: a sweep that never ends fails here and not at the
    // handshake timeout
    assert!(
        sweep.took
            < control
                + view_test_support::HostBudget::new(
                    view_engine::process::REMOTE_SWEEP_BOUND,
                    Duration::from_secs(3)
                )
                .total(),
        "{UNCHECKED} hanging checks cost the spawn {:?} against {control:?} without them",
        sweep.took
    );
    assert!(
        sweep.swept.is_empty(),
        "directories no check answered for were swept: {:?}",
        sweep.swept
    );
    assert!(!sweep.empty_kept, "a directory with no socket survived");
    assert_eq!(
        sweep.checks,
        ["check"],
        "the sweep asked a hanging editor more than once"
    );
}

/// A check started just before the sweep's bound is spent is killed within
/// a poll of it: an editor whose first check answers late and whose later
/// ones hang costs the spawn one bound, and the second check is not given a
/// bound of its own.
#[cfg(unix)]
#[test]
fn a_check_under_way_when_the_sweep_is_out_of_time_ends_with_it() {
    // the first check answers 0.2 s inside the bound, which a loaded host
    // can spend before that check starts, and then no second check is under
    // way when the bound is spent
    let mut sweep = hanging_sweep("slowhang");
    for _ in 1..3 {
        if sweep.checks.len() > 1 {
            break;
        }
        sweep = hanging_sweep("slowhang");
    }
    assert_one_bound(&sweep);
    assert!(
        sweep.swept.is_empty(),
        "directories no check answered for were swept: {:?}",
        sweep.swept
    );
    assert!(!sweep.empty_kept, "a directory with no socket survived");
    assert_eq!(
        sweep.checks,
        ["check", "check"],
        "the first check did not answer inside the bound, so no check was \
         under way when it was spent"
    );
}

/// A far-side check that dies of a signal before the sweep's bound is spent
/// ends the checking as a killed one does: the editor is asked once, and
/// every directory left unchecked is kept.
#[cfg(unix)]
#[test]
fn a_check_killed_before_the_sweep_is_out_of_time_ends_the_checking() {
    let sweep = hanging_sweep("selfkill");
    assert!(
        sweep.swept.is_empty(),
        "directories no check answered for were swept: {:?}",
        sweep.swept
    );
    assert!(!sweep.empty_kept, "a directory with no socket survived");
    assert_eq!(
        sweep.checks,
        ["check"],
        "a check killed before the bound was spent did not end the checking"
    );
}

/// A spawn whose startup chunk travels over the connection's standard input
/// starts the far editor at the size the spawn named with the whole chunk
/// run, serves requests over the stream behind the chunk, and leaves
/// neither the reader's file nor its variable behind.
#[test]
fn a_startup_chunk_sent_over_standard_input_runs_and_leaves_nothing_behind() {
    let far_tmp = scratch("startup-stdin");
    let far_runtime = ScratchDir::for_sockets("startup-stdin-rt").unwrap();
    // with no runtime folder named, nvim keeps its own server socket under
    // $TMPDIR/nvim.<user>, the default on macOS
    let engine = Engine::spawn(
        remote_clean()
            .with_remote(stub_spec().with_startup_over_stdin(true))
            .with_late_attach(97, 31)
            .with_env("TMPDIR", far_tmp.path())
            .with_env("XDG_RUNTIME_DIR", far_runtime.path()),
    )
    .expect("a remote spawn must handshake");
    assert_eq!(
        engine
            .handle
            .eval_str("join([g:view, &columns, &lines, exists(':View')], ' ')")
            .unwrap(),
        "1 97 31 2",
        "the chunk did not run whole"
    );
    assert_eq!(
        engine
            .handle
            .eval_str("string(getenv('VIEW_STARTUP_FILE'))")
            .unwrap(),
        "v:null",
        "the editor kept the reader's variable"
    );
    let left: Vec<_> = std::fs::read_dir(far_tmp.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(left.is_empty(), "the reader's directory was kept: {left:?}");
}

/// A connection that ends partway through a startup chunk sent over
/// standard input fails the spawn with the far side's own line saying how
/// much of the chunk arrived, and leaves no directory behind.
#[test]
fn a_startup_chunk_cut_short_fails_the_spawn_in_the_far_sides_words() {
    let far_tmp = scratch("startup-stdin-short");
    let spec = RemoteSpec::new("view-test-host")
        .with_ssh_bin(fixture("fake-ssh-short-input"))
        .with_startup_over_stdin(true);
    let refused = Engine::spawn(
        remote_clean()
            .with_remote(spec)
            .with_late_attach(97, 31)
            .with_env("TMPDIR", far_tmp.path()),
    );
    let message = match refused {
        Ok(_) => String::from("the spawn was accepted"),
        Err(err) => err.to_string(),
    };
    assert!(
        message.contains("view: the far side cannot start: 1000 of the ")
            && message.ends_with(" bytes of its startup chunk arrived"),
        "{message}"
    );
    let left: Vec<_> = std::fs::read_dir(far_tmp.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert!(left.is_empty(), "the reader's directory was kept: {left:?}");
}
