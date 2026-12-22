//! What `--remote` names: ssh's destination, the path the far editor
//! opens, and the [`RemoteSpec`] the remote flags describe.

use view_engine::process::RemoteSpec;
use view_native::config::ResolvedEngine;

/// A `--remote` value split at the one colon that separates ssh's own
/// `[user@]host` destination from the path the remote editor opens.
///
/// Borrowed rather than owned: both halves are substrings of the value as
/// typed, which is what keeps the pass-through guarantee checkable -- there
/// is no owned copy anywhere on this path for a resolution step to have
/// rewritten.
pub(crate) struct RemoteTarget<'a> {
    /// `[user@]host`, handed to the ssh client exactly as typed.
    pub(crate) destination: &'a str,
    /// The path the remote editor opens, or `None` when the value named no
    /// path at all (`host`) or named an empty one (`host:`, scp's own
    /// spelling of the remote login directory). Both mean the remote
    /// `$HOME`, which is where an editor started with no file argument
    /// already opens.
    pub(crate) path: Option<&'a str>,
}

/// Splits `[user@]host[:path]` at the first colon that follows the
/// destination.
///
/// Not a hostname parser, and deliberately not one: the destination is ssh's
/// to interpret (an alias, an address, a name), and every syntax it accepts
/// must survive this function unchanged. Only two ambiguities are resolved,
/// both structural rather than syntactic:
///
/// - an `@` after the first colon belongs to the path (`host:/srv/a@b`), so
///   it never shifts where the destination is looked for;
/// - a bracketed address literal owns the colons inside it, so the scan for
///   the separator resumes after the closing bracket (`[2001:db8::1]:x`),
///   matching how scp reads the same syntax. A literal never closed
///   (`[::1`) names no path at all, which is what both ssh and scp do with
///   it: the whole value goes to the client, which reports the host it
///   could not resolve as the user typed it.
pub(crate) fn split_remote_target(value: &str) -> RemoteTarget<'_> {
    let host_start = match value.find('@') {
        Some(at) if !value[..at].contains(':') => at + 1,
        _ => 0,
    };
    let scan_from = if value[host_start..].starts_with('[') {
        match value[host_start..].find(']') {
            Some(close) => host_start + close + 1,
            None => {
                return RemoteTarget {
                    destination: value,
                    path: None,
                }
            }
        }
    } else {
        host_start
    };
    match value[scan_from..].find(':') {
        Some(rel) => {
            let (destination, rest) = value.split_at(scan_from + rel);
            let path = &rest[1..];
            RemoteTarget {
                destination,
                path: (!path.is_empty()).then_some(path),
            }
        }
        None => RemoteTarget {
            destination: value,
            path: None,
        },
    }
}

/// The host the pill names for this session, or `None` for a local one.
///
/// ssh's own destination as the user typed it, path and all else split off:
/// a person with three windows open on three machines has nothing else on
/// screen that says which is which.
pub(crate) fn pill_host(remote: Option<&str>) -> Option<String> {
    remote.map(|value| split_remote_target(value).destination.to_string())
}

/// The root a remote session's tree and picker list, as `--remote` named
/// it, or `None` where it named none. The far editor resolves it, a file
/// to the folder holding it and `None` to the path its session was started
/// on or else its login folder, and its first answer replaces this value
/// with the absolute folder.
pub(crate) fn remote_root(remote: Option<&str>) -> Option<String> {
    remote
        .and_then(|value| split_remote_target(value).path)
        .map(str::to_owned)
}

pub(crate) use view_core::path::shell_word;

/// `value` as one word the shell a person types into on this machine reads
/// back unchanged: PowerShell on Windows, a POSIX shell elsewhere.
pub(crate) fn local_word(value: &str) -> String {
    if cfg!(windows) {
        view_core::path::powershell_word(value)
    } else {
        shell_word(value)
    }
}

