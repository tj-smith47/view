//! Finding a Chromium-family browser to drive, without starting one.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use view_core::native::open::names_a_path;

/// The program names searched for on `PATH`, in the order the first one
/// found wins.
pub const CHROMIUM_NAMES: [&str; 6] = [
    "chromium",
    "chromium-browser",
    "google-chrome-stable",
    "google-chrome",
    "brave-browser",
    "microsoft-edge-stable",
];

/// The macOS application bundles searched under each injected root, in
/// order. Each bundle's executable carries the bundle's own name.
pub const MACOS_BUNDLES: [&str; 4] = [
    "Chromium",
    "Google Chrome",
    "Brave Browser",
    "Microsoft Edge",
];

/// What a root session is answered with. Chromium refuses to start
/// sandboxed as root, and view never passes `--no-sandbox`.
pub const ROOT_NOTICE: &str = "Chromium will not run sandboxed as root, and view will not \
     turn its sandbox off. Run view as a normal user to open the browser.";

/// Why nothing is searched for on Windows: the pipe transport the browser
/// is driven over is not wired there.
pub const WINDOWS_ABSENT: &str = "The browser tile is not available on Windows yet.";

/// The packaging that confines a found browser, which may keep it from
/// inheriting the pipe pair it is driven over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Confinement {
    /// A snap package (`/snap/bin/…`, or a wrapper that runs one).
    Snap,
    /// A Flatpak export (`…/flatpak/exports/bin/…`).
    Flatpak,
}

impl Confinement {
    /// The packaging's own name: `snap` or `flatpak`.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Snap => "snap",
            Self::Flatpak => "flatpak",
        }
    }
}

