//! The spelling of a resolved path that nvim and a user write.

#[cfg(windows)]
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, Prefix};

/// `value` as one word a POSIX shell reads back unchanged: as written when
/// it holds only characters no shell treats specially, and single-quoted
/// otherwise.
#[must_use]
pub fn shell_word(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "=._/@:,+-%".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

/// The characters PowerShell reads as a single quote.
const POWERSHELL_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'];

/// `value` as a PowerShell string: always single-quoted, with every
/// character PowerShell reads as a single quote doubled. This is the
/// spelling of a value PowerShell itself keeps, such as the right side of
/// an assignment, where a bare word would be run as a command.
#[must_use]
pub fn powershell_string(value: &str) -> String {
    let mut word = String::from("'");
    for c in value.chars() {
        if POWERSHELL_QUOTES.contains(&c) {
            word.push(c);
        }
        word.push(c);
    }
    word.push('\'');
    word
}

/// `value` as one argument Windows PowerShell 5.1 hands a native program
/// unchanged: as written when it holds only characters PowerShell treats
/// as plain in an argument, and a [`powershell_string`] otherwise.
///
/// Windows PowerShell 5.1 is the target, the `powershell.exe` every
/// Windows ships. It rebuilds the program's command line from the string
/// and escapes nothing in it, so the string carries the escapes the
/// program's own argument parser reads: `\"` for a double quote, a doubled
/// `\` where a quote follows it, and `""` for the empty word. 5.1 wraps
/// the string in double quotes only where it sees whitespace outside a
/// pair of them. A word whose whitespace all sits inside such a pair, and
/// the word `--%`, which 5.1 would read as its stop-parsing mark, carry
/// their own double quotes, with `""` for a quote inside them.
#[must_use]
pub fn powershell_word(value: &str) -> String {
    // `%` stays out of the plain set, since `--%` stops PowerShell parsing
    // the rest of the line, and `@` opens a splat or an array only at the
    // start of a word. A word led by `-` is split at its first `.`.
    let plain = |c: char| c.is_ascii_alphanumeric() || "._/\\:+=@-".contains(c);
    let split = value.starts_with('-') && value.contains('.');
    if !value.is_empty() && value.chars().all(plain) && !value.starts_with('@') && !split {
        return value.to_owned();
    }
    powershell_string(&native_argument(value))
}

/// `value` as Windows PowerShell 5.1 must hold it for a native program to
/// read `value` as one argument (see [`powershell_word`]).
fn native_argument(value: &str) -> String {
    // 5.1 counts every `"` as opening or closing a pair, escaped or not
    let mut inside = false;
    let (mut spaced, mut wrapped) = (false, false);
    for c in value.chars() {
        inside ^= c == '"';
        spaced |= c.is_whitespace();
        wrapped |= c.is_whitespace() && !inside;
    }
    let own_quotes = value.is_empty() || value == "--%" || (spaced && !wrapped);
    let mut out = String::new();
    let mut slashes = 0;
    for c in value.chars() {
        if c == '"' {
            // the parser halves a run of `\` that a quote follows
            out.extend(std::iter::repeat_n('\\', slashes));
            out.push_str(if own_quotes { "\"\"" } else { "\\\"" });
        } else {
            out.push(c);
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
    }
    if own_quotes || wrapped {
        // the closing quote follows the word's last run of `\`
        out.extend(std::iter::repeat_n('\\', slashes));
    }
    if own_quotes {
        format!("\"{out}\"")
    } else {
        out
    }
}

/// Whether an agent may name `path` in a session rooted at `root`. `path`
/// is absolute and, on Windows, starts with a drive letter (`C:\`,
/// `\\?\C:\`) or with the share `root` is on, and is no device (see
/// [`names_a_device`]). Opening another share reaches another host, and
/// opening a device reaches the device. `\\?\UNC\host\share` and
/// `\\host\share` are one share. Server and share names are compared
/// ignoring ASCII case, as Windows compares them; a name that differs
/// only in non-ASCII case is refused. On unix this is [`Path::is_absolute`].
#[must_use]
pub fn is_on_root_volume(path: &Path, root: &Path) -> bool {
    if !path.is_absolute() || names_a_device(path) {
        return false;
    }
    match prefix(path) {
        None | Some(Prefix::Disk(_) | Prefix::VerbatimDisk(_)) => true,
        Some(path) => match (share(path), prefix(root).and_then(share)) {
            (Some((server, share)), Some((root_server, root_share))) => {
                server.eq_ignore_ascii_case(root_server) && share.eq_ignore_ascii_case(root_share)
            }
            _ => false,
        },
    }
}

/// Whether `path` names a Windows device: a `\\.\` path, a `\\?\` path
/// that is neither a drive (`\\?\C:\`) nor a share (`\\?\UNC\`), a
/// share whose server is `.` or `?` (`\\?\UNC\.\pipe`, and `//?/`, which
/// std reads as a share whose server is `?` and Windows opens as a
/// device), or a path with a component whose stem is a reserved DOS device
/// name (`C:\x\NUL`, `C:\x\COM1.txt`). Never true on unix.
#[must_use]
pub fn names_a_device(path: &Path) -> bool {
    let prefixed = match prefix(path) {
        Some(Prefix::DeviceNS(_) | Prefix::Verbatim(_)) => true,
        Some(prefix) => share(prefix).is_some_and(|(server, _)| server == "." || server == "?"),
        None => false,
    };
    prefixed
        || cfg!(windows)
            && path.components().any(
                |part| matches!(part, Component::Normal(name) if is_reserved_device_name(name)),
            )
}

/// The names Windows opens as a device in any directory, with any
/// extension.
const RESERVED_DEVICE_NAMES: [&str; 32] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "COM0",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT0",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
    "CONIN$",
    "CONOUT$",
];

/// Whether Windows opens a file named `name` as a device: its stem, cut at
/// the first `.` or `:` with trailing spaces trimmed, is one of
/// [`RESERVED_DEVICE_NAMES`] in any ASCII case.
fn is_reserved_device_name(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    let stem = name
        .split(['.', ':'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(stem))
}

/// The server and share of a share prefix in either spelling.
fn share(prefix: Prefix<'_>) -> Option<(&std::ffi::OsStr, &std::ffi::OsStr)> {
    match prefix {
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some((server, share)),
        _ => None,
    }
}

fn prefix(path: &Path) -> Option<Prefix<'_>> {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => Some(prefix.kind()),
        _ => None,
    }
}

