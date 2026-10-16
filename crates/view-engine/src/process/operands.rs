//! Reading nvim's command line the way nvim does: which tokens are files,
//! and which are some option's own value.

use std::ffi::{OsStr, OsString};

/// nvim options that take no value of their own, so an ordinary word
/// following one of them is a file name rather than that option's argument.
///
/// The list is deliberately the *short* half of nvim's option set: an
/// argument this build does not recognise is assumed to take a value, which
/// is the reading that withholds [`RECOVERY_ARG`](super::RECOVERY_ARG) (see [`file_operands`]).
const OPTIONS_TAKING_NO_VALUE: [&str; 25] = [
    "--clean",
    "--embed",
    "--headless",
    "--api-info",
    "--version",
    "--help",
    "--noplugin",
    "-v",
    "-h",
    "-n",
    "-N",
    "-R",
    "-d",
    "-b",
    "-m",
    "-M",
    "-Z",
    "-e",
    "-E",
    "-es",
    "-Es",
    "-A",
    "-o",
    "-O",
    "-p",
];

/// The positions in `args` at which nvim reads `-` as a file operand -- the
/// buffer fed from piped stdin -- rather than as some option's own value.
///
/// `-c -` names no such operand: the dash there is the command `-c` carries.
/// A scan for a bare `-` that does not track option arity arms a stdin relay
/// for a session that reads no stdin, and drops a value the engine still
/// needs when the same scan is used to strip the operand back out.
#[must_use]
pub fn stdin_operands(args: &[OsString]) -> Vec<usize> {
    file_operands(args)
        .into_iter()
        .filter(|(_, arg)| *arg == "-")
        .map(|(index, _)| index)
        .collect()
}

/// Every token in `args` nvim opens as a file, paired with its position, an
/// option's own value never mistaken for one.
///
/// Errs towards naming fewer in every case this build cannot read
/// confidently, and each caller's use of the answer is what makes that the
/// safe direction: a missed `-` leaves a stdin relay unarmed for a session
/// that reads no stdin, while a value mistaken for one arms a relay against
/// an argument the engine still needs.
pub fn file_operands(args: &[OsString]) -> Vec<(usize, &OsStr)> {
    let mut operands = Vec::new();
    walk(args, |index, arg, token| {
        if token == Token::Operand {
            operands.push((index, arg));
        }
    });
    operands
}

/// The positions of every `+N`, `+` and `+/pattern` in `args`, which nvim
/// applies to the first file it opens. An option's own value that starts
/// with `+` (`-u +x.lua`, `-S +1`, `-t +tag`) is never one.
#[must_use]
pub fn first_file_modifiers(args: &[OsString]) -> Vec<usize> {
    let mut modifiers = Vec::new();
    walk(args, |index, arg, token| {
        let text = arg.to_string_lossy();
        let positions = text.strip_prefix('+').is_some_and(|rest| {
            rest.is_empty() || rest.starts_with('/') || rest.bytes().all(|b| b.is_ascii_digit())
        });
        if token == Token::Option && positions {
            modifiers.push(index);
        }
    });
    modifiers
}

/// What nvim reads a token of its command line as.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    /// A file it opens.
    Operand,
    /// An option, or a `+` command.
    Option,
}

/// Hands `visit` every token of `args` that is a file or an option, each
/// with its position. An option's own value is skipped, and so is
/// everything after `-l`.
fn walk<'a>(args: &'a [OsString], mut visit: impl FnMut(usize, &'a OsStr, Token)) {
    let mut expect_value = false;
    for (index, arg) in args.iter().enumerate() {
        let text = arg.to_string_lossy();
        // nvim's own rule: only file names after this
        if text == "--" {
            for (offset, arg) in args[index + 1..].iter().enumerate() {
                visit(index + 1 + offset, arg.as_os_str(), Token::Operand);
            }
            return;
        }
        if expect_value {
            expect_value = false;
            continue;
        }
        // `-l <script> [args...]` hands everything that follows to a Lua
        // script, so nothing after it is a file nvim opens
        if text == "-l" {
            return;
        }
        // nvim's `-` is an operand, not an option: it names the buffer fed
        // from piped stdin. Reading it as an option would consume whatever
        // followed it as that option's value, so `cmd | view - notes.md`
        // would lose the real file too
        if text == "-" || !(text.starts_with('-') || text.starts_with('+')) {
            visit(index, arg.as_os_str(), Token::Operand);
            continue;
        }
        visit(index, arg.as_os_str(), Token::Option);
        expect_value = !takes_no_value(&text);
    }
}

/// Whether `arg` is an option this build knows carries its own value, or
/// none at all.
fn takes_no_value(arg: &str) -> bool {
    OPTIONS_TAKING_NO_VALUE.contains(&arg)
        // `-V[N][file]`, `-o[N]`, `-O[N]`, `-p[N]`: the value, when there is
        // one, is attached rather than separate
        || arg.strip_prefix("-V").is_some_and(|rest| rest.chars().all(char::is_numeric) || !rest.is_empty())
        || ["-o", "-O", "-p"]
            .iter()
            .any(|flag| arg.strip_prefix(flag).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())))
        // `--name=value` carries its value inside the argument
        || (arg.starts_with("--") && arg.contains('='))
        // `+cmd` is a whole command in one argument
        || arg.starts_with('+')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_position_modifier_is_found_before_the_separator_only() {
        let line = args(&["+12", "a.md", "+", "+/main", "+set nu", "--", "+3"]);
        assert_eq!(first_file_modifiers(&line), [0, 2, 3]);
    }

    /// Each of these options reads the next token as its own value, so a
    /// `+` there belongs to the option and stays with it.
    #[test]
    fn an_option_value_that_starts_with_plus_is_no_modifier() {
        for option in ["-u", "-S", "-t", "-i", "-c", "--cmd"] {
            let line = args(&[option, "+1", "a.md"]);
            assert!(
                first_file_modifiers(&line).is_empty(),
                "{option} lost its value"
            );
        }
    }
}
