//! The command line of `view doctor`: the word that asks for the report,
//! the flags it takes and refuses, and the run that prints it.

use std::ffi::OsString;
use std::path::Path;

use view_native::config::ResolvedConfig;

use crate::config_file::Unused;

use super::{exit_code, facts, render, rows, Part};

/// The first word that makes `view` print the report.
const WORD: &str = "doctor";

/// Whether `args`, a whole command line, asks for the report: `Some` when
/// the word after the program name is `doctor`, carrying the section a word
/// right after it names. Both words are removed, so the rest parses as an
/// ordinary command line and a flag reads the same before or after the
/// section word. Anywhere else `doctor` is a file name, and `view ./doctor`
/// or `view -- doctor` opens a file of that name.
pub(crate) fn take_word(args: &mut Vec<OsString>) -> Option<Option<Part>> {
    if args.get(1).is_none_or(|arg| arg != WORD) {
        return None;
    }
    args.remove(1);
    let section = args
        .get(1)
        .and_then(|arg| Part::ALL.into_iter().find(|part| arg == part.word()));
    if section.is_some() {
        args.remove(1);
    }
    Some(section)
}

/// The usage line a doctor usage error prints.
fn usage() -> String {
    format!(
        "view doctor [OPTIONS] [{}]",
        Part::ALL.map(Part::word).join("|")
    )
}

/// The command line `view doctor` parses with: view's own, under the
/// doctor's usage line.
fn command() -> clap::Command {
    <crate::Cli as clap::CommandFactory>::command().override_usage(usage())
}

/// `args`, with `doctor` and its section word already taken out, parsed as
/// view's command line, or the usage error it is refused with.
pub(crate) fn parse(args: Vec<OsString>) -> Result<crate::Cli, clap::Error> {
    let matches = command().try_get_matches_from(args)?;
    <crate::Cli as clap::FromArgMatches>::from_arg_matches(&matches)
}