/// `path` without the `\\?\` or `\\?\UNC\` prefix Windows puts on a path
/// [`std::fs::canonicalize`] resolves, where what follows is a drive or a
/// share and so names the same file without it, whatever the rest of the
/// path holds. nvim names no file with the prefix, so a resolved path that
/// keeps it equals no name nvim reports. A volume named by its GUID has no
/// other spelling and keeps the prefix. On unix the path is its own
/// spelling.
#[must_use]
pub fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let mut parts = path.components();
        let plain = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::VerbatimDisk(drive) => {
                    Some(OsString::from(format!("{}:", char::from(drive))))
                }
                Prefix::VerbatimUNC(server, share) => {
                    let mut spelled = OsString::from(r"\\");
                    spelled.push(server);
                    spelled.push(r"\");
                    spelled.push(share);
                    Some(spelled)
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(plain) = plain {
            let mut stripped = PathBuf::from(plain);
            stripped.extend(parts);
            return stripped;
        }
    }
    path
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::ffi::OsStr;

    /// A word PowerShell would parse is quoted, and every character it
    /// reads as a single quote is doubled inside the quotes.
    #[test]
    fn a_powershell_word_reads_back_as_one_argument() {
        assert_eq!(powershell_word(r"C:\tools\nvim.exe"), r"C:\tools\nvim.exe");
        assert_eq!(powershell_word("-T"), "-T");
        assert_eq!(powershell_word("ada@mbp"), "ada@mbp");
        assert_eq!(
            powershell_word(r"C:\Program Files\nvim.exe"),
            r"'C:\Program Files\nvim.exe'"
        );
        assert_eq!(powershell_word(r"C:\Users\O'Brien"), r"'C:\Users\O''Brien'");
        assert_eq!(powershell_word("a\u{2019}b"), "'a\u{2019}\u{2019}b'");
        for parsed in ["", "--%", "a;b", "$env:x", "a,b", "@x", "`n", "a b", "(x)"] {
            assert!(powershell_word(parsed).starts_with('\''), "{parsed}");
        }
    }

    /// Each spelling here was pasted into Windows PowerShell 5.1 in front
    /// of a program that prints its arguments, and the program printed the
    /// word on the left as one argument.
    #[test]
    fn a_powershell_word_survives_the_rebuilt_command_line() {
        for (word, spelled) in [
            // a double quote, alone and after a `\`
            (r#"a"b"#, r#"'a\"b'"#),
            (r#"a "b" c"#, r#"'a \"b\" c'"#),
            (r#"a\"b"#, r#"'a\\\"b'"#),
            (r#"a b"c d"#, r#"'a b\"c d'"#),
            (r#"a "" b"#, r#"'a \"\" b'"#),
            // a word PowerShell wraps in quotes ends in `\`
            (r"C:\Program Files\", r"'C:\Program Files\\'"),
            ("x\ty\\", "'x\ty\\\\'"),
            // one it leaves unwrapped keeps its single `\`
            (r"C:\dir;x\", r"'C:\dir;x\'"),
            (r"C:\x\", r"C:\x\"),
            (r"a\ b", r"'a\ b'"),
            // the empty word
            ("", r#"'""'"#),
            // a word led by `-` that holds `.`
            ("-a.b", "'-a.b'"),
            ("-a=b.c", "'-a=b.c'"),
            ("--a.b", "'--a.b'"),
            ("-oServerAliveInterval=5", "-oServerAliveInterval=5"),
            ("-a:b", "-a:b"),
            // whitespace that all sits inside a pair of double quotes
            (r#""a b""#, r#"'"""a b"""'"#),
            (r#"x"y z"#, r#"'"x""y z"'"#),
            (r#"x\"y z\"#, r#"'"x\\""y z\\"'"#),
            (r#""a b" c"#, r#"'\"a b\" c'"#),
            // the stop-parsing mark
            ("--%", r#"'"--%"'"#),
            ("--%x", "'--%x'"),
            ("a%b", "'a%b'"),
        ] {
            assert_eq!(powershell_word(word), spelled, "{word}");
        }
    }

    /// A value PowerShell keeps is quoted whatever it holds.
    #[test]
    fn a_powershell_string_is_always_quoted() {
        assert_eq!(powershell_string("lazyvim"), "'lazyvim'");
        assert_eq!(powershell_string("it's"), "'it''s'");
        assert_eq!(powershell_string(r#"a"b"#), r#"'a"b'"#);
        assert_eq!(powershell_string(""), "''");
    }

    /// A resolved directory is spelled as its own unresolved spelling is, so
    /// the two name the directory alike wherever it has no link or short
    /// name on the way.
    #[test]
    fn a_resolved_path_is_spelled_as_nvim_spells_it() {
        let dir = view_test_support::ScratchDir::resolved("verbatim").unwrap();
        let resolved = without_verbatim_prefix(std::fs::canonicalize(&*dir).unwrap());
        assert_eq!(resolved, dir.path());
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
    }

    /// A drive or share path under the verbatim prefix loses it whatever
    /// its folders hold, a name that is no Unicode included, and a volume
    /// named by its GUID keeps it.
    #[cfg(windows)]
    #[test]
    fn the_verbatim_prefix_goes_from_any_drive_or_share_path() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let unpaired = |spelled: &str| {
            let mut wide: Vec<u16> = OsStr::new(spelled).encode_wide().collect();
            wide.push(0xD800);
            wide.extend(OsStr::new(r"\view.exe").encode_wide());
            PathBuf::from(OsString::from_wide(&wide))
        };
        let stripped = without_verbatim_prefix(unpaired(r"\\?\C:\Tools\a"));
        assert_eq!(stripped, unpaired(r"C:\Tools\a"));
        assert_eq!(
            without_verbatim_prefix(PathBuf::from(r"\\?\UNC\host\share\view\bin")),
            PathBuf::from(r"\\host\share\view\bin")
        );
        assert_eq!(
            without_verbatim_prefix(PathBuf::from(r"\\?\D:\")),
            PathBuf::from(r"D:\")
        );
        let volume = PathBuf::from(r"\\?\Volume{0b5f2d1e-0000-0000-0000-100000000000}\view");
        assert_eq!(without_verbatim_prefix(volume.clone()), volume);
    }

    /// A name is a device when its stem, cut at the first `.` or `:` with
    /// trailing spaces trimmed, is a reserved DOS device name in any ASCII
    /// case. A longer name that starts with one is a file.
    #[test]
    fn a_reserved_device_name_is_read_from_its_stem() {
        for reserved in [
            "COM1",
            "LPT1.txt",
            "aux",
            "CONIN$",
            "conout$",
            "PRN",
            "NUL",
            "nul",
            "con.tar.gz",
            "COM1 .txt",
            "COM1 ",
            "AUX:stream",
            "COM0",
            "LPT9",
            "COM\u{b9}",
            "lpt\u{b3}.log",
            "aux.d",
        ] {
            assert!(
                is_reserved_device_name(OsStr::new(reserved)),
                "{reserved:?}"
            );
        }
        for file in [
            "console.rs",
            "COM10",
            "nul_check.rs",
            "CONIN",
            "COM",
            "LPT",
            "xcon",
            "COM\u{b9}0",
            ".con",
            "",
            " CONX",
        ] {
            assert!(!is_reserved_device_name(OsStr::new(file)), "{file:?}");
        }
    }

    /// On unix a doubled leading slash is an ordinary local path, so only
    /// absoluteness decides whatever the root, and nothing is a device.
    #[cfg(unix)]
    #[test]
    fn a_unix_path_is_on_the_root_volume_whenever_it_is_absolute() {
        for root in ["/view", "//host/share"] {
            for local in ["/view/a.rs", "//host/share/f", "//other/x", "//./pipe/x"] {
                assert!(
                    is_on_root_volume(Path::new(local), Path::new(root)),
                    "{local:?} {root:?}"
                );
            }
            for relative in ["view/a.rs", "./a.rs", ""] {
                assert!(
                    !is_on_root_volume(Path::new(relative), Path::new(root)),
                    "{relative:?}"
                );
            }
        }
        for path in [
            "//./pipe/x",
            "//?/GLOBALROOT/f",
            "/dev/sda",
            "/x/COM1",
            "/x/nul.txt",
        ] {
            assert!(!names_a_device(Path::new(path)), "{path:?}");
        }
    }

    /// A drive-letter path is accepted under any root, a path on the root's
    /// own share is accepted in either spelling and any ASCII case, and
    /// another share, another server or a device is refused.
    #[cfg(windows)]
    #[test]
    fn a_windows_path_is_on_the_root_volume_only_on_a_drive_or_the_roots_share() {
        use view_test_support::{
            WINDOWS_DEVICE_PATHS, WINDOWS_DRIVE_PATHS, WINDOWS_OTHER_SHARE_PATHS,
            WINDOWS_SHARE_PATHS, WINDOWS_SHARE_ROOT,
        };
        for root in [r"C:\view", WINDOWS_SHARE_ROOT, r"\\?\UNC\host\share\proj"] {
            let root = Path::new(root);
            for device in WINDOWS_DEVICE_PATHS {
                for spelled in [device.to_owned(), device.replace('\\', "/")] {
                    assert!(names_a_device(Path::new(&spelled)), "{spelled:?}");
                    assert!(!is_on_root_volume(Path::new(&spelled), root), "{spelled:?}");
                }
            }
            for other in WINDOWS_OTHER_SHARE_PATHS {
                assert!(
                    !is_on_root_volume(Path::new(other), root),
                    "{other:?} {root:?}"
                );
            }
            for drive in WINDOWS_DRIVE_PATHS {
                assert!(
                    is_on_root_volume(Path::new(drive), root),
                    "{drive:?} {root:?}"
                );
            }
            for relative in [r"view\a.rs", r"\view\a.rs", "C:view.rs"] {
                assert!(
                    !is_on_root_volume(Path::new(relative), root),
                    "{relative:?}"
                );
            }
        }
        for share in WINDOWS_SHARE_PATHS {
            assert!(!names_a_device(Path::new(share)), "{share:?}");
            assert!(
                !is_on_root_volume(Path::new(share), Path::new(r"C:\view")),
                "{share:?}"
            );
            for root in [WINDOWS_SHARE_ROOT, r"\\?\UNC\host\share\proj"] {
                assert!(
                    is_on_root_volume(Path::new(share), Path::new(root)),
                    "{share:?} {root:?}"
                );
            }
        }
    }
}
