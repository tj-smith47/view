//! view-test-support keeps its own copy of the verbatim-prefix rule, since
//! view-core dev-depends on it and it cannot depend back. Both copies give
//! one answer for every kind of path, so a change to one fails here until
//! the other follows.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

/// Paths of every shape the rule tells apart on this platform.
fn paths() -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = [
        r"\\?\C:\Tools\view\bin\view.exe",
        r"\\?\D:\",
        r"\\?\UNC\host\share\view\bin",
        r"\\?\Volume{0b5f2d1e-0000-0000-0000-100000000000}\view",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\view",
        r"\\.\C:\view",
        r"C:\Tools [x64]\view\bin\view.exe",
        r"\\host\share\view",
        "/opt/view/bin/view",
        "relative/view",
        "",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    paths.extend(not_unicode());
    paths
}

/// Paths holding a name that is no Unicode, where the platform has them.
#[cfg(windows)]
fn not_unicode() -> Vec<PathBuf> {
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    [r"\\?\C:\Tools\a", r"\\?\UNC\host\share\a", r"C:\Tools\a"]
        .into_iter()
        .map(|spelled| {
            let mut wide: Vec<u16> = OsStr::new(spelled).encode_wide().collect();
            wide.push(0xD800);
            wide.extend(OsStr::new(r"\view.exe").encode_wide());
            PathBuf::from(OsString::from_wide(&wide))
        })
        .collect()
}

/// Paths holding a name that is no Unicode, where the platform has them.
#[cfg(unix)]
fn not_unicode() -> Vec<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    vec![PathBuf::from(OsStr::from_bytes(b"/opt/a\xff/view"))]
}

#[cfg(not(any(unix, windows)))]
fn not_unicode() -> Vec<PathBuf> {
    Vec::new()
}

#[test]
fn both_copies_of_the_verbatim_prefix_rule_agree() {
    for path in paths() {
        assert_eq!(
            view_core::path::without_verbatim_prefix(path.clone()),
            view_test_support::without_verbatim_prefix(path.clone()),
            "the two copies disagree on {path:?}"
        );
    }
}