/// `words`, each already a [`local_word`], as one line that shell runs. On
/// Windows a line whose program is quoted starts with PowerShell's call
/// operator `&`, since PowerShell reads a quoted string that starts a line
/// as a value to print.
pub(crate) fn local_line(words: &[String]) -> String {
    line_for(words, cfg!(windows))
}

/// [`local_line`] for PowerShell where `windows`, and for a POSIX shell
/// otherwise.
fn line_for(words: &[String], windows: bool) -> String {
    let line = words.join(" ");
    if windows && line.starts_with('\'') {
        format!("& {line}")
    } else {
        line
    }
}

/// The line a person runs to send the far command whose words are `far` to
/// the host `spec` names, over a connection made the way a session makes
/// one: the client, the session's connection options and the destination,
/// each a word the local shell reads back unchanged, then the far command
/// as one more such word, holding each of `far` quoted for the far shell
/// that reads it again.
pub(crate) fn by_hand(spec: &RemoteSpec, far: &[&str]) -> String {
    let far_line: Vec<String> = far.iter().map(|word| shell_word(word)).collect();
    let mut words = vec![local_word(&spec.ssh_bin.to_string_lossy())];
    words.extend(spec.connection_args().iter().map(|arg| local_word(arg)));
    words.push(local_word(&far_line.join(" ")));
    local_line(&words)
}

/// The characters OpenSSH refuses in a host name given on its command line.
const REFUSED_IN_HOST: &str = "'`\"$\\;&<>|(){}";

/// The characters OpenSSH refuses in a user name given on its command line.
const REFUSED_IN_USER: &str = "'`\";&<>|(){}";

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

/// The ssh option `opt`, `Key=value` or `Key value`, as `Key=...` when its
/// value can hold a credential: one of [`COMMAND_OPTIONS`], or a `Match`
/// holding `exec`. `view doctor` and the note a detached session leaves
/// both print an option through this. ssh reads a keyword or an argument
/// written in double quotes as the bare word, so each is compared without
/// them.
pub(crate) fn masked_ssh_opt(opt: &str) -> Option<String> {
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
    (command || match_exec).then(|| format!("{key}=..."))
}

/// Refuses a `--remote` value whose destination ssh would not take as one:
/// an empty one, one the client reads as its own option, and one holding a
/// character OpenSSH refuses in a user or host name given on its command
/// line (shell syntax, white space in the host, a control character). A
/// user name is what comes before the destination's last `@`, as ssh splits
/// it. Everything else (an alias, `user@host`, an address literal in
/// brackets) is the client's own to resolve. The path after the
/// destination is the far editor's and is never refused here.
///
/// # Errors
///
/// The refusal, naming the destination and what is wrong with it.
pub(crate) fn deny_unusable_destination(remote: &str) -> anyhow::Result<()> {
    // here is the only place these can be refused before the terminal is
    // taken over: `Engine::spawn` refuses the first two as well, after a
    // full alternate-screen enter and exit
    if remote.is_empty() {
        anyhow::bail!(
            "--remote was given an empty destination: name the host as \
             --remote [USER@]HOST[:PATH]"
        );
    }
    if remote.starts_with('-') {
        anyhow::bail!(
            "--remote {} names no host: ssh reads a destination starting \
             with a dash as one of its options. Name the host as \
             --remote [USER@]HOST[:PATH], and pass ssh options with --ssh-opt",
            remote.escape_debug()
        );
    }
    let destination = split_remote_target(remote).destination;
    let (user, host) = destination.rsplit_once('@').unwrap_or(("", destination));
    let in_host = host
        .chars()
        .find(|c| c.is_whitespace() || c.is_control() || REFUSED_IN_HOST.contains(*c));
    let refused = in_host.map(|c| (c, "host")).or_else(|| {
        user.chars()
            .find(|c| c.is_control() || REFUSED_IN_USER.contains(*c))
            .map(|c| (c, "user"))
    });
    if let Some((c, part)) = refused {
        anyhow::bail!(
            "--remote {} names a destination ssh refuses: ssh takes no \
             {c:?} in a {part} name on its command line. Name the host as \
             --remote [USER@]HOST[:PATH], or give it a name in ~/.ssh/config \
             and pass that name",
            remote.escape_debug()
        );
    }
    Ok(())
}

