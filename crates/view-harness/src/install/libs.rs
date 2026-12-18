//! The shared libraries the bundled editor loads, read from what the
//! system's own lister prints, and the ones that come from outside both the
//! bundle and the folders the dynamic loader searches by default.

use std::path::Path;

/// The program that lists the libraries a binary loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lister {
    /// `ldd`, on Linux and the BSDs.
    Ldd,
    /// `otool -L`, on macOS.
    Otool,
}

impl Lister {
    /// The lister of the system this harness was built for. Windows has
    /// none, and its run says so by name.
    pub(super) const HERE: Option<Self> = if cfg!(windows) {
        None
    } else if cfg!(target_os = "macos") {
        Some(Self::Otool)
    } else {
        Some(Self::Ldd)
    };

    /// The program and the words before the binary's path.
    pub(super) fn command(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Ldd => ("ldd", &[]),
            Self::Otool => ("otool", &["-L"]),
        }
    }

    /// The folders the dynamic loader searches without being told to, as
    /// path prefixes. glibc's built-in folders are `/lib` and `/usr/lib`
    /// with their `lib64` and `lib32` twins, and the multiarch folders a
    /// distribution adds sit beneath them. On macOS, `dyld` answers for
    /// `/usr/lib` and `/System/Library` from its shared cache. `/usr/local`
    /// and `/opt` are where a package manager puts its own and are not
    /// among them.
    pub(super) fn system_folders(self) -> &'static [&'static str] {
        match self {
            Self::Ldd => &[
                "/lib/",
                "/lib64/",
                "/lib32/",
                "/usr/lib/",
                "/usr/lib64/",
                "/usr/lib32/",
            ],
            Self::Otool => &["/usr/lib/", "/System/Library/"],
        }
    }
}

/// What the lister's output says about one binary's libraries.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Libraries {
    /// How many libraries the binary loads.
    pub(super) total: usize,
    /// Each library loaded from outside the bundle and the system's
    /// library folders, as `name at path`.
    pub(super) outside: Vec<String>,
    /// Each library the dynamic loader could not find.
    pub(super) missing: Vec<String>,
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether `output` is a loader's list of libraries, each printed with the
/// address it was mapped at, as opposed to whatever else the binary wrote.
pub(super) fn is_listing(output: &str) -> bool {
    output.lines().any(|line| line.contains(" (0x"))
}

