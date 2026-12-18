//! The shape of every message view shows a person, by where it is read.
//!
//! A notice inside the editor is a sentence: it opens with a capital, ends
//! with a full stop and carries no `view: ` prefix. A line on the shell
//! opens with `view: `, continues in lower case and ends with no full stop.
//! A `view doctor` row's value and hint are short lower-case phrases with no
//! full stop. All three call the engine `the editor`.
//!
//! Each function answers the first rule a text breaks, or `None`. The
//! source walk in `view-oracle/tests/message_voice.rs` grades the literals
//! messages are written in with these functions, and in a debug build the
//! points where a message reaches the screen grade the text they show.

/// What a line printed to the shell opens with.
const SHELL_LEAD: &str = "view: ";

/// A notice inside the editor carries the shell's prefix.
pub const EDITOR_PREFIX: &str = "a notice inside the editor carries `view: `";
/// A notice inside the editor opens with no capital letter.
pub const EDITOR_OPENING: &str = "a notice opens with no capital letter";
/// A notice inside the editor ends with no full stop.
pub const EDITOR_STOP: &str = "a notice ends with no full stop";
/// A shell line opens without the `view: ` prefix.
pub const SHELL_PREFIX: &str = "a shell line has no `view: ` prefix";
/// A shell line continues with a capitalised word.
pub const SHELL_CAPITAL: &str = "a shell line continues with a capital";
/// A shell line ends with a full stop.
pub const SHELL_STOP: &str = "a shell line ends with a full stop";
/// A `view doctor` value or hint opens a sentence with a capital.
pub const DOCTOR_CAPITAL: &str = "a doctor row opens with a capital";
/// A `view doctor` value or hint ends with a full stop.
pub const DOCTOR_STOP: &str = "a doctor row ends with a full stop";
/// A `view doctor` value or hint holds a second sentence.
pub const DOCTOR_SENTENCES: &str = "a doctor row holds two sentences";
/// A message calls the engine by an engine's name.
pub const ENGINE_WORD: &str = "a message names the engine";

/// The first rule `text`, a notice shown inside the editor, breaks.
#[must_use]
pub fn editor(text: &str) -> Option<&'static str> {
    let mut body = text.trim();
    // a banner's last line is its key strip (`<F5> restart   <C-q> quit`),
    // a row of keys and no sentence
    while let Some((prose, last)) = body.rsplit_once('\n') {
        if !last.trim_start().starts_with('<') {
            break;
        }
        body = prose.trim_end();
    }
    if body.starts_with("view:") {
        return Some(EDITOR_PREFIX);
    }
    if !body.chars().next().is_some_and(char::is_uppercase) {
        return Some(EDITOR_OPENING);
    }
    if !body.ends_with(['.', '?']) {
        return Some(EDITOR_STOP);
    }
    names_the_engine(body).then_some(ENGINE_WORD)
}

/// The first rule `line`, printed to the shell, breaks.
#[must_use]
pub fn shell(line: &str) -> Option<&'static str> {
    let Some(rest) = line.strip_prefix(SHELL_LEAD) else {
        return Some(SHELL_PREFIX);
    };
    if capitalised(rest) {
        return Some(SHELL_CAPITAL);
    }
    if rest.trim_end().ends_with('.') {
        return Some(SHELL_STOP);
    }
    names_the_engine(rest).then_some(ENGINE_WORD)
}

/// The first rule `text`, a `view doctor` row's value, hint or a section's
/// note, breaks. The engine's name is left to the caller: the rows about
/// the engine print the program `nvim` and its paths as their values.
#[must_use]
pub fn doctor(text: &str) -> Option<&'static str> {
    let body = text.trim();
    if capitalised(body) && body.split_whitespace().count() >= 3 {
        return Some(DOCTOR_CAPITAL);
    }
    if body.ends_with('.') {
        return Some(DOCTOR_STOP);
    }
    if body
        .match_indices(". ")
        .any(|(at, _)| capitalised(&body[at + 2..]))
    {
        return Some(DOCTOR_SENTENCES);
    }
    None
}

/// `sentences`, a notice written for the editor or the shell, as the one
/// lower-case clause a `view doctor` hint holds: the `view: ` prefix and the
/// final full stop dropped, each later sentence joined on with `; `, and the
/// capital opening each sentence lowered.
#[must_use]
pub fn clause(sentences: &str) -> String {
    let body = sentences.trim();
    let body = body.strip_prefix(SHELL_LEAD).unwrap_or(body);
    let body = body.trim_end_matches('.');
    let mut out = String::with_capacity(body.len());
    for (at, part) in body.split(". ").enumerate() {
        let opens = capitalised(part);
        if at > 0 {
            out.push_str(if opens { "; " } else { ". " });
        }
        let mut chars = part.chars();
        match chars.next() {
            Some(first) if opens => {
                out.extend(first.to_lowercase());
                out.push_str(chars.as_str());
            }
            _ => out.push_str(part),
        }
    }
    out
}

