//! Reading `view.toml` for both of its loaders, so a file is used whole or
//! not at all: a value one loader refuses leaves every table at its default,
//! the ones the other loader could read included.

use std::path::{Path, PathBuf};

use view_native::config::{NativeConfigError, ViewConfig};

/// Why a `view.toml` that is there was not used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unused {
    /// The file.
    pub(crate) path: PathBuf,
    /// What went wrong, on one line, with the line and column where there
    /// is one.
    pub(crate) error: String,
    /// Whether the error is in the file's syntax, at a line `error` names.
    pub(crate) syntax: bool,
}

impl Unused {
    /// The notice a session raises for a file it did not use.
    pub(crate) fn notice(&self) -> String {
        let path = self.path.display();
        format!(
            "The config file {path} was not used: {}. Every key in it is at its default \
             this session, and flags and VIEW_ variables still apply. Correct the key the \
             error names in {path}.",
            self.error.trim_end_matches('.')
        )
    }
}

/// The tables `path` holds, or every default and why the file was not used.
/// No path, or no file at it, is every default and no error.
pub(crate) fn load(path: Option<&Path>) -> (ViewConfig, Option<Unused>) {
    let unused = |error: String, syntax: bool| Unused {
        path: path.map(Path::to_path_buf).unwrap_or_default(),
        error,
        syntax,
    };
    let file = match ViewConfig::load(path) {
        Ok(file) => file,
        Err(err) => {
            let syntax = matches!(err, NativeConfigError::ParseFile { .. });
            return (
                ViewConfig::defaults(),
                Some(unused(
                    crate::doctor::facts::config_error_line(&err),
                    syntax,
                )),
            );
        }
    };
    match view_ai::AiConfig::load(path) {
        Ok(_) => (file, None),
        Err(err) => {
            let syntax = matches!(err, view_ai::AiConfigError::ParseFile { .. });
            (
                ViewConfig::defaults(),
                Some(unused(crate::doctor::facts::ai_error_line(&err), syntax)),
            )
        }
    }
}

/// The path `--config` names when nothing is there, which a session refuses
/// to start on and the report marks as a problem. A path view works out for
/// itself may be absent: that is every key at its default.
pub(crate) fn named_and_missing(cli: &crate::Cli) -> Option<&Path> {
    cli.config.as_deref().filter(|path| {
        std::fs::metadata(path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn written(name: &str, text: &str) -> (view_test_support::ScratchDir, PathBuf) {
        let dir = view_test_support::ScratchDir::new(name).unwrap();
        let path = dir.join("view.toml");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn a_value_the_agent_loader_refuses_leaves_every_table_at_its_default() {
        let (_dir, path) = written(
            "config-file-ai-refused",
            "[native]\npicker = false\n[ai]\nagent = \"\"\n",
        );
        let (file, unused) = load(Some(&path));
        assert!(file.native.enabled("picker"), "the file was half used");
        let unused = unused.expect("the file was not used");
        assert!(unused.error.contains("agent"), "{unused:?}");
        assert!(!unused.syntax);
    }

    #[test]
    fn a_value_the_native_loader_refuses_leaves_every_table_at_its_default() {
        let (_dir, path) = written(
            "config-file-native-refused",
            "[native]\npicker = \"no\"\n[ai]\nenabled = false\n",
        );
        let (file, unused) = load(Some(&path));
        assert!(file.native.enabled("picker"));
        let notice = unused.expect("the file was not used").notice();
        assert!(
            notice.starts_with(&format!(
                "The config file {} was not used: ",
                path.display()
            )) && notice.ends_with(&format!(
                "Every key in it is at its default this session, and flags and VIEW_ \
                 variables still apply. Correct the key the error names in {}.",
                path.display()
            )),
            "{notice}"
        );
    }

    #[test]
    fn only_a_config_flag_naming_nothing_is_missing() {
        use clap::Parser;
        let dir = view_test_support::ScratchDir::new("config-file-named").unwrap();
        let absent = dir.join("veiw.toml");
        let cli =
            crate::Cli::parse_from(["view".as_ref(), "--config".as_ref(), absent.as_os_str()]);
        assert_eq!(named_and_missing(&cli), Some(absent.as_path()));
        let there = dir.join("view.toml");
        std::fs::write(&there, "").unwrap();
        let cli = crate::Cli::parse_from(["view".as_ref(), "--config".as_ref(), there.as_os_str()]);
        assert_eq!(named_and_missing(&cli), None);
        assert_eq!(named_and_missing(&crate::Cli::parse_from(["view"])), None);
    }

    #[test]
    fn a_usable_file_is_used_and_an_absent_one_is_every_default() {
        let (dir, path) = written("config-file-used", "[native]\npicker = false\n");
        let (file, unused) = load(Some(&path));
        assert!(!file.native.enabled("picker"));
        assert_eq!(unused, None);
        let (file, unused) = load(Some(&dir.join("absent.toml")));
        assert!(file.native.enabled("picker"));
        assert_eq!(unused, None);
    }
}