/// The [`RemoteSpec`] `cli`'s remote flags describe, for a `target` already
/// split out of `--remote`'s value, for a launch from Windows where
/// `windows`.
///
/// The destination is not validated here beyond the split: an empty one, or
/// one a client reads as its own option, is refused by `Engine::spawn`
/// before a connection is attempted, and everything else is the client's own
/// to resolve and to report on.
pub(crate) fn remote_spec(
    cli: &crate::Cli,
    engine: &ResolvedEngine,
    target: &RemoteTarget<'_>,
    windows: bool,
) -> RemoteSpec {
    // the chunk is longer than the command line Windows takes
    let mut spec = RemoteSpec::new(target.destination).with_startup_over_stdin(windows);
    // a non-UTF-8 path cannot cross to the far side as text and is refused
    // by `deny_incoherent_remote` before this runs; falling back to the
    // remote `PATH` lookup keeps this total without inventing a name
    if let Some(bin) = engine
        .nvim_bin
        .value
        .as_deref()
        .and_then(std::path::Path::to_str)
    {
        spec = spec.with_remote_nvim_bin(bin);
    }
    if let Some(port) = cli.ssh_port {
        spec = spec.with_port(port);
    }
    for opt in &cli.ssh_opt {
        spec = spec.with_ssh_opt(opt.clone());
    }
    spec
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[cfg(unix)]
    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures")
            .join(name)
            .canonicalize()
            .expect("the test fixtures are committed alongside the crate")
    }

    /// On Windows the hand line is a PowerShell line: a quoted client is
    /// run through `&`, and the far command, quoted for the far POSIX
    /// shell, is quoted again with PowerShell's doubled quotes.
    #[test]
    fn a_hand_line_is_quoted_for_the_shell_of_this_machine() {
        let spec = RemoteSpec::new("mbp").with_ssh_bin(r"C:\Program Files\OpenSSH\ssh.exe");
        let line = by_hand(&spec, &["env", "--", "it's", "--version"]);
        if cfg!(windows) {
            assert_eq!(
                line,
                r"& 'C:\Program Files\OpenSSH\ssh.exe' -T -o BatchMode=yes mbp 'env -- ''it''\''''s'' --version'"
            );
        } else {
            assert_eq!(
                line,
                r"'C:\Program Files\OpenSSH\ssh.exe' -T -o BatchMode=yes mbp 'env -- '\''it'\''\'\'''\''s'\'' --version'"
            );
        }
        assert_eq!(
            local_line(&[local_word("view"), local_word("doctor")]),
            "view doctor"
        );
    }

    /// PowerShell prints a quoted string that starts a line, so only a
    /// line whose program is quoted starts with `&`. A POSIX line never
    /// does.
    #[test]
    fn only_a_powershell_line_with_a_quoted_program_starts_with_the_call_operator() {
        let words = |words: &[&str]| -> Vec<String> {
            words.iter().map(|word| (*word).to_owned()).collect()
        };
        let quoted = words(&[r"'C:\Program Files\nvim.exe'", "--version"]);
        assert_eq!(
            line_for(&quoted, true),
            r"& 'C:\Program Files\nvim.exe' --version"
        );
        assert_eq!(
            line_for(&quoted, false),
            r"'C:\Program Files\nvim.exe' --version"
        );
        let plain = words(&[r"C:\tools\nvim.exe", "'a b'"]);
        assert_eq!(line_for(&plain, true), r"C:\tools\nvim.exe 'a b'");
        assert_eq!(line_for(&plain, false), r"C:\tools\nvim.exe 'a b'");
        assert_eq!(line_for(&[], true), "");
    }

    /// The line printed for a far editor whose path holds shell syntax,
    /// read by this machine's shell and then by the far shell the
    /// committed client stands in for, runs that editor with its path as
    /// one word and runs none of the syntax, on either side.
    #[cfg(unix)]
    #[test]
    fn a_hand_line_reaches_the_far_editor_as_one_word_whatever_it_holds() {
        for (at, name) in [
            "my nvim",
            "it's nvim",
            "say \"nvim\"",
            "nvim;touch marker",
            "$(touch marker)",
            "`touch marker`",
        ]
        .into_iter()
        .enumerate()
        {
            let dir = view_test_support::ScratchDir::new(&format!("hand-line-{at}")).unwrap();
            let editor = dir.join(name);
            std::os::unix::fs::symlink(fixture("remote-probe"), &editor).unwrap();
            let spec = RemoteSpec::new("view-test-host")
                .with_ssh_bin(fixture("fake-ssh"))
                .with_port(2222)
                .with_ssh_opt("SetEnv=A=b c")
                .with_remote_nvim_bin(editor.to_str().unwrap());
            let line = by_hand(&spec, &spec.editor_words(&["--version"]));
            let out = dir.join("argv");
            let status = std::process::Command::new("sh")
                .arg("-c")
                .arg(&line)
                .current_dir(dir.path())
                .env("VIEW_PROBE_OUT", &out)
                .env("VIEW_PROBE_VALUE", "reached")
                .status()
                .unwrap();
            assert!(status.success(), "{name}: {line}");
            assert_eq!(
                std::fs::read_to_string(&out).unwrap(),
                "reached\n--version\n",
                "{name}: {line}"
            );
            assert!(!dir.join("marker").exists(), "{name} ran: {line}");
        }
    }

    #[test]
    fn a_hand_line_carries_the_session_connection_words_each_quoted() {
        let spec = RemoteSpec::new("ada@mbp")
            .with_port(2222)
            .with_ssh_opt("ProxyJump bastion");
        assert_eq!(
            by_hand(&spec, &["true"]),
            "ssh -T -o BatchMode=yes -p 2222 -o 'ProxyJump bastion' ada@mbp true"
        );
        let spec = RemoteSpec::new("[::1]").with_remote_nvim_bin("/opt/it's/nvim");
        // the far command is quoted for the far POSIX shell, then again for
        // the shell this machine types into
        let far = if cfg!(windows) {
            r"'env -- ''/opt/it''\''''s/nvim'' --version'"
        } else {
            r"'env -- '\''/opt/it'\''\'\'''\''s/nvim'\'' --version'"
        };
        assert_eq!(
            by_hand(&spec, &spec.editor_words(&["--version"])),
            format!("ssh -T -o BatchMode=yes '[::1]' {far}")
        );
    }

    #[test]
    fn a_destination_ssh_takes_passes_and_the_path_after_it_is_never_read() {
        for remote in [
            "mbp",
            "ada@mbp",
            "ada@mbp:/srv/a b;$(x)",
            "[2001:db8::1]",
            "ada@[fe80::1%eth0]:notes",
            "MACHINE$@mbp",
            "ada@host@mbp",
        ] {
            assert!(
                deny_unusable_destination(remote).is_ok(),
                "{remote}: {:?}",
                deny_unusable_destination(remote)
            );
        }
    }

    #[test]
    fn a_destination_ssh_refuses_is_refused_naming_what_is_wrong() {
        for (remote, said) in [
            ("", "empty destination"),
            ("-oProxyCommand=x", "names no host"),
            ("$(id)", "'$' in a host name"),
            ("mbp;id", "';' in a host name"),
            ("m bp", "' ' in a host name"),
            ("`id`@mbp", "'`' in a user name"),
            ("ad'a@mbp", "'\\'' in a user name"),
            ("mbp\u{1b}[2J", "'\\u{1b}' in a host name"),
        ] {
            let err = deny_unusable_destination(remote).unwrap_err().to_string();
            assert!(err.contains(said), "{remote:?}: {err}");
            assert!(!err.chars().any(char::is_control), "{remote:?}: {err:?}");
        }
    }
}
