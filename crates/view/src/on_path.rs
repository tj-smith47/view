//! Whether a program a session is about to run can be found, before
//! anything is spawned.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Whether a program can be found before anything is spawned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presence {
    /// A file exists at a resolved location.
    Found,
    /// Every location the search covers was checked, and none held it.
    Absent,
    /// The search could not be performed at all, so nothing is claimed.
    Undetermined,
}

/// Whether `program` resolves, searching `path_var` when it is a bare name
/// and checking it directly when it carries any directory component at all.
///
/// `path_ext` is Windows' own list of extensions an unqualified program
/// name may be spelled without; it is absent on every other platform, and
/// passed in rather than read here so the Windows arm is exercisable from
/// any host.
pub(crate) fn resolve_program(
    program: &Path,
    path_var: Option<&OsStr>,
    path_ext: Option<&OsStr>,
) -> Presence {
    if view_core::native::open::names_a_path(program) {
        return if is_file(program) {
            Presence::Found
        } else {
            // a named path that does not exist is still not claimed absent:
            // the spawn's own error names the path and the reason, which is
            // more than this check knows
            Presence::Undetermined
        };
    }
    // an unset PATH is not an empty one: a Unix `exec*p` falls back to a
    // built-in default path when the variable is missing entirely, so a
    // program can still resolve through a search this has no view of
    if path_var.is_none() {
        return Presence::Undetermined;
    }
    match locate(program, path_var, path_ext) {
        Some(_) => Presence::Found,
        None => Presence::Absent,
    }
}

/// The file `program` resolves to by the search [`resolve_program`] makes,
/// or `None` where that search finds none or cannot be made.
pub(crate) fn locate(
    program: &Path,
    path_var: Option<&OsStr>,
    path_ext: Option<&OsStr>,
) -> Option<PathBuf> {
    if view_core::native::open::names_a_path(program) {
        return is_file(program).then(|| program.to_path_buf());
    }
    std::env::split_paths(path_var?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| {
            spellings(program, path_ext)
                .into_iter()
                .map(move |name| dir.join(name))
        })
        .find(|candidate| can_run(candidate, path_ext))
}

/// Whether the search accepts `candidate`: a file, and on Unix one with an
/// execute bit, since `exec*p` passes over a file it may not run. A search
/// made with an extension list is Windows' own, where no such bit exists.
fn can_run(candidate: &Path, path_ext: Option<&OsStr>) -> bool {
    let Ok(meta) = std::fs::metadata(candidate) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    if path_ext.is_none() {
        use std::os::unix::fs::PermissionsExt;
        return meta.permissions().mode() & 0o111 != 0;
    }
    #[cfg(not(unix))]
    let _ = path_ext;
    true
}

/// Every filename `program` may be spelled as in a search directory: the
/// name itself, plus one per `PATHEXT` entry where that list exists.
fn spellings(program: &Path, path_ext: Option<&OsStr>) -> Vec<OsString> {
    let bare = program.as_os_str().to_os_string();
    let Some(path_ext) = path_ext else {
        return vec![bare];
    };
    let mut names = vec![bare];
    for ext in path_ext.to_string_lossy().split(';') {
        let ext = ext.trim();
        if ext.is_empty() {
            continue;
        }
        let mut name = program.as_os_str().to_os_string();
        name.push(ext);
        names.push(name);
    }
    names
}

