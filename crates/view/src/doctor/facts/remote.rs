//! What `view doctor` asks about another machine: the ssh client a remote
//! session runs and, with `--remote`, whether the host answers and which
//! editor runs there.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use view_engine::process::{EngineConfig, RemoteSpec, DEFAULT_HANDSHAKE_TIMEOUT};
use view_native::config::ResolvedConfig;

use crate::remote_guard::{FarRun, SSH_CLIENT_FAILURE};
use crate::remote_target::{by_hand, local_word};

use super::{Chosen, EngineVersion};

/// How long a session started with `view --remote` gives the far editor
/// to answer before it gives up.
pub(crate) const PLAIN_BOUND: Duration = DEFAULT_HANDSHAKE_TIMEOUT;

/// How long the far machine is given to answer: the time a session started
/// with `--detachable` or `--session` gives its far launch, the longest any
/// session waits, so a host some session reaches is never reported silent.
#[cfg(unix)]
pub(crate) const FAR_BOUND: Duration = view_engine::sessions::far_launch_within(PLAIN_BOUND);

/// How long the far machine is given to answer: [`PLAIN_BOUND`], since
/// Windows starts no detachable session and so no far launch.
#[cfg(not(unix))]
pub(crate) const FAR_BOUND: Duration = PLAIN_BOUND;

/// How much of the far editor's answer is read. Its version is on the first
/// line, after whatever a login banner prints.
const FAR_OUTPUT_CAP: usize = 64 * 1024;

/// The exit status `env` gives for a program it cannot find.
const NOT_FOUND: i32 = 127;

/// The ssh client, and the machine `--remote` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteFacts {
    /// The ssh client a remote session runs, as the session names it.
    pub(crate) client: PathBuf,
    /// The file that client resolves to, or `None` where there is none.
    pub(crate) found: Option<PathBuf>,
    /// The machine `--remote` names, or `None` without it.
    pub(crate) far: Option<FarFacts>,
}

/// The machine `--remote` names and what it answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FarFacts {
    /// The destination, as the session hands it to ssh.
    pub(crate) host: String,
    /// The flags after `--remote <host>` that reach the host the same way:
    /// the port and the ssh options, each led by a space and each word
    /// quoted for the shell.
    pub(crate) flags: String,
    /// The line that checks the connection by hand.
    pub(crate) hand_connect: String,
    /// The line that asks the far editor its version by hand.
    pub(crate) hand_editor: String,
    /// Whether an ssh option that runs a command is printed as `KEY=...`
    /// in the three lines above.
    pub(crate) hidden: bool,
    /// The far editor, as the session names it there.
    pub(crate) editor: String,
    /// Which rule picked the far editor.
    pub(crate) chosen: Chosen,
    /// What the host answered, or `None` where it was not asked: no ssh
    /// client was found, or the report names a section that needs no
    /// answer.
    pub(crate) answer: Option<FarAnswer>,
    /// How long the answer took, or `None` where the host was not asked.
    pub(crate) took: Option<Duration>,
}

/// What the far machine answered when its editor was asked its version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FarAnswer {
    /// The editor answered with its version.
    Version(EngineVersion),
    /// The editor ran and named no version.
    NoVersion,
    /// The host has no editor by that name.
    NoEditor,
    /// The host answered and the far command exited with this status.
    Exited(i32),
    /// The ssh client exited with its own failure status: it could not
    /// connect or log in without asking. `detail` is its last stderr line,
    /// filtered of control and bidirectional characters.
    Unreachable { detail: Option<String> },
    /// Nothing answered within [`FAR_BOUND`].
    Silent,
    /// The client could not be started, or ended on a signal: the text
    /// says which.
    Failed(String),
}

/// The ssh client a session with `cli` and `resolved` runs, and with
/// `--remote`, the host it names: asked about its editor when `ask` is set,
/// and left unasked otherwise.
pub(crate) fn remote(cli: &crate::Cli, resolved: &ResolvedConfig, ask: bool) -> RemoteFacts {
    let spec = cli.remote.as_deref().map(|value| {
        let target = crate::remote_target::split_remote_target(value);
        crate::remote_target::remote_spec(cli, &resolved.engine, &target)
    });
    let client = spec
        .as_ref()
        .map_or_else(|| RemoteSpec::new("").ssh_bin, |spec| spec.ssh_bin.clone());
    let found = crate::on_path::locate(
        &client,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    );
    let chosen = super::chosen(resolved, &EngineConfig::default().nvim_bin);
    let far = spec.map(|spec| {
        let asked = (ask && found.is_some()).then(|| {
            let started = Instant::now();
            (self::ask(&spec, FAR_BOUND), started.elapsed())
        });
        far(&spec, chosen, asked)
    });
    RemoteFacts { client, found, far }
}