/// Fails a debug build that shows `text`, a notice inside the editor, in a
/// shape [`editor`] refuses, naming the text and the rule. A release build
/// checks nothing.
#[inline]
pub fn assert_editor(text: &str) {
    debug_assert!(
        editor(text).is_none(),
        "{}: {text:?}",
        editor(text).unwrap_or_default()
    );
}

/// [`assert_editor`] for a line printed to the shell, graded by [`shell`].
#[inline]
pub fn assert_shell(line: &str) {
    debug_assert!(
        shell(line).is_none(),
        "{}: {line:?}",
        shell(line).unwrap_or_default()
    );
}

/// [`assert_editor`] for a `view doctor` value, hint or note, graded by
/// [`doctor`].
#[inline]
pub fn assert_doctor(text: &str) {
    debug_assert!(
        doctor(text).is_none(),
        "{}: {text:?}",
        doctor(text).unwrap_or_default()
    );
}

/// Whether `text` opens with a capital followed by a lower-case letter,
/// the opening of a sentence. An acronym (`ACP`) or a key (`NVIM_APPNAME`)
/// opens with two capitals.
fn capitalised(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(char::is_uppercase) && chars.next().is_some_and(char::is_lowercase)
}

/// Whether `text` calls the engine by an engine's name. A flag
/// (`--nvim-bin`), a table (`[engine]`), text in backticks, a path
/// (`/usr/bin/nvim`) and a plugin's file name (`plugin.nvim`) name something
/// a person types, and text in double quotes is a value the message quotes.
#[must_use]
pub fn names_the_engine(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut ticks = 0;
    let mut bracket = 0_i32;
    let joined_before =
        |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'\\');
    let joined_after = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/');
    for (at, byte) in bytes.iter().enumerate() {
        match byte {
            b'`' | b'"' => ticks += 1,
            b'[' => bracket += 1,
            b']' => bracket -= 1,
            _ => {}
        }
        if ticks % 2 == 1 || bracket > 0 {
            continue;
        }
        for word in ["engine", "Engine", "nvim", "Neovim"] {
            if !text.get(at..).is_some_and(|rest| rest.starts_with(word)) {
                continue;
            }
            let before = at.checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(at + word.len()).copied();
            if !before.is_some_and(joined_before) && !after.is_some_and(joined_after) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_is_a_sentence_with_no_prefix() {
        assert_eq!(editor("The file was saved."), None);
        assert_eq!(editor("Save the file?"), None);
        assert_eq!(
            editor("The editor is busy.\n<F5> restart   <C-q> quit"),
            None
        );
        assert_eq!(
            editor("The editor is busy\n<F5> restart"),
            Some(EDITOR_STOP)
        );
        assert_eq!(editor("view: The file was saved."), Some(EDITOR_PREFIX));
        assert_eq!(editor("the file was saved."), Some(EDITOR_OPENING));
        assert_eq!(editor("/tmp/x was saved."), Some(EDITOR_OPENING));
        assert_eq!(editor("The file was saved"), Some(EDITOR_STOP));
        assert_eq!(editor("The engine stopped."), Some(ENGINE_WORD));
        assert_eq!(editor("Start it with view --nvim-bin."), None);
        assert_eq!(editor("Set [engine] nvim_bin in view.toml."), None);
        assert_eq!(editor("The plugin noice.nvim draws here."), None);
        assert_eq!(editor("It reads /usr/bin/nvim at launch."), None);
    }

    #[test]
    fn a_shell_line_is_prefixed_lower_case_and_unstopped() {
        assert_eq!(shell("view: the file is gone"), None);
        assert_eq!(shell("the file is gone"), Some(SHELL_PREFIX));
        assert_eq!(shell("view: The file is gone"), Some(SHELL_CAPITAL));
        assert_eq!(shell("view: the file is gone."), Some(SHELL_STOP));
        assert_eq!(shell("view: nvim stopped"), Some(ENGINE_WORD));
        assert_eq!(shell("view: ACP said no"), None);
    }

    #[test]
    fn a_doctor_row_is_one_lower_case_phrase() {
        assert_eq!(doctor("not found"), None);
        assert_eq!(doctor("ACP version 1"), None);
        assert_eq!(doctor("WezTerm 20240203"), None);
        assert_eq!(
            doctor("Install libmpv to play videos"),
            Some(DOCTOR_CAPITAL)
        );
        assert_eq!(doctor("not found."), Some(DOCTOR_STOP));
        assert_eq!(
            doctor("videos play full screen. Install libmpv"),
            Some(DOCTOR_SENTENCES)
        );
        assert!(names_the_engine("the engine is gone"));
    }

    #[test]
    fn a_notice_becomes_one_doctor_clause() {
        assert_eq!(
            clause("The key has no effect. Set [ui] panes = \"tiles\"."),
            "the key has no effect; set [ui] panes = \"tiles\""
        );
        assert_eq!(
            clause("view: ACP said no. e.g. this"),
            "ACP said no. e.g. this"
        );
        assert_eq!(doctor(&clause("The file is gone. Write it again.")), None);
    }
}