/// A flag `view doctor` refuses, beside the test that finds it on a
/// command line.
type Refused = (&'static str, fn(&crate::Cli) -> bool);

/// The flags that do not combine with `view doctor`: each reaches another
/// session or another report.
const REFUSED: [Refused; 5] = [
    ("--connect", |cli| cli.sessions.connect.is_some()),
    ("--list", |cli| cli.sessions.list.is_some()),
    ("--kill", |cli| cli.sessions.kill.is_some()),
    ("--print-caps", |cli| cli.print_caps),
    ("--print-clipboard", |cli| cli.print_clipboard.is_some()),
];

/// The section `view doctor` reports on: `section`, the word
/// [`take_word`] took, or one word left in `cli`'s passthrough, which is
/// taken out so no editor is handed it. Or the usage error a flag that does
/// not combine with the report, a word that names no section, a second
/// section word, an ssh flag with no host, a `--remote` a session would
/// refuse, or a `--remote` that names a section word is refused with.
pub(crate) fn part(
    cli: &mut crate::Cli,
    section: Option<Part>,
) -> Result<Option<Part>, clap::Error> {
    let usage = |message: String| command().error(clap::error::ErrorKind::InvalidValue, message);
    if let Some((flag, _)) = REFUSED.iter().find(|(_, given)| given(cli)) {
        return Err(usage(format!(
            "view doctor reports on this machine and starts no session, so it takes no {flag}"
        )));
    }
    if cli.remote.is_none() && (cli.ssh_port.is_some() || !cli.ssh_opt.is_empty()) {
        return Err(usage(
            "--ssh-port and --ssh-opt need a host: view doctor --remote HOST".to_owned(),
        ));
    }
    let words = std::mem::take(&mut cli.passthrough);
    // the host is held to what a session holds it to, so a value ssh would
    // read as one of its own options never reaches it
    crate::deny_incoherent_remote(cli).map_err(|err| usage(err.to_string()))?;
    if let Some(word) = cli
        .remote
        .as_deref()
        .filter(|host| Part::ALL.iter().any(|part| part.word() == *host))
    {
        return Err(usage(format!(
            "`--remote {word}` names a section of view doctor where a host goes. The \
             section comes first and the host after --remote: view doctor {word} --remote HOST"
        )));
    }
    let named = |word: &OsString| Part::ALL.into_iter().find(|part| word == part.word());
    match (section, words.as_slice()) {
        (_, []) => Ok(section),
        (None, [word]) if named(word).is_some() => Ok(named(word)),
        (_, [word, ..]) if named(word).is_some() => Err(usage(format!(
            "view doctor takes one section word at most. The sections are {}",
            section_list()
        ))),
        (_, [word, ..]) => Err(usage(format!(
            "`{}` names no section of view doctor. The sections are {}",
            word.to_string_lossy(),
            section_list()
        ))),
    }
}

/// The section words, written as a list.
fn section_list() -> String {
    let words = Part::ALL.map(Part::word);
    match words.split_last() {
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// `view doctor`: parses `args`, the command line with `doctor` and its
/// section word taken out, resolves the config the way a session does,
/// prints the report and answers the status the process exits with. A usage
/// error exits here with status 2.
pub(crate) fn report_on(args: Vec<OsString>, section: Option<Part>) -> i32 {
    let mut cli = parse(args).unwrap_or_else(|err| err.exit());
    let part = part(&mut cli, section).unwrap_or_else(|err| err.exit());
    let config_path = crate::resolve_config_path(&cli);
    let (file, config_error) = crate::load_view_config(config_path.as_deref());
    let resolved = crate::resolve_session_config(&cli, &file);
    run(
        &cli,
        &resolved,
        config_path.as_deref(),
        config_error.as_ref(),
        part,
    )
}

/// Prints the report for `cli`, narrowed to `part` when one is named, and
/// answers the status the process exits with.
fn run(
    cli: &crate::Cli,
    resolved: &ResolvedConfig,
    config_path: Option<&Path>,
    config_error: Option<&Unused>,
    part: Option<Part>,
) -> i32 {
    let facts = facts::standalone(cli, resolved, config_path, config_error, part);
    let report = rows::report(&facts, part);
    print!("{}", render::text(&report));
    exit_code(&report)
}

/// The sections `--print-caps` prints, in its order.
const CAPS_PARTS: [Part; 2] = [Part::Terminal, Part::Config];

/// `view --print-caps`: the report `view doctor terminal` prints followed by
/// the one `view doctor config` prints, from one look at the terminal, and
/// the status the worse of the two exits with.
pub(crate) fn print_caps(
    cli: &crate::Cli,
    resolved: &ResolvedConfig,
    config_path: Option<&Path>,
    config_error: Option<&Unused>,
) -> i32 {
    let facts = facts::standalone(
        cli,
        resolved,
        config_path,
        config_error,
        Some(Part::Terminal),
    );
    let (text, code) = caps_reports(&facts);
    print!("{text}");
    code
}

/// The text and status of [`print_caps`] for `facts`.
fn caps_reports(facts: &facts::Facts) -> (String, i32) {
    CAPS_PARTS
        .map(|part| rows::report(facts, Some(part)))
        .iter()
        .fold((String::new(), 0), |(text, code), report| {
            (text + &render::text(report), code.max(exit_code(report)))
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// `view doctor` followed by `args`, parsed the way a run parses it.
    fn line(args: &[&str]) -> Result<(crate::Cli, Option<Part>), clap::Error> {
        let mut line: Vec<OsString> = ["view", "doctor"]
            .iter()
            .chain(args)
            .map(OsString::from)
            .collect();
        let section = take_word(&mut line).unwrap();
        let mut cli = parse(line)?;
        let part = part(&mut cli, section)?;
        Ok((cli, part))
    }

    #[test]
    fn print_caps_is_the_terminal_report_then_the_config_report() {
        let facts = rows::tests::sample();
        let (text, code) = caps_reports(&facts);
        let terminal = render::text(&rows::report(&facts, Some(Part::Terminal)));
        let config = render::text(&rows::report(&facts, Some(Part::Config)));
        assert_eq!(text, terminal + &config);
        assert_eq!(code, exit_code(&rows::report(&facts, Some(Part::Config))));
    }

    #[test]
    fn remote_and_its_ssh_flags_combine_with_a_section_word() {
        let (cli, part) = line(&[
            "--remote",
            "ada@mbp",
            "--ssh-port",
            "2222",
            "--ssh-opt",
            "ProxyJump=bastion",
            "engine",
        ])
        .unwrap();
        assert_eq!(cli.remote.as_deref(), Some("ada@mbp"));
        assert_eq!(cli.ssh_port, Some(2222));
        assert_eq!(part, Some(Part::Engine));
        let (cli, part) = line(&["remote", "--remote", "mbp"]).unwrap();
        assert_eq!(cli.remote.as_deref(), Some("mbp"));
        assert_eq!(part, Some(Part::Remote));
    }

    #[test]
    fn a_remote_a_session_refuses_is_a_usage_error() {
        for (args, said) in [
            (&["--remote"][..], "a value is required"),
            (&["--remote", ""], "empty destination"),
            (&["--remote=-oProxyCommand=x"], "names no host"),
            (
                &["--remote", "mbp", "--ssh-opt", "BatchMode=no"],
                "cannot take effect",
            ),
            (&["--ssh-port", "22"], "need a host"),
            (&["--ssh-opt", "ProxyJump=x", "engine"], "need a host"),
            (&["--remote", "$(id)"], "names a destination ssh refuses"),
            (
                &["--remote", "mbp;id", "engine"],
                "names a destination ssh refuses",
            ),
        ] {
            let err = line(args).map(|_| ()).unwrap_err();
            assert_eq!(err.exit_code(), 2, "{args:?}");
            assert!(err.to_string().contains(said), "{args:?}: {err}");
        }
    }

    /// A section word where the host goes is the order mistaken, and no
    /// host of that name is asked.
    #[test]
    fn a_section_word_given_as_the_host_is_a_usage_error_naming_the_order() {
        for part in Part::ALL {
            let err = line(&["--remote", part.word()]).map(|_| ()).unwrap_err();
            assert_eq!(err.exit_code(), 2, "{part:?}");
            assert!(
                err.to_string()
                    .contains(&format!("view doctor {} --remote HOST", part.word())),
                "{part:?}: {err}"
            );
        }
        assert!(line(&["engine", "--remote", "engine.lan"]).is_ok());
    }
}