/// The answer to "which browser would the tile drive".
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Detection {
    /// A browser to run, at `path`, and the packaging that confines it when
    /// it is a snap or a Flatpak, so the spawn can warn that its debugging
    /// pipes may not survive the confinement.
    Found {
        /// The program to run: a configured path as written, the file a
        /// configured bare name resolved to on `PATH`, or the file the
        /// search found.
        path: PathBuf,
        /// The confinement read from the path, `None` for a plain install.
        confinement: Option<Confinement>,
    },
    /// No browser was found.
    Absent {
        /// What was looked for, in search order: the `PATH` names, then
        /// each bundle executable path under the roots.
        searched: Vec<String>,
        /// Why no search ran at all, or why the configured binary will not
        /// do, `None` when a search ran and found nothing.
        reason: Option<String>,
    },
    /// A browser may exist but will not be run; the text says why and what
    /// to do.
    Refused(&'static str),
}

/// Which browser the tile would drive.
///
/// `configured` is `[browser] binary`, used as written when it is a path to
/// an executable file, a bare name answered with the file it resolves to on
/// `path_var`, and answered
/// [`Detection::Absent`] with a reason naming it when it is not. Otherwise
/// the first
/// of [`CHROMIUM_NAMES`] found as an executable file in an absolute
/// directory of `path_var` wins (relative entries are skipped), then the
/// first [`MACOS_BUNDLES`] executable under each of `roots` in order (the caller
/// passes `/Applications` and `~/Applications` on macOS, nothing
/// elsewhere). `euid_is_root` refuses before anything is searched.
#[must_use]
pub fn detect(
    configured: Option<&Path>,
    path_var: Option<&OsStr>,
    roots: &[&Path],
    euid_is_root: bool,
) -> Detection {
    detect_on(cfg!(windows), configured, path_var, roots, euid_is_root)
}

fn detect_on(
    windows: bool,
    configured: Option<&Path>,
    path_var: Option<&OsStr>,
    roots: &[&Path],
    euid_is_root: bool,
) -> Detection {
    if windows {
        return Detection::Absent {
            searched: Vec::new(),
            reason: Some(WINDOWS_ABSENT.to_owned()),
        };
    }
    if euid_is_root {
        return Detection::Refused(ROOT_NOTICE);
    }
    if let Some(named) = configured {
        let resolved = if names_a_path(named) {
            Some(named.to_path_buf()).filter(|path| is_executable(path))
        } else {
            on_path(named, path_var)
        };
        return match resolved {
            Some(resolved) => Detection::Found {
                confinement: confinement_of(&resolved),
                path: resolved,
            },
            None => Detection::Absent {
                searched: vec![named.display().to_string()],
                reason: Some(format!(
                    "The browser {} named by [browser] binary is no program view can run. \
                     Install chromium, or set [browser] binary to the path of a Chromium-family \
                     browser.",
                    named.display()
                )),
            },
        };
    }
    let bundles = roots.iter().flat_map(|root| {
        MACOS_BUNDLES.iter().map(move |name| {
            root.join(format!("{name}.app"))
                .join("Contents/MacOS")
                .join(name)
        })
    });
    let found = CHROMIUM_NAMES
        .iter()
        .find_map(|name| on_path(Path::new(name), path_var))
        .or_else(|| bundles.clone().find(|exe| is_executable(exe)));
    match found {
        Some(path) => Detection::Found {
            confinement: confinement_of(&path),
            path,
        },
        None => Detection::Absent {
            searched: CHROMIUM_NAMES
                .iter()
                .map(|name| (*name).to_string())
                .chain(bundles.map(|exe| exe.display().to_string()))
                .collect(),
            reason: None,
        },
    }
}

/// The first executable file named `program` in an absolute directory of
/// `path_var`.
fn on_path(program: &Path, path_var: Option<&OsStr>) -> Option<PathBuf> {
    // a relative entry resolves against whatever directory view was started
    // in, so a checkout holding a file named `chromium` would be run
    std::env::split_paths(path_var?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

/// Whether `path` names an existing file the user may execute, following
/// symlinks.
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// The confinement `path` runs under, read from the path itself, from the
/// file a symlink chain ends at, and from the first bytes of a script that
/// execs a snap.
#[must_use]
pub fn confinement_of(path: &Path) -> Option<Confinement> {
    if let Some(found) = confinement_in(path) {
        return Some(found);
    }
    if let Ok(target) = std::fs::canonicalize(path) {
        if target.file_name() == Some(OsStr::new("snap")) {
            return Some(Confinement::Snap);
        }
        if let Some(found) = confinement_in(&target) {
            return Some(found);
        }
    }
    script_head(path).and_then(|head| {
        let head = String::from_utf8_lossy(&head);
        if head.contains("/snap/") {
            Some(Confinement::Snap)
        } else if head.contains("flatpak run") {
            Some(Confinement::Flatpak)
        } else {
            None
        }
    })
}

/// The confinement the spelling of `path` alone shows.
fn confinement_in(path: &Path) -> Option<Confinement> {
    if path.starts_with("/snap") {
        return Some(Confinement::Snap);
    }
    let text = path.to_string_lossy();
    text.contains("/flatpak/exports/bin/")
        .then_some(Confinement::Flatpak)
}

/// The first bytes of `path` when it is a regular file holding a `#!`
/// script; a named pipe or a device is never opened. Distributions ship
/// `chromium-browser` as a script that execs the snap, and its path shows
/// nothing.
fn script_head(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    const HEAD_BYTES: u64 = 4096;
    let mut head = Vec::new();
    crate::picker::preview::open_regular_file(path)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    head.starts_with(b"#!").then_some(head)
}

/// The line a person is shown for `detection`, or `None` when a browser was
/// found with nothing to warn about.
#[must_use]
pub fn notice(detection: &Detection) -> Option<String> {
    match detection {
        Detection::Found {
            confinement: None, ..
        } => None,
        Detection::Found {
            path,
            confinement: Some(kind),
        } => Some(format!(
            "The browser {} is a {} package, whose confinement may keep it from talking to \
             this session. If the browser tile stays blank, set [browser] binary to a Chromium \
             installed outside {}.",
            path.display(),
            kind.word(),
            kind.word(),
        )),
        Detection::Absent {
            reason: Some(reason),
            ..
        } => Some(reason.clone()),
        Detection::Absent {
            searched,
            reason: None,
        } => Some(format!(
            "No Chromium-family browser found (searched {}). Install chromium or set \
             [browser] binary.",
            searched.join(", ")
        )),
        Detection::Refused(why) => Some((*why).to_string()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::ffi::OsString;
    use view_test_support::ScratchDir;

    fn scratch(name: &str) -> ScratchDir {
        ScratchDir::new(&format!("browser-detect-{name}")).expect("a scratch directory")
    }

    /// An empty file at `path` carrying the executable bit the search
    /// requires. Nothing runs it: detection only reads metadata and a
    /// script's head.
    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // a link to this test binary carries the execute bit a file written
        // here would have to be given
        #[cfg(unix)]
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), path).unwrap();
        #[cfg(not(unix))]
        std::fs::write(path, b"").unwrap();
    }

    /// An empty file at `path` with no execute bit.
    #[cfg(unix)]
    fn unrunnable(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_file_without_the_executable_bit_is_passed_over() {
        let dir = scratch("exec-bit");
        let early = dir.join("early");
        let late = dir.join("late");
        unrunnable(&early.join("chromium"));
        touch(&late.join("chromium"));
        let path = path_of(&[&early, &late]);
        assert_eq!(
            detect_on(false, None, Some(&path), &[], false),
            Detection::Found {
                path: late.join("chromium"),
                confinement: None
            }
        );
        let bundle = dir.join("Chromium.app/Contents/MacOS/Chromium");
        unrunnable(&bundle);
        assert!(matches!(
            detect_on(false, None, None, &[&dir], false),
            Detection::Absent { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_relative_path_entry_is_not_searched() {
        let dir = scratch("relative");
        touch(&dir.join("chromium"));
        let cwd = std::env::current_dir().unwrap();
        let relative = pathdiff(&dir, &cwd);
        assert!(relative.is_relative() && cwd.join(&relative).join("chromium").is_file());
        let path = path_of(&[&relative]);
        assert!(
            matches!(
                detect_on(false, None, Some(&path), &[], false),
                Detection::Absent { .. }
            ),
            "{}",
            relative.display()
        );
    }

    /// `to` spelled relative to `from`, both absolute.
    #[cfg(unix)]
    fn pathdiff(to: &Path, from: &Path) -> PathBuf {
        let mut up = PathBuf::new();
        for _ in from.components().skip(1) {
            up.push("..");
        }
        up.join(to.strip_prefix("/").unwrap_or(to))
    }

    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_never_opened() {
        let dir = scratch("fifo");
        let fifo = dir.join("chromium");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let (tx, rx) = std::sync::mpsc::channel();
        let probe = fifo.clone();
        std::thread::spawn(move || tx.send(confinement_of(&probe)));
        assert_eq!(
            rx.recv_timeout(view_test_support::host_deadline(
                std::time::Duration::from_secs(5)
            )),
            Ok(None),
            "reading a named pipe's head waits for a writer"
        );
    }

    fn path_of(dirs: &[&Path]) -> OsString {
        std::env::join_paths(dirs).unwrap()
    }

    #[test]
    fn the_first_chromium_family_name_on_path_wins() {
        let dir = scratch("order");
        let early = dir.join("early");
        let late = dir.join("late");
        touch(&late.join("chromium"));
        touch(&early.join("google-chrome"));
        touch(&early.join("brave-browser"));
        let path = path_of(&[&early, &late]);
        assert_eq!(
            detect_on(false, None, Some(&path), &[], false),
            Detection::Found {
                path: late.join("chromium"),
                confinement: None
            },
            "a name earlier in the list wins over a directory earlier on PATH"
        );
        let only_early = path_of(&[&early]);
        assert_eq!(
            detect_on(false, None, Some(&only_early), &[], false),
            Detection::Found {
                path: early.join("google-chrome"),
                confinement: None
            }
        );
    }

    #[test]
    fn nothing_found_lists_every_name_and_bundle_searched() {
        let dir = scratch("absent");
        let path = path_of(&[&dir]);
        let root = dir.join("Applications");
        let found = detect_on(false, None, Some(&path), &[&root], false);
        let Detection::Absent { searched, reason } = &found else {
            panic!("expected absent, got {found:?}");
        };
        assert_eq!(*reason, None);
        assert_eq!(&searched[..6], &CHROMIUM_NAMES.map(String::from)[..]);
        assert_eq!(searched.len(), 6 + MACOS_BUNDLES.len());
        let line = notice(&found).unwrap();
        assert!(
            line.starts_with("No Chromium-family browser found"),
            "{line}"
        );
        assert!(line.contains("chromium, chromium-browser"), "{line}");
        assert!(
            line.ends_with("Install chromium or set [browser] binary."),
            "{line}"
        );
    }

    #[test]
    fn an_unset_path_still_searches_the_bundles() {
        let dir = scratch("unset");
        let exe = dir.join("Brave Browser.app/Contents/MacOS/Brave Browser");
        touch(&exe);
        assert_eq!(
            detect_on(false, None, None, &[&dir], false),
            Detection::Found {
                path: exe,
                confinement: None
            }
        );
    }

    #[test]
    fn a_configured_binary_is_used_as_named() {
        let dir = scratch("configured");
        touch(&dir.join("bin/my-chrome"));
        touch(&dir.join("opt/odd/my-chrome"));
        let path = path_of(&[&dir.join("bin")]);
        let absolute = dir.join("opt/odd/my-chrome");
        let on_path = dir.join("bin/my-chrome");
        for (named, resolved) in [
            (absolute.as_path(), absolute.as_path()),
            (Path::new("my-chrome"), on_path.as_path()),
        ] {
            assert_eq!(
                detect_on(false, Some(named), Some(&path), &[], false),
                Detection::Found {
                    path: resolved.to_path_buf(),
                    confinement: None
                },
                "a bare name is answered with the file PATH resolved it to: {}",
                named.display()
            );
            assert_eq!(
                notice(&detect_on(false, Some(named), Some(&path), &[], false)),
                None
            );
        }
    }

    /// A confined browser is flagged when named. A Flatpak export is told
    /// by the forward slashes of its path, which only a unix path has.
    #[cfg(unix)]
    #[test]
    fn a_configured_flatpak_export_is_flagged() {
        let dir = scratch("configured-flatpak");
        let flatpak = dir.join("flatpak/exports/bin/org.chromium.Chromium");
        touch(&flatpak);
        assert_eq!(
            detect_on(false, Some(&flatpak), None, &[], false),
            Detection::Found {
                path: flatpak.clone(),
                confinement: Some(Confinement::Flatpak)
            }
        );
    }

    #[test]
    fn a_configured_binary_that_cannot_run_is_absent_naming_it() {
        let dir = scratch("configured-missing");
        let path = path_of(&[&dir]);
        let missing = dir.join("no/such/chrome");
        let folder = dir.join("plain");
        std::fs::create_dir_all(&folder).unwrap();
        let cases = vec![missing.clone(), PathBuf::from("not-on-path-chrome"), folder];
        // an execute bit is a unix permission, so only there can a file
        // exist and still not run
        #[cfg(unix)]
        let cases = {
            let mut cases = cases;
            let unrunnable_file = dir.join("plain/chrome");
            unrunnable(&unrunnable_file);
            cases.push(unrunnable_file);
            cases
        };
        for named in cases {
            let found = detect_on(false, Some(&named), Some(&path), &[], false);
            assert!(
                matches!(
                    &found,
                    Detection::Absent {
                        reason: Some(_),
                        ..
                    }
                ),
                "{}: {found:?}",
                named.display()
            );
            let line = notice(&found).unwrap();
            assert!(line.starts_with("The browser "), "{line}");
            assert!(line.contains(&named.display().to_string()), "{line}");
            assert!(line.contains("[browser] binary"), "{line}");
        }
    }

    #[test]
    fn macos_app_bundles_are_found() {
        let dir = scratch("bundles");
        let system = dir.join("Applications");
        let user = dir.join("home/Applications");
        let edge = system.join("Microsoft Edge.app/Contents/MacOS/Microsoft Edge");
        let chrome = user.join("Google Chrome.app/Contents/MacOS/Google Chrome");
        touch(&edge);
        touch(&chrome);
        let empty = path_of(&[&dir.join("bin")]);
        assert_eq!(
            detect_on(false, None, Some(&empty), &[&system, &user], false),
            Detection::Found {
                path: edge,
                confinement: None
            },
            "every bundle under a root is tried before the next root"
        );
        assert_eq!(
            detect_on(false, None, Some(&empty), &[&user, &system], false),
            Detection::Found {
                path: chrome.clone(),
                confinement: None
            }
        );
        touch(&dir.join("bin/chromium-browser"));
        assert_eq!(
            detect_on(false, None, Some(&empty), &[&user], false),
            Detection::Found {
                path: dir.join("bin/chromium-browser"),
                confinement: None
            },
            "PATH is searched before the bundles"
        );
    }

    #[test]
    fn root_without_sandbox_is_refused() {
        let dir = scratch("root");
        touch(&dir.join("chromium"));
        let path = path_of(&[&dir]);
        for configured in [None, Some(Path::new("/usr/bin/chromium"))] {
            let found = detect_on(false, configured, Some(&path), &[], true);
            assert_eq!(found, Detection::Refused(ROOT_NOTICE), "{configured:?}");
            let line = notice(&found).unwrap();
            assert!(line.contains("will not run sandboxed as root"), "{line}");
            assert!(line.contains("Run view as a normal user"), "{line}");
        }
    }

    #[test]
    fn windows_is_absent_with_its_reason() {
        let dir = scratch("windows");
        touch(&dir.join("chromium"));
        let path = path_of(&[&dir]);
        let found = detect_on(true, Some(Path::new("chrome.exe")), Some(&path), &[], false);
        assert_eq!(
            found,
            Detection::Absent {
                searched: Vec::new(),
                reason: Some(WINDOWS_ABSENT.to_owned())
            }
        );
        assert_eq!(notice(&found).as_deref(), Some(WINDOWS_ABSENT));
    }

    #[test]
    fn snap_and_flatpak_are_flagged_by_path() {
        assert_eq!(
            confinement_of(Path::new("/snap/bin/chromium")),
            Some(Confinement::Snap)
        );
        assert_eq!(
            confinement_of(Path::new(
                "/var/lib/flatpak/exports/bin/org.chromium.Chromium"
            )),
            Some(Confinement::Flatpak)
        );
        assert_eq!(
            confinement_of(Path::new(
                "/home/u/.local/share/flatpak/exports/bin/com.brave.Browser"
            )),
            Some(Confinement::Flatpak)
        );
        let dir = scratch("wrapper");
        let regular = dir.join("regular-browser");
        std::fs::write(&regular, b"\x7fELF plain binary\n").unwrap();
        assert_eq!(confinement_of(&regular), None, "a regular file");

        let wrapper = dir.join("chromium-browser");
        std::fs::write(&wrapper, b"#!/bin/sh\nexec /snap/bin/chromium \"$@\"\n").unwrap();
        assert_eq!(
            confinement_of(&wrapper),
            Some(Confinement::Snap),
            "a wrapper script"
        );
        let plain = dir.join("chromium");
        touch(&plain);
        assert_eq!(confinement_of(&plain), None, "only a script is read");

        let path = path_of(&[&dir]);
        let found = detect_on(false, None, Some(&path), &[], false);
        assert_eq!(
            found,
            Detection::Found {
                path: plain,
                confinement: None
            }
        );
        let snapped = Detection::Found {
            path: wrapper,
            confinement: Some(Confinement::Snap),
        };
        let line = notice(&snapped).unwrap();
        assert!(line.ends_with("outside snap."), "{line}");
        assert!(line.contains("snap package"), "{line}");
        assert!(line.contains("set [browser] binary"), "{line}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_into_snap_is_flagged() {
        let dir = scratch("symlink");
        let snap = dir.join("usr/bin/snap");
        unrunnable(&snap);
        let link = dir.join("chromium");
        std::os::unix::fs::symlink(&snap, &link).unwrap();
        assert_eq!(confinement_of(&link), Some(Confinement::Snap));
    }
}
