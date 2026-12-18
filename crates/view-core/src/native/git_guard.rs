//! The options that keep a git command view runs in a folder from running a
//! program that folder's own repository config names.
//!
//! Opening a folder is no consent to run its config. `git status`, `git
//! ls-files` and the commands a far search runs start the program
//! `core.fsmonitor` names, and the clean filter or filter process a
//! `filter.<name>` section names for a file whose stat no longer matches
//! the index. Every git command view runs in a user's folder first lists
//! that config with [`READ`], and carries the options [`guard`] builds from
//! the answer, beside [`NO_LAZY_FETCH`] in its environment.

/// The arguments, after `--no-optional-locks`, that list a repository's
/// config with each entry's scope, every scope and entry ended by a NUL.
/// A key pattern would carry characters a Windows batch file reads as
/// commands, and a test stands in for git with one, so the whole config is
/// listed and [`guard`] picks its keys out.
pub const READ: [&str; 6] = [
    "-c",
    "safe.bareRepository=explicit",
    "config",
    "-z",
    "--show-scope",
    "--list",
];

/// The variable every git spawn carries: a status in a partial clone can
/// start a fetch of a missing object, which runs `core.sshCommand`.
pub const NO_LAZY_FETCH: (&str, &str) = ("GIT_NO_LAZY_FETCH", "1");

/// What a git command in one repository carries.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Guard {
    /// The global options, each a `-c` and its `key=value`.
    pub options: Vec<String>,
    /// Whether `core.fsmonitor` asks for git's own file-watching daemon.
    pub daemon: bool,
}

/// The options for a git command in the repository whose answer to
/// [`READ`] is `config`, or `None` when that config names a filter no `-c`
/// option can address.
///
/// - `safe.bareRepository=explicit` always, so a folder shaped like a bare
///   repository is never read as one.
/// - `core.fsmonitor` always, so no later read of the repository's own
///   config decides it, a submodule's included: a global or system value
///   as it stands, `true` for a true value set anywhere else, and `false`
///   for anything else, a program included.
/// - For every filter a local or worktree config defines, an empty clean
///   command, an empty filter process and `required=false`. A filter set in
///   a global or system config is the user's own, Git LFS most often, and
///   is left to run.
///
/// A `-c` option splits its key from its value at the first `=`, so a
/// filter whose name holds one, or a line break, has no option that turns
/// it off.
#[must_use]
pub fn guard(config: &[u8]) -> Option<Guard> {
    let text = String::from_utf8_lossy(config);
    let mut fsmonitor: Option<(&str, Option<&str>)> = None;
    let mut filters: Vec<&str> = Vec::new();
    let mut fields = text.split('\0');
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        let (key, value) = match entry.split_once('\n') {
            Some((key, value)) => (key, Some(value)),
            None => (entry, None),
        };
        if key == "core.fsmonitor" {
            fsmonitor = Some((scope, value));
            continue;
        }
        if !matches!(scope, "local" | "worktree") {
            continue;
        }
        let Some((name, "clean" | "smudge" | "process")) = key
            .strip_prefix("filter.")
            .and_then(|rest| rest.rsplit_once('.'))
        else {
            continue;
        };
        if name.contains(['=', '\n']) {
            return None;
        }
        if !filters.contains(&name) {
            filters.push(name);
        }
    }
    let pinned = match fsmonitor {
        Some(("global" | "system", value)) => value.unwrap_or("true").to_owned(),
        Some((_, value)) if value.is_none_or(is_true) => "true".to_owned(),
        _ => "false".to_owned(),
    };
    let daemon = is_true(&pinned);
    let mut options = vec![
        "-c".to_owned(),
        "safe.bareRepository=explicit".to_owned(),
        "-c".to_owned(),
        format!("core.fsmonitor={pinned}"),
    ];
    for name in filters {
        for setting in ["clean=", "process=", "required=false"] {
            options.push("-c".to_owned());
            options.push(format!("filter.{name}.{setting}"));
        }
    }
    Some(Guard { options, daemon })
}