/// The facts for the host `spec` names, with `asked` what it answered and
/// how long that took.
pub(super) fn far(
    spec: &RemoteSpec,
    chosen: Chosen,
    asked: Option<(FarAnswer, Duration)>,
) -> FarFacts {
    let mut shown = spec.clone();
    let mut hidden = false;
    for opt in &mut shown.extra_ssh_opts {
        if let Some(key) = runs_a_command(opt) {
            *opt = format!("{key}=...");
            hidden = true;
        }
    }
    let mut flags = String::new();
    if let Some(port) = shown.port {
        flags.push_str(&format!(" --ssh-port {port}"));
    }
    for opt in &shown.extra_ssh_opts {
        flags.push_str(&format!(" --ssh-opt {}", local_word(opt)));
    }
    let (answer, took) = asked.unzip();
    FarFacts {
        host: spec.target.clone(),
        flags,
        hand_connect: by_hand(&shown, &["true"]),
        hand_editor: by_hand(&shown, &shown.editor_words(&["--version"])),
        hidden,
        editor: spec.remote_nvim_bin.clone(),
        chosen,
        answer,
        took,
    }
}

/// The ssh options whose value is a command line or an environment, either
/// of which can hold a credential, in the lower case `ssh_config` keys
/// match in.
const COMMAND_OPTIONS: [&str; 5] = [
    "proxycommand",
    "localcommand",
    "remotecommand",
    "knownhostscommand",
    "setenv",
];

/// The key of the ssh option `opt`, `Key=value` or `Key value`, when its
/// value is hidden: one of [`COMMAND_OPTIONS`], or a `Match` holding
/// `exec`. ssh reads a keyword or an argument written in double quotes as
/// the bare word, so each is compared without them.
fn runs_a_command(opt: &str) -> Option<&str> {
    let split = |c: char| c == '=' || c.is_whitespace();
    let mut words = opt
        .split(split)
        .filter(|word| !word.is_empty())
        .map(|word| word.trim_matches('"'));
    let key = words.next().unwrap_or_default();
    let command = COMMAND_OPTIONS
        .iter()
        .any(|named| key.eq_ignore_ascii_case(named));
    let match_exec =
        key.eq_ignore_ascii_case("match") && words.any(|word| word.eq_ignore_ascii_case("exec"));
    (command || match_exec).then_some(key)
}

/// What the host `spec` names answers, within `bound`, when its editor is
/// asked its version over a connection made the way a session makes one.
fn ask(spec: &RemoteSpec, bound: Duration) -> FarAnswer {
    let line = match spec.editor_line(&["--version"]) {
        Ok(line) => line,
        Err(err) => return FarAnswer::Failed(format!("could not be given the line: {err}")),
    };
    match crate::remote_guard::run_far(spec, &line, bound, FAR_OUTPUT_CAP) {
        FarRun::Exited {
            code: 0, stdout, ..
        } => version(&stdout).map_or(FarAnswer::NoVersion, FarAnswer::Version),
        FarRun::Exited {
            code: SSH_CLIENT_FAILURE,
            detail,
            ..
        } => FarAnswer::Unreachable { detail },
        FarRun::Exited {
            code: NOT_FOUND, ..
        } => FarAnswer::NoEditor,
        FarRun::Exited { code, .. } => FarAnswer::Exited(code),
        FarRun::Signalled => FarAnswer::Failed("ended on a signal".to_owned()),
        FarRun::Silent => FarAnswer::Silent,
        FarRun::NotRun(err) => FarAnswer::Failed(format!("could not be started: {err}")),
    }
}

