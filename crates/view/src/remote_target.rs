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

/// The [`RemoteSpec`] `cli`'s remote flags describe, for a `target` already
/// split out of `--remote`'s value.
///
/// The destination is not validated here beyond the split: an empty one, or
/// one a client reads as its own option, is refused by `Engine::spawn`
/// before a connection is attempted, and everything else is the client's own
/// to resolve and to report on.
pub(crate) fn remote_spec(
    cli: &crate::Cli,
    engine: &ResolvedEngine,
    target: &RemoteTarget<'_>,
) -> RemoteSpec {
    let mut spec = RemoteSpec::new(target.destination);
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
