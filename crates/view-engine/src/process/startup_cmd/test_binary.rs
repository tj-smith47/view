//! How a running binary is told to be one cargo or rustdoc built as a test.

use std::path::Path;

/// Whether `exe` is a test binary: one cargo built, named with a dash and
/// sixteen hex digits, or a doctest, which rustdoc names `rust_out`. Cargo
/// puts a test binary in `<profile>/deps`, or with its build directory
/// laid out by package in `<profile>/build/<package>/<hash>/out`, where
/// `<hash>` is the one the name ends in, as cargo was seen to lay it out.
/// No view a person installs is named and placed either way.
pub(super) fn is_test_binary(exe: &Path) -> bool {
    let stem = exe.file_stem().and_then(|stem| stem.to_str());
    if stem == Some("rust_out") {
        return true;
    }
    let Some(hash) = stem
        .and_then(|stem| stem.rsplit_once('-'))
        .map(|(_, hash)| hash)
        .filter(|hash| hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
    else {
        return false;
    };
    let mut folders = exe
        .ancestors()
        .skip(1)
        .map(|folder| folder.file_name().and_then(|name| name.to_str()));
    match folders.next().flatten() {
        Some("deps") => true,
        Some("out") => {
            folders
                .next()
                .flatten()
                .is_some_and(|folder| folder.eq_ignore_ascii_case(hash))
                && folders.nth(1).flatten() == Some("build")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::is_test_binary;

    /// Cargo's and rustdoc's names and folders for a test binary, in both
    /// of cargo's build directory layouts, are told from every place a
    /// person's view is installed.
    #[test]
    fn a_test_binary_is_told_by_its_name_and_its_folder() {
        for (exe, test) in [
            (r"C:\src\target\debug\deps\view-0123456789abcdef.exe", true),
            (
                r"C:\src\target\debug\deps\bridge_live-0123456789ABCDEF.exe",
                true,
            ),
            ("/src/target/debug/deps/view_engine-0123456789abcdef", true),
            (
                r"D:\a\view\view\target\debug\build\view-engine\d788444d6c6b23d4\out\view_engine-d788444d6c6b23d4.exe",
                true,
            ),
            (
                "/src/target/debug/build/view-engine/d788444d6c6b23d4/out/view_engine-d788444d6c6b23d4",
                true,
            ),
            ("/tmp/rustdoctestXyZ/rust_out", true),
            (
                r"C:\Users\a\AppData\Local\Temp\rustdoctestXyZ\rust_out.exe",
                true,
            ),
            (r"C:\src\target\debug\view.exe", false),
            (r"C:\tools\deps\view.exe", false),
            (r"C:\tools\deps\view-nightly.exe", false),
            (r"C:\tools\bin\view-0123456789abcdef.exe", false),
            ("/usr/local/bin/view-0123456789abcdef", false),
            ("/opt/view/out/view", false),
            ("/opt/view/out/view-0123456789abcdef", false),
            (
                "/src/target/debug/build/view-engine/0123456789abcdef/out/view_engine-d788444d6c6b23d4",
                false,
            ),
            (
                "/src/target/debug/elsewhere/view-engine/d788444d6c6b23d4/out/view_engine-d788444d6c6b23d4",
                false,
            ),
            (
                "/src/target/debug/build/d788444d6c6b23d4/out/view_engine-d788444d6c6b23d4",
                false,
            ),
        ] {
            assert_eq!(
                is_test_binary(Path::new(&exe.replace('\\', "/"))),
                test,
                "{exe}"
            );
        }
    }

    /// The spellings Windows hands back for the running binary, read with
    /// the separators they come with.
    #[cfg(windows)]
    #[test]
    fn a_test_binary_is_told_under_every_windows_spelling_of_its_path() {
        let tail =
            r"target\debug\build\view-engine\d788444d6c6b23d4\out\view_engine-d788444d6c6b23d4.exe";
        for root in [
            r"D:\a\view\view",
            r"\\?\D:\a\view\view",
            r"\\runner\share\view",
        ] {
            let exe = format!(r"{root}\{tail}");
            assert!(is_test_binary(Path::new(&exe)), "{exe}");
        }
    }
}
