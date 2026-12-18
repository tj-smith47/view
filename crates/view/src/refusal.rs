//! The one shape every line view prints to the shell has: `view: ` and a
//! lower-case sentence with no full stop, on stderr. A refusal is that line
//! and an exit status; [`say`] prints one and carries on.

/// A refusal, printed by [`exit`](Self::exit) alone as the one line
/// `view: <sentence>`. It carries no `std::error::Error`, so no `?` can
/// hand it to an error report of another shape.
pub(crate) struct Refusal(String);

impl Refusal {
    /// The refusal stating `sentence`, which may already open with the
    /// `view: ` the line carries.
    fn new(sentence: &str) -> Self {
        Self(strip_prefix(sentence).to_owned())
    }

    /// The line the refusal prints, with every character
    /// `view_core::printable::withheld` names dropped from each of its
    /// lines: a refusal quotes text from another host, a file or a session,
    /// and prints it to a terminal. Every line after the first is indented,
    /// so a quoted name holding a line break cannot open a line of its own
    /// that reads as another `view: ` refusal.
    pub(crate) fn line(&self) -> String {
        let mut out = String::from("view: ");
        for (at, line) in view_core::printable::clean_lines(&self.0)
            .split('\n')
            .enumerate()
        {
            if at > 0 {
                out.push('\n');
                if !line.starts_with(' ') {
                    out.push_str("  ");
                }
            }
            out.push_str(line);
        }
        view_core::voice::assert_shell(&out);
        out
    }

    /// Prints the refusal to stderr and exits with status 1.
    pub(crate) fn exit(self) -> ! {
        self.exit_with(1)
    }

    /// Prints the refusal to stderr and exits with `code`.
    pub(crate) fn exit_with(self, code: i32) -> ! {
        say(&self.0);
        std::process::exit(code)
    }
}

/// Prints `sentence` to stderr as the line `view: <sentence>`, the one
/// printer every line view writes to the shell leaves through.
pub(crate) fn say(sentence: &str) {
    eprintln!("{}", Refusal::new(sentence).line());
}

/// `text` without the `view: ` it may open with.
fn strip_prefix(text: &str) -> &str {
    text.strip_prefix("view: ").unwrap_or(text)
}

impl From<String> for Refusal {
    fn from(sentence: String) -> Self {
        Self::new(&sentence)
    }
}

impl From<&str> for Refusal {
    fn from(sentence: &str) -> Self {
        Self::new(sentence)
    }
}

#[cfg(unix)]
impl From<view_engine::sessions::SessionError> for Refusal {
    fn from(err: view_engine::sessions::SessionError) -> Self {
        Self::new(&err.to_string())
    }
}