/// Reads the output of `lister` run on a binary inside the bundle at
/// `bundle`.
pub(super) fn classify(lister: Lister, output: &str, bundle: &Path) -> Libraries {
    let system = lister.system_folders();
    let elsewhere = |path: &str| {
        !Path::new(path).starts_with(bundle)
            && !system.iter().any(|folder| path.starts_with(folder))
    };
    let mut found = Libraries::default();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() || (lister == Lister::Otool && line.ends_with(':')) {
            continue;
        }
        let before_address =
            |text: &str| -> String { text.split(" (").next().unwrap_or(text).trim().to_owned() };
        let (name, path) = match line.split_once(" => ") {
            Some((name, resolved)) => (name.trim().to_owned(), before_address(resolved)),
            None => {
                let path = before_address(line);
                (file_name(&path).to_owned(), path)
            }
        };
        if path == "not found" {
            found.total += 1;
            found.missing.push(name);
            continue;
        }
        // ldd names the kernel's own vdso without a path, and it is loaded
        // from no file
        if !path.starts_with('/') && !path.starts_with('@') {
            continue;
        }
        // a name dyld resolves against the binary (`@rpath`,
        // `@loader_path`, `@executable_path`) is counted as the bundle's own
        found.total += 1;
        // the loader a binary asks for is named before the arrow, by the
        // path a machine has to hold, and ldd prints the one it ran with
        // after it
        for shown in [name.as_str(), path.as_str()] {
            if shown.starts_with('/') && elsewhere(shown) {
                found
                    .outside
                    .push(format!("{} at {shown}", file_name(&name)));
                break;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    const BUNDLE: &str = "/s/prefix/view-local-x86_64-unknown-linux-gnu";

    /// `ldd` on an nvim staged from a Homebrew prefix on Linux.
    const LDD_HOMEBREW: &str = "\tlinux-vdso.so.1 (0x00007130f42a1000)
\tlibluv.so.1 => /home/linuxbrew/.linuxbrew/lib/libluv.so.1 (0x00007130f4261000)
\t/home/linuxbrew/.linuxbrew/opt/lpeg/lib/liblpeg.so (0x00007130f4250000)
\tlibtree-sitter.so.0.26 => /home/linuxbrew/.linuxbrew/opt/tree-sitter/lib/libtree-sitter.so.0.26 (0x00007130f4218000)
\tlibm.so.6 => /usr/lib/x86_64-linux-gnu/libm.so.6 (0x00007130f39ee000)
\tlibc.so.6 => /usr/lib/x86_64-linux-gnu/libc.so.6 (0x00007130f3600000)
\tlibgcc_s.so.1 => /usr/lib/x86_64-linux-gnu/libgcc_s.so.1 (0x00007130f3988000)
\t/home/linuxbrew/.linuxbrew/lib/ld.so => /lib64/ld-linux-x86-64.so.2 (0x00007130f42a3000)
";

    /// `ldd` on an nvim whose libraries are the system's and its own.
    const LDD_PORTABLE: &str = "\tlinux-vdso.so.1 (0x00007ffd1a5f0000)
\tlibm.so.6 => /lib/x86_64-linux-gnu/libm.so.6 (0x00007f2a8a400000)
\tlibutil.so.1 => /s/prefix/view-local-x86_64-unknown-linux-gnu/libexec/view/lib/libutil.so.1 (0x00007f2a8a3f0000)
\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f2a8a000000)
\t/lib64/ld-linux-x86-64.so.2 (0x00007f2a8a7c0000)
";

    /// `otool -L` on an nvim linked against a Homebrew luajit on macOS.
    const OTOOL_HOMEBREW: &str = "/s/prefix/view/libexec/view/nvim:
\t/opt/homebrew/opt/luajit/lib/libluajit-5.1.2.dylib (compatibility version 2.1.0, current version 2.1.1736781742)
\t@rpath/libintl.8.dylib (compatibility version 13.0.0, current version 13.0.0)
\t/System/Library/Frameworks/CoreServices.framework/Versions/A/CoreServices (compatibility version 1.0.0, current version 1226.0.0)
\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1345.100.2)
";

    /// What the arm64 loader printed for a dynamic arm64 binary run under
    /// qemu-user with `LD_TRACE_LOADED_OBJECTS=1`.
    const TRACED_ARM64: &str = "\tlinux-vdso.so.1 (0x00007530e410a000)
\tlibc.so.6 => /lib/libc.so.6 (0x00007530da630000)
\t/lib/ld-linux-aarch64.so.1 (0x00007530e3100000)
";

    #[test]
    fn a_loaders_trace_is_a_listing_and_a_version_line_is_not() {
        assert!(is_listing(TRACED_ARM64));
        assert!(is_listing(LDD_PORTABLE));
        assert!(!is_listing("NVIM v0.12.0\nBuild type: Release\n"));
        assert!(!is_listing(""));
        let found = classify(Lister::Ldd, TRACED_ARM64, Path::new(BUNDLE));
        assert_eq!((found.total, found.outside.len()), (2, 0));
    }

    #[test]
    fn a_library_under_a_package_managers_prefix_is_outside_with_its_name_and_path() {
        let found = classify(Lister::Ldd, LDD_HOMEBREW, Path::new(BUNDLE));
        assert_eq!(found.total, 7);
        assert_eq!(
            found.outside,
            [
                "libluv.so.1 at /home/linuxbrew/.linuxbrew/lib/libluv.so.1",
                "liblpeg.so at /home/linuxbrew/.linuxbrew/opt/lpeg/lib/liblpeg.so",
                "libtree-sitter.so.0.26 at \
                 /home/linuxbrew/.linuxbrew/opt/tree-sitter/lib/libtree-sitter.so.0.26",
                "ld.so at /home/linuxbrew/.linuxbrew/lib/ld.so",
            ]
        );
        assert!(found.missing.is_empty());
    }

    #[test]
    fn libraries_from_the_bundle_and_the_system_folders_are_inside() {
        let found = classify(Lister::Ldd, LDD_PORTABLE, Path::new(BUNDLE));
        assert_eq!(found.total, 4);
        assert!(found.outside.is_empty(), "{:?}", found.outside);
    }

    #[test]
    fn a_library_the_loader_cannot_find_is_missing() {
        let output = "\tlibluv.so.1 => not found\n\tlibc.so.6 => /lib/libc.so.6 (0x1)\n";
        let found = classify(Lister::Ldd, output, Path::new(BUNDLE));
        assert_eq!(found.missing, ["libluv.so.1"]);
        assert!(found.outside.is_empty());
    }

    #[test]
    fn otool_names_a_homebrew_library_and_keeps_the_system_and_relative_ones() {
        let found = classify(Lister::Otool, OTOOL_HOMEBREW, Path::new("/s/prefix/view"));
        assert_eq!(found.total, 4);
        assert_eq!(
            found.outside,
            ["libluajit-5.1.2.dylib at /opt/homebrew/opt/luajit/lib/libluajit-5.1.2.dylib"]
        );
    }

    #[test]
    fn a_folder_that_only_starts_like_a_system_one_or_the_bundle_is_outside() {
        let output = "\tlibx.so => /usr/lib-extra/libx.so (0x1)\n\
                      \tliby.so => /s/prefix/view-local-x86_64-unknown-linux-gnu-old/liby.so (0x2)\n";
        let found = classify(Lister::Ldd, output, Path::new(BUNDLE));
        assert_eq!(
            found.outside,
            [
                "libx.so at /usr/lib-extra/libx.so",
                "liby.so at /s/prefix/view-local-x86_64-unknown-linux-gnu-old/liby.so",
            ]
        );
    }
}