/// Whether git reads `value` as a true bool: `true`, `yes`, `on` in any
/// case, or a whole number other than zero.
fn is_true(value: &str) -> bool {
    let value = value.trim();
    ["true", "yes", "on"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
        || value.parse::<i64>().is_ok_and(|n| n != 0)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn options(config: &str) -> Vec<String> {
        guard(config.as_bytes()).unwrap().options
    }

    const BARE: [&str; 2] = ["-c", "safe.bareRepository=explicit"];

    #[test]
    fn an_unset_fsmonitor_is_pinned_off() {
        assert_eq!(
            options(""),
            [BARE[0], BARE[1], "-c", "core.fsmonitor=false"]
        );
    }

    #[test]
    fn a_program_the_repository_names_is_pinned_off() {
        for scope in ["local", "worktree", "command"] {
            let config = format!("{scope}\0core.fsmonitor\nsh ./payload.sh\0");
            assert_eq!(options(&config)[3], "core.fsmonitor=false", "{scope}");
        }
    }

    #[test]
    fn a_true_value_set_locally_keeps_the_daemon() {
        for value in ["\ntrue", "\nYes", "\n1", ""] {
            let config = format!("local\0core.fsmonitor{value}\0");
            let guard = guard(config.as_bytes()).unwrap();
            assert_eq!(guard.options[3], "core.fsmonitor=true", "{value:?}");
            assert!(guard.daemon, "{value:?}");
        }
        let off = guard(b"local\0core.fsmonitor\nfalse\0").unwrap();
        assert_eq!(
            (off.options[3].as_str(), off.daemon),
            ("core.fsmonitor=false", false)
        );
    }

    #[test]
    fn a_global_or_system_value_is_passed_as_it_stands() {
        for scope in ["global", "system"] {
            let config = format!("{scope}\0core.fsmonitor\n~/hooks/watchman=1\0");
            assert_eq!(
                options(&config)[3],
                "core.fsmonitor=~/hooks/watchman=1",
                "{scope}"
            );
        }
        assert_eq!(
            options("global\0core.fsmonitor\0")[3],
            "core.fsmonitor=true"
        );
    }

    #[test]
    fn the_last_scope_decides_fsmonitor() {
        let config = "global\0core.fsmonitor\ntrue\0local\0core.fsmonitor\n./x\0";
        assert_eq!(options(config)[3], "core.fsmonitor=false");
        let config = "local\0core.fsmonitor\n./x\0command\0core.fsmonitor\ntrue\0";
        assert_eq!(options(config)[3], "core.fsmonitor=true");
    }

    #[test]
    fn a_local_filter_is_turned_off_and_a_global_one_left() {
        let config = "system\0filter.lfs.clean\ngit-lfs clean -- %f\0\
                      local\0filter.evil.clean\nsh x\0\
                      local\0filter.evil.smudge\nsh y\0\
                      worktree\0filter.Odd.Name.process\nsh z\0";
        assert_eq!(
            options(config)[4..],
            [
                "-c",
                "filter.evil.clean=",
                "-c",
                "filter.evil.process=",
                "-c",
                "filter.evil.required=false",
                "-c",
                "filter.Odd.Name.clean=",
                "-c",
                "filter.Odd.Name.process=",
                "-c",
                "filter.Odd.Name.required=false",
            ]
        );
    }

    #[test]
    fn a_filter_no_option_can_name_refuses_the_command() {
        assert_eq!(guard(b"local\0filter.a=b.clean\nsh x\0"), None);
    }

    #[test]
    fn other_keys_are_read_past() {
        let config = "local\0filter.evil.required\ntrue\0local\0core.editor\nvi\0\
                      command\0safe.barerepository\nexplicit\0local\0filter.clean\nx\0";
        assert_eq!(options(config).len(), 4);
    }

    #[test]
    fn the_read_itself_refuses_a_bare_shaped_folder() {
        assert_eq!(READ[..2], BARE);
    }
}