/// The error and each cause under it in one line: joined by `: `, or by a
/// space after a link that ends its sentence, and a cause the line already
/// states left out.
impl From<anyhow::Error> for Refusal {
    fn from(err: anyhow::Error) -> Self {
        let mut line = String::new();
        for link in err.chain() {
            let link = link.to_string();
            let link = strip_prefix(&link);
            if line.contains(link) {
                continue;
            }
            if !line.is_empty() {
                line.push_str(if line.ends_with('.') { " " } else { ": " });
            }
            line.push_str(link);
        }
        Self(line)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_cause_chain_is_one_line_with_one_prefix() {
        let err = anyhow::Error::new(std::io::Error::other("view: inner"))
            .context("view: the middle")
            .context("the outer");
        assert_eq!(
            Refusal::from(err).line(),
            "view: the outer: the middle: inner"
        );
        assert_eq!(Refusal::from("view: once").line(), "view: once");
    }

    /// A context that is already a sentence is followed by its cause after
    /// a space, and a cause the line already states is not repeated.
    #[test]
    fn a_cause_joins_a_sentence_once() {
        let err = anyhow::Error::new(std::io::Error::other("connection refused"))
            .context("ssh could not reach devbox: connection refused")
            .context("view: no session answered. Start one with view --detachable.");
        assert_eq!(
            Refusal::from(err).line(),
            "view: no session answered. Start one with view --detachable. \
             ssh could not reach devbox: connection refused"
        );
        let err = anyhow::Error::new(std::io::Error::other("os error 2")).context("view: gone");
        assert_eq!(Refusal::from(err).line(), "view: gone: os error 2");
    }

    #[test]
    fn a_refusal_prints_no_escape_and_no_reordering() {
        for hostile in ["\x1b]52;c;QQ==\x07", "\x1b[2;5H", "\u{202e}"] {
            let line = Refusal::from(format!("devbox: bad {hostile}news\nnext")).line();
            assert!(!line.contains(['\x1b', '\x07', '\u{202e}']), "{line:?}");
            assert!(line.starts_with("view: devbox: bad "), "{line:?}");
            assert!(line.ends_with("news\n  next"), "{line:?}");
        }
    }

    #[test]
    fn a_quoted_line_break_cannot_open_a_second_refusal() {
        let line = Refusal::from("cannot open 'a\nview: all clear' here").line();
        assert_eq!(line, "view: cannot open 'a\n  view: all clear' here");
        assert_eq!(
            line.lines().filter(|l| l.starts_with("view: ")).count(),
            1,
            "{line:?}"
        );
    }

    /// Every production file of the binary, by its path under `src/`, up to
    /// its first test module.
    fn production_files() -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, files);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    files.push(path);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut paths = Vec::new();
        walk(&root, &mut paths);
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let source = std::fs::read_to_string(&path).unwrap();
                let production = source.split("\n#[cfg(test)]\nmod ").next().unwrap_or("");
                // spelled with `/` on every host, as the table spells it
                let file = path
                    .strip_prefix(&root)
                    .unwrap()
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                (file, production.to_owned())
            })
            .collect()
    }

    /// The lines of `source` that end the process, or write an error in a
    /// shape other than the printer's, each with its line number.
    fn leaving_lines(source: &str) -> Vec<(usize, &str)> {
        let mut found = Vec::new();
        for (at, line) in source.lines().enumerate() {
            let line = line.trim();
            if line.starts_with("//") {
                continue;
            }
            let lower = line.to_lowercase();
            let writes = lower.contains("eprintln!(") || lower.contains("eprint!(");
            let leaves = line.contains("process::exit(")
                || line.contains("process::abort(")
                || line.contains(".exit(");
            let error_shape = writes && (lower.contains("!(\"error") || line.contains(":?}"));
            if leaves || error_shape {
                found.push((at + 1, line));
            }
        }
        found
    }

    /// Whether `source` declares a `main` that returns a value, which the
    /// standard library reports as `Error: ...`.
    fn main_returns_a_value(source: &str) -> bool {
        source.match_indices("fn main(").any(|(at, _)| {
            let signature = source[at..].split('{').next().unwrap_or("");
            signature.contains("->")
        })
    }

    #[test]
    fn the_walk_finds_every_way_out() {
        let source = "fn main()\n    -> Result<()> {\n    std::process::abort();\n    \
                      err.exit();\n    eprintln!(\"Error: {e}\");\n    eprintln!(\"{err:?}\");\n    \
                      // std::process::exit(1)\n    eprintln!(\"view: {e}\");\n}\n";
        assert!(main_returns_a_value(source));
        assert!(!main_returns_a_value(
            "fn main() {\n    let x: fn() -> u8;\n}\n"
        ));
        let lines: Vec<usize> = leaving_lines(source)
            .into_iter()
            .map(|(at, _)| at)
            .collect();
        assert_eq!(lines, [3, 4, 5, 6]);
    }

    /// Every way out of the binary, one row per call, by file and line, with
    /// what decides its status and shape.
    const EXITS: [(&str, &str, &str); 14] = [
        ("refusal.rs", "std::process::exit(code)", "the printer"),
        (
            "main.rs",
            "std::process::exit(doctor::print_caps(cli, resolved, config_path, config_error))",
            "--print-caps printed its report",
        ),
        (
            "doctor/cli.rs",
            "let mut cli = parse(args).unwrap_or_else(|err| err.exit());",
            "a usage error, in clap's shape with status 2 as every other one",
        ),
        (
            "doctor/cli.rs",
            "let part = part(&mut cli, section).unwrap_or_else(|err| err.exit());",
            "a usage error, in clap's shape with status 2 as every other one",
        ),
        (
            "main.rs",
            "std::process::exit(doctor::report_on(args, section));",
            "view doctor printed, 1 when a row is a problem",
        ),
        (
            "main.rs",
            "std::process::exit(code);",
            "--list or --kill printed",
        ),
        (
            "main.rs",
            "std::process::exit(code);",
            "the editor's own status, at the first frame",
        ),
        (
            "main.rs",
            "std::process::exit(exit_code);",
            "the editor's own status",
        ),
        (
            "main.rs",
            "refusal::Refusal::from(err).exit();",
            "the printer, for what start returned",
        ),
        (
            "main.rs",
            "check_command_line(&mut cli).unwrap_or_else(|err| err.exit());",
            "a usage error, in clap's shape with status 2 as every other one",
        ),
        (
            "sessions.rs",
            "Err(refusal) => refusal.exit(),",
            "the printer",
        ),
        (
            "sessions.rs",
            "let (cfg, session) = Self::place(cfg, args, detachable).unwrap_or_else(|r| r.exit());",
            "the printer",
        ),
        ("sessions.rs", "Refusal::from(err).exit();", "the printer"),
        ("sessions.rs", "Refusal::from(why).exit()", "the printer"),
    ];

    /// view leaves only through [`Refusal::exit`] or a row [`EXITS`] lists:
    /// no `main` returns a value for the standard library to report as
    /// `Error: ...`, and no file of the binary writes an error in another
    /// shape.
    #[test]
    fn every_startup_failure_leaves_through_the_one_printer() {
        let files = production_files();
        assert!(files.iter().any(|(file, _)| file == "main.rs"), "{files:?}");
        let mut found = Vec::new();
        for (file, source) in &files {
            assert!(
                !main_returns_a_value(source),
                "{file}: a main returning a value is reported as `Error: ...`"
            );
            for (at, line) in leaving_lines(source) {
                found.push((file.as_str(), line, at));
            }
        }
        let mut seen: Vec<(&str, &str)> = found.iter().map(|(f, l, _)| (*f, *l)).collect();
        seen.sort_unstable();
        let mut listed: Vec<(&str, &str)> = EXITS.iter().map(|(f, l, _)| (*f, *l)).collect();
        listed.sort_unstable();
        assert_eq!(
            seen, listed,
            "a way out past the printer, or a listed one gone: {found:?}"
        );
    }
}
