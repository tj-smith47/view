//! Splits the command line's file operands between the engine and view.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use view_core::native::open::{classify, OpenConfig, OpenKind};
use view_engine::process::{file_operands, first_file_modifiers};

/// Takes out of `passthrough` every file operand `cfg` sorts as a picture
/// or media, and returns them in the order they were named. The rest stays
/// for the engine, which opens it and replays it on a restart. A remote
/// session's operands name files on the far machine, so `remote` leaves
/// every one in place.
///
/// nvim applies a `+N`, `+` or `+/pattern` to the first file it opens.
/// When that file is one taken here, the modifier is taken with it, so it
/// never lands on the next text file.
pub(crate) fn take_opens(
    passthrough: &mut Vec<OsString>,
    remote: bool,
    cfg: &OpenConfig,
) -> Vec<PathBuf> {
    if remote {
        return Vec::new();
    }
    let operands = file_operands(passthrough);
    let first = operands.first().map(|(index, _)| *index);
    let opens: Vec<usize> = operands
        .into_iter()
        .filter(|(_, arg)| classify(Path::new(arg), cfg) != OpenKind::Text)
        .map(|(index, _)| index)
        .collect();
    let dropped = if first.is_some_and(|first| opens.contains(&first)) {
        first_file_modifiers(passthrough)
    } else {
        Vec::new()
    };
    let mut removed: Vec<usize> = opens.iter().chain(&dropped).copied().collect();
    removed.sort_unstable();
    // from the back, so each index still names the argument it was read at
    let mut taken: Vec<(usize, OsString)> = removed
        .into_iter()
        .rev()
        .map(|index| (index, passthrough.remove(index)))
        .collect();
    taken.reverse();
    taken
        .into_iter()
        .filter(|(index, _)| opens.contains(index))
        .map(|(_, arg)| PathBuf::from(arg))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn both_on() -> OpenConfig {
        OpenConfig {
            image: true,
            media: true,
            ..OpenConfig::default()
        }
    }

    #[test]
    fn pictures_and_media_leave_the_engine_arguments_in_order() {
        let mut passthrough = args(&["-c", "e a.mp4", "a.mp4", "b.md", "-", "--", "c.PNG"]);
        let opens = take_opens(&mut passthrough, false, &both_on());
        assert_eq!(opens, ["a.mp4", "c.PNG"].map(PathBuf::from));
        assert_eq!(passthrough, args(&["-c", "e a.mp4", "b.md", "-", "--"]));
    }

    #[test]
    fn a_line_modifier_leaves_with_the_media_file_it_applied_to() {
        let mut passthrough = args(&["+12", "a.mp4", "b.md"]);
        let opens = take_opens(&mut passthrough, false, &both_on());
        assert_eq!(opens, [PathBuf::from("a.mp4")]);
        assert_eq!(passthrough, args(&["b.md"]));

        let mut passthrough = args(&["+", "-c", "+3", "c.png", "+/main", "b.md"]);
        assert_eq!(
            take_opens(&mut passthrough, false, &both_on()),
            [PathBuf::from("c.png")]
        );
        assert_eq!(passthrough, args(&["-c", "+3", "b.md"]));
    }

    #[test]
    fn a_line_modifier_stays_with_the_text_file_it_applies_to() {
        let mut passthrough = args(&["+12", "b.md", "a.mp4", "+set nu"]);
        let opens = take_opens(&mut passthrough, false, &both_on());
        assert_eq!(opens, [PathBuf::from("a.mp4")]);
        assert_eq!(passthrough, args(&["+12", "b.md", "+set nu"]));
    }

    /// `-u`, `-S` and `-t` read the next token as their own value, so a
    /// value starting with `+` stays with its option.
    #[test]
    fn an_option_value_starting_with_plus_stays_with_its_option() {
        for (option, value) in [("-u", "+x"), ("-S", "+1"), ("-t", "+tag")] {
            let mut passthrough = args(&[option, value, "a.mp4", "b.md"]);
            let opens = take_opens(&mut passthrough, false, &both_on());
            assert_eq!(opens, [PathBuf::from("a.mp4")]);
            assert_eq!(passthrough, args(&[option, value, "b.md"]), "{option}");
        }
    }

    #[test]
    fn nothing_leaves_while_both_classes_are_off() {
        let mut passthrough = args(&["a.mp4", "c.png"]);
        assert!(take_opens(&mut passthrough, false, &OpenConfig::default()).is_empty());
        assert_eq!(passthrough, args(&["a.mp4", "c.png"]));
    }

    #[test]
    fn a_remote_path_is_never_classified() {
        let mut passthrough = args(&["a.mp4", "c.png"]);
        assert!(take_opens(&mut passthrough, true, &both_on()).is_empty());
        assert_eq!(passthrough, args(&["a.mp4", "c.png"]));
    }
}