/// Whether a path names an existing file, following symlinks. Anything that
/// cannot be stat'd is not one.
fn is_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use view_test_support::ScratchDir;

    /// A scratch directory of this test's own, removed when the guard
    /// drops.
    fn scratch(name: &str) -> ScratchDir {
        ScratchDir::new(&format!("on-path-{name}")).expect("a scratch directory for this test")
    }

    /// A file at `path` that a search for a program accepts: on Unix a link
    /// to this test binary, which already carries the execute bit a file
    /// written here would have to be given.
    fn runnable(path: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), path).unwrap();
        #[cfg(not(unix))]
        std::fs::write(path, b"").unwrap();
    }

    #[test]
    fn locate_names_the_file_the_search_finds() {
        let scratch = scratch("locate");
        let empty = scratch.join("empty");
        let holding = scratch.join("holding");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&holding).unwrap();
        runnable(&holding.join("nvim"));
        let path = std::env::join_paths([empty.clone(), holding.clone()]).unwrap();
        let found = holding.join("nvim");
        assert_eq!(
            locate(Path::new("nvim"), Some(&path), None),
            Some(found.clone())
        );
        assert_eq!(locate(&found, None, None), Some(found));
        assert_eq!(locate(&empty.join("nvim"), Some(&path), None), None);
        assert_eq!(locate(Path::new("nvim"), None, None), None);
    }

    /// A search that stops at a file it cannot run names a program the
    /// spawn then passes over, or fails on.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_run_is_passed_over() {
        let scratch = scratch("not-executable");
        let early = scratch.join("early");
        let late = scratch.join("late");
        std::fs::create_dir_all(&early).unwrap();
        std::fs::create_dir_all(&late).unwrap();
        std::fs::write(early.join("ssh"), b"").unwrap();
        runnable(&late.join("ssh"));
        let path = std::env::join_paths([early.clone(), late.clone()]).unwrap();
        assert_eq!(
            locate(Path::new("ssh"), Some(&path), None),
            Some(late.join("ssh"))
        );
        let only_early = std::env::join_paths([early]).unwrap();
        assert_eq!(
            resolve_program(Path::new("ssh"), Some(&only_early), None),
            Presence::Absent
        );
    }

    #[test]
    fn a_program_in_no_path_entry_is_absent() {
        let scratch = scratch("empty-path");
        let path = std::env::join_paths([scratch.to_path_buf()]).unwrap();
        assert_eq!(
            resolve_program(Path::new("ssh"), Some(&path), None),
            Presence::Absent
        );
    }

    #[test]
    fn a_program_in_a_later_path_entry_is_found() {
        let scratch = scratch("later-entry");
        let empty = scratch.join("empty");
        let holding = scratch.join("holding");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&holding).unwrap();
        runnable(&holding.join("ssh"));
        let path = std::env::join_paths([empty, holding]).unwrap();
        assert_eq!(
            resolve_program(Path::new("ssh"), Some(&path), None),
            Presence::Found
        );
    }

    /// The extension list is Windows' own, and the search that ignores it
    /// would report every program on a Windows host as absent.
    #[test]
    fn a_program_spelled_with_a_pathext_extension_is_found() {
        let scratch = scratch("pathext");
        std::fs::write(scratch.join("ssh.EXE"), b"").unwrap();
        let path = std::env::join_paths([scratch.to_path_buf()]).unwrap();
        assert_eq!(
            resolve_program(
                Path::new("ssh"),
                Some(&path),
                Some(OsStr::new(".COM;.EXE;.BAT"))
            ),
            Presence::Found,
            "an ssh.EXE in a PATH entry is the program a Windows host has"
        );
        assert_eq!(
            resolve_program(Path::new("ssh"), Some(&path), None),
            Presence::Absent,
            "without the extension list there is nothing named plain `ssh` \
             to find"
        );
    }

    /// Two cases this check declines to answer, each because a wrong
    /// refusal costs a working program: one named by path (the spawn's own
    /// error names it better) and a PATH that is not set at all (a Unix
    /// exec still falls back to a built-in default path).
    #[test]
    fn an_unsearchable_case_is_undetermined_rather_than_absent() {
        let scratch = scratch("undetermined");
        assert_eq!(
            resolve_program(&scratch.join("nowhere/ssh"), None, None),
            Presence::Undetermined,
            "a program named by path is left to the spawn to report"
        );
        assert_eq!(
            resolve_program(Path::new("ssh"), None, None),
            Presence::Undetermined,
            "an unset PATH is not an empty PATH"
        );
    }

    /// A named path that does exist is found, so a program set by its full
    /// path is never refused.
    #[test]
    fn a_program_named_by_an_existing_path_is_found() {
        let scratch = scratch("named");
        let existing = scratch.join("ssh");
        std::fs::write(&existing, b"").unwrap();
        assert_eq!(resolve_program(&existing, None, None), Presence::Found);
    }
}
