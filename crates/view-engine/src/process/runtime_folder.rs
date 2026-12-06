//! Whether the bundled editor can read its runtime from the folder view is
//! installed in.
//!
//! nvim builds 'runtimepath' from `$VIMRUNTIME` and expands every entry as a
//! file pattern twice: once when it builds the search path and again on each
//! path it found. An escape survives the first expansion and is gone by the
//! second, so a folder whose name the expansion changes loads none of the
//! runtime. A bare nvim installed in that folder fails the same way.

use std::fmt;
use std::path::{Component, Path, PathBuf};

/// The characters that can make a folder name one nvim expands, as a
/// person reads them in the refusal.
#[cfg(windows)]
const NAMED: &str = "[ ] $ `";
/// The characters that can make a folder name one nvim expands, as a
/// person reads them in the refusal.
#[cfg(not(windows))]
const NAMED: &str = "[ ] { $ * ? `";

/// A runtime folder the editor cannot read, named by the first folder of
/// its path whose name nvim expands.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnusableRuntime {
    /// The folder whose name nvim expands, from the root down.
    pub folder: PathBuf,
    /// The character that starts the expansion.
    pub character: char,
}

impl fmt::Display for UnusableRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // a backtick quoted in backticks reads as three of them
        let character = match self.character {
            '`' => "a backtick".to_owned(),
            other => format!("`{other}`"),
        };
        write!(
            f,
            "view cannot start its editor from {}: the name holds {character}, \
             which the editor expands as part of a file pattern, so it finds \
             none of its own files. Move view to a folder whose path holds \
             none of {NAMED}",
            self.folder.display(),
        )
    }
}

impl std::error::Error for UnusableRuntime {}

/// [`check`] on the runtime a local spawn of `cfg` hands the editor, as the
/// error a spawn returns.
pub(crate) fn refuse_bundled(cfg: &super::EngineConfig) -> std::io::Result<()> {
    match cfg.bundled.as_ref().filter(|_| cfg.remote.is_none()) {
        Some(layout) => check(&layout.runtime)
            .map_err(|refused| std::io::Error::new(std::io::ErrorKind::InvalidInput, refused)),
        None => Ok(()),
    }
}

/// `Ok` when the editor can read a runtime at `runtime`, else the first
/// folder on its path whose name nvim expands.
///
/// A name is expanded where it holds `*` or `?`, a `[` closed by a `]`
/// later in the same name, or a `$` anything follows; on unix also a `{` or
/// a backtick, and on Windows a backtick that opens the name. A `$` that
/// opens a name on Windows is read as written.
///
/// # Errors
///
/// [`UnusableRuntime`] naming the folder and the character.
pub fn check(runtime: &Path) -> Result<(), UnusableRuntime> {
    let mut folder = PathBuf::new();
    for part in runtime.components() {
        folder.push(part.as_os_str());
        if matches!(part, Component::RootDir | Component::CurDir) {
            continue;
        }
        let name = part.as_os_str().to_string_lossy();
        if let Some(character) = expanded_at(&name) {
            return Err(UnusableRuntime { folder, character });
        }
    }
    Ok(())
}

/// The character that makes nvim expand `name`.
fn expanded_at(name: &str) -> Option<char> {
    let chars: Vec<char> = name.chars().collect();
    chars.iter().enumerate().find_map(|(index, &character)| {
        let after = &chars[index + 1..];
        let expanded = match character {
            '*' | '?' => true,
            '[' => after.contains(&']'),
            '{' => cfg!(not(windows)),
            '$' => !after.is_empty() && !(cfg!(windows) && index == 0),
            // on Windows the separator before it is read as its escape
            '`' => cfg!(not(windows)) || index == 0,
            _ => false,
        };
        expanded.then_some(character)
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" })
    }

    /// Each name nvim expands is refused, naming the folder that holds it
    /// and nothing below it.
    #[test]
    fn a_folder_whose_name_nvim_expands_is_named() {
        let mut expanded = vec![
            ("Tools [x64]", '['),
            ("a$apps", '$'),
            ("a$b", '$'),
            ("a$-b", '$'),
        ];
        if cfg!(windows) {
            expanded.extend([("`a", '`'), ("`a`b", '`'), ("``", '`')]);
        } else {
            expanded.extend([
                ("$apps", '$'),
                ("a{b}", '{'),
                ("a{b", '{'),
                ("a*b", '*'),
                ("a?b", '?'),
                ("a`b", '`'),
            ]);
        }
        for (name, character) in expanded {
            let named = root().join(name);
            let runtime = named.join("view/libexec/view/share/nvim/runtime");
            assert_eq!(
                check(&runtime),
                Err(UnusableRuntime {
                    folder: named.clone(),
                    character
                }),
                "{}",
                runtime.display()
            );
            let said = check(&runtime).unwrap_err().to_string();
            assert!(said.contains(&named.display().to_string()), "{said}");
            let spelled = match character {
                '`' => "a backtick".to_owned(),
                other => format!("`{other}`"),
            };
            assert!(
                said.contains(&format!("the name holds {spelled}")),
                "{said}"
            );
            assert!(said.contains("Move view"), "{said}");
        }
    }

    /// The names a bare nvim reads its runtime under unharmed pass.
    #[test]
    fn a_folder_the_editor_reads_passes() {
        let mut fine = vec![
            "plain", "a b", "a,b", "a]b", "a'b", "a~b", "a(b)", "a#b", "a[b", "a}b", "a$",
        ];
        if cfg!(windows) {
            fine.extend(["a{b}", "$apps", "$TEMP", "a`b", "a`b`c"]);
        }
        for name in fine {
            let runtime = root().join(name).join("libexec/view/share/nvim/runtime");
            assert_eq!(check(&runtime), Ok(()), "{}", runtime.display());
        }
        let split = root().join("p[q").join("r]s").join("runtime");
        assert_eq!(check(&split), Ok(()), "{}", split.display());
        if cfg!(windows) {
            let paired = root().join("x`").join("y`").join("runtime");
            assert_eq!(check(&paired), Ok(()), "{}", paired.display());
        }
    }

    /// A Windows path still spelled under the verbatim prefix, which only a
    /// volume named by its GUID keeps, is refused at the prefix.
    #[cfg(windows)]
    #[test]
    fn a_volume_path_is_refused_at_its_prefix() {
        let runtime = Path::new(
            r"\\?\Volume{0b5f2d1e-0000-0000-0000-100000000000}\view\libexec\view\share\nvim\runtime",
        );
        let refused = check(runtime).unwrap_err();
        assert_eq!(refused.character, '?');
        assert!(
            refused.folder.to_string_lossy().starts_with(r"\\?\Volume{"),
            "{}",
            refused.folder.display()
        );
    }
}