/// The version on the first line of `stdout` that starts `NVIM v`, the way
/// `nvim --version` writes it, or `None` where that line names no whole
/// version. Lines before it are a login banner's.
fn version(stdout: &[u8]) -> Option<EngineVersion> {
    let text = String::from_utf8_lossy(stdout);
    let word = text
        .lines()
        .find_map(|line| line.strip_prefix("NVIM v"))?
        .split_whitespace()
        .next()?;
    let (release, prerelease) = match word.split_once('-') {
        Some((release, _)) => (release, true),
        None => (word, false),
    };
    let mut parts = release.split('.').map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) => Some(EngineVersion {
            major,
            minor,
            patch: Some(patch),
            prerelease,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[cfg(unix)]
    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures")
            .join(name)
            .canonicalize()
            .expect("the test fixtures are committed alongside the crate")
    }

    /// A host reached through the committed client `ssh`, whose editor is
    /// the committed fixture `editor` or, where no fixture has the name,
    /// the name as given.
    #[cfg(unix)]
    fn host(ssh: &str, editor: &str) -> RemoteSpec {
        let editor = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures")
            .join(editor)
            .canonicalize()
            .map_or_else(|_| editor.to_owned(), |path| path.display().to_string());
        RemoteSpec::new("view-test-host")
            .with_ssh_bin(fixture(ssh))
            .with_remote_nvim_bin(editor)
    }

    fn release(major: u64, minor: u64, patch: u64) -> EngineVersion {
        EngineVersion {
            major,
            minor,
            patch: Some(patch),
            prerelease: false,
        }
    }

    #[test]
    fn a_version_is_read_from_the_line_nvim_writes_it_on() {
        assert_eq!(
            version(b"NVIM v0.12.4\nBuild type: Release\n"),
            Some(release(0, 12, 4))
        );
        assert_eq!(
            version(b"welcome to devbox\nNVIM v0.13.0-dev-512+g1a2b3c4\n"),
            Some(EngineVersion {
                prerelease: true,
                ..release(0, 13, 0)
            })
        );
    }

    #[test]
    fn a_line_that_names_no_whole_version_is_no_version() {
        for out in [
            &b""[..],
            b"nvim 0.12.4\n",
            b"NVIM v0.12\n",
            b"NVIM v0.12.4.1\n",
            b"NVIM \x1b]0;x\x07v0.12.4\n",
            b"NVIM v0.12.4\x1b[2J\n",
            b"VIM - Vi IMproved 9.1\n",
        ] {
            assert_eq!(version(out), None, "{:?}", String::from_utf8_lossy(out));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_host_that_answers_reports_its_editors_version() {
        let answer = ask(&host("fake-ssh", "nvim-version"), FAR_BOUND);
        assert_eq!(answer, FarAnswer::Version(release(0, 10, 4)));
    }

    #[cfg(unix)]
    #[test]
    fn a_host_with_no_editor_by_that_name_says_so() {
        let answer = ask(&host("fake-ssh", "view-no-such-nvim"), FAR_BOUND);
        assert_eq!(answer, FarAnswer::NoEditor);
    }

    #[cfg(unix)]
    #[test]
    fn a_client_that_cannot_connect_is_told_apart_from_a_missing_editor() {
        let answer = ask(&host("fake-ssh-reject", "nvim-version"), FAR_BOUND);
        assert_eq!(
            answer,
            FarAnswer::Unreachable {
                detail: Some("view-test-host: Permission denied (publickey).".to_owned())
            }
        );
    }

    /// The client's own reason is kept as one line with nothing in it that
    /// moves the cursor or reorders the text around it.
    #[cfg(unix)]
    #[test]
    fn the_reason_a_client_gives_is_kept_filtered() {
        let answer = ask(&host("fake-ssh-reject-hostile", "nvim-version"), FAR_BOUND);
        assert_eq!(
            answer,
            FarAnswer::Unreachable {
                detail: Some(
                    "[2Jssh: connect to https://ada:PLANTED-9c1e@devbox port 22: Connection \
                     refused"
                        .to_owned()
                )
            }
        );
    }

    /// A far editor the host has and cannot run is the host answering with
    /// the status the far command ended with.
    #[cfg(unix)]
    #[test]
    fn an_editor_that_ran_and_failed_is_the_host_answering() {
        let answer = ask(&host("fake-ssh", "nvim-not-executable"), FAR_BOUND);
        assert_eq!(answer, FarAnswer::Exited(126));
    }

    #[cfg(unix)]
    #[test]
    fn a_host_that_never_answers_is_left_at_the_bound() {
        let started = std::time::Instant::now();
        let bound = Duration::from_millis(300);
        let answer = ask(&host("fake-ssh-hang", "nvim-version"), bound);
        assert_eq!(answer, FarAnswer::Silent);
        let budget = view_test_support::HostBudget::new(bound, Duration::from_millis(500));
        assert!(
            started.elapsed() < budget.total(),
            "{started:?}, over {budget}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_hostile_answer_is_no_version_and_keeps_none_of_its_text() {
        let answer = ask(&host("fake-ssh", "nvim-hostile"), FAR_BOUND);
        assert_eq!(answer, FarAnswer::NoVersion);
    }

    #[test]
    fn the_flags_and_the_line_by_hand_reach_the_host_the_session_reaches() {
        let spec = RemoteSpec::new("ada@mbp")
            .with_port(2222)
            .with_ssh_opt("ProxyJump bastion");
        let far = far(&spec, Chosen::Path, None);
        assert_eq!(far.flags, " --ssh-port 2222 --ssh-opt 'ProxyJump bastion'");
        assert_eq!(far.hand_connect, by_hand(&spec, &["true"]));
        assert_eq!(
            far.hand_editor,
            "ssh -T -o BatchMode=yes -p 2222 -o 'ProxyJump bastion' ada@mbp \
             'env -- nvim --version'"
        );
        assert_eq!(far.editor, "nvim");
        assert_eq!((far.answer, far.took), (None, None));
        let plain = super::far(&RemoteSpec::new("mbp"), Chosen::Path, None);
        assert_eq!(
            (plain.flags.as_str(), plain.hand_connect.as_str()),
            ("", "ssh -T -o BatchMode=yes mbp true")
        );
    }

    /// An ssh option whose value runs a command prints as `KEY=...` in the
    /// flags and in both lines by hand, whatever case its key is written in;
    /// any other option prints whole.
    #[test]
    fn an_option_that_runs_a_command_prints_as_its_key_alone() {
        for (opt, key) in [
            (
                "ProxyCommand=ssh -W %h:%p jump --token s3cret",
                "ProxyCommand",
            ),
            ("localcommand echo s3cret", "localcommand"),
            ("RemoteCommand=env S=s3cret sh", "RemoteCommand"),
            ("KNOWNHOSTSCOMMAND /bin/s3cret", "KNOWNHOSTSCOMMAND"),
            ("Match exec \"s3cret\"", "Match"),
            ("match=Exec s3cret", "match"),
            ("SetEnv TOKEN=s3cret", "SetEnv"),
            ("setenv=TOKEN=s3cret", "setenv"),
            ("\"ProxyCommand\" nc s3cret 22", "ProxyCommand"),
            ("Match all \"exec\" s3cret", "Match"),
        ] {
            let spec = RemoteSpec::new("ada@mbp").with_ssh_opt(opt);
            let far = far(&spec, Chosen::Path, None);
            assert!(far.hidden, "{opt}");
            for line in [&far.flags, &far.hand_connect, &far.hand_editor] {
                assert!(!line.contains("s3cret"), "{opt}: {line}");
                assert!(line.contains(&format!("{key}=...")), "{opt}: {line}");
            }
        }
        for opt in ["ProxyJump bastion", "Match host mbp", "ProxyCommandX=1"] {
            let far = far(
                &RemoteSpec::new("mbp").with_ssh_opt(opt),
                Chosen::Path,
                None,
            );
            assert!(!far.hidden, "{opt}");
            assert!(far.flags.contains(&local_word(opt)), "{opt}: {}", far.flags);
        }
    }

    #[test]
    fn the_far_bound_is_the_longest_a_session_waits() {
        assert_eq!(PLAIN_BOUND, DEFAULT_HANDSHAKE_TIMEOUT);
        #[cfg(unix)]
        {
            assert_eq!(
                FAR_BOUND,
                view_engine::sessions::far_launch_within(DEFAULT_HANDSHAKE_TIMEOUT)
            );
            assert!(FAR_BOUND > PLAIN_BOUND);
        }
        #[cfg(not(unix))]
        assert_eq!(FAR_BOUND, PLAIN_BOUND);
    }
}
