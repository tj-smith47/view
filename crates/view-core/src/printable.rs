//! The characters that must not reach a terminal, or a report printed to
//! one, as they were written.
//!
//! Every C0 and C1 control can start an escape sequence that moves the
//! cursor, restyles the screen or writes the clipboard. The bidirectional
//! formatting characters are no controls, yet they reverse the reading
//! order of the text around them. The invisible characters (the zero-width
//! space, the word joiner and the invisible operators, the line and
//! paragraph separators, the soft hyphen, the byte-order mark and the
//! language tag) draw nothing, so a name can hide text behind them. Text
//! from another host, a file, a page, an agent or a config passes through
//! [`withheld`] or [`clean`] before it is shown.

/// Whether `c` is withheld from a terminal when it comes from outside view:
/// a C0 or C1 control, one of Unicode's bidirectional formatting
/// characters, or a character that draws nothing.
///
/// The sets are enumerated: they are fixed and small, and a Unicode-tables
/// dependency would be a supply chain of its own for one filter. The marks
/// (`U+061C`, `U+200E`, `U+200F`), the embedding and override controls
/// (`U+202A`-`U+202E`) and the isolates (`U+2066`-`U+2069`) are the
/// complete bidirectional set as of Unicode 16. The invisible set is
/// `U+00AD`, `U+200B`, `U+2028`, `U+2029`, `U+2060`-`U+2064`, `U+FEFF` and
/// `U+E0000`-`U+E001F`. The joiners `U+200C` and `U+200D` and the tag
/// letters `U+E0020`-`U+E007F` are shown: emoji sequences and subdivision
/// flags are built from them, and several scripts need the joiners.
#[must_use]
pub fn withheld(c: char) -> bool {
    if c < '\u{ad}' {
        return c0_or_c1(c);
    }
    withheld_from_grid(c)
        || matches!(c, '\u{ad}' | '\u{2028}' | '\u{2029}' | '\u{feff}')
        || c == '\u{200b}'
        || ('\u{2060}'..='\u{2064}').contains(&c)
        || ('\u{e0000}'..='\u{e001f}').contains(&c)
}

/// Whether `c` is withheld from a cell nvim laid out: a C0 or C1 control,
/// or a bidirectional formatting character.
///
/// The invisible characters [`withheld`] adds stay in nvim's cells, which
/// show what nvim itself would show. Every character below `U+061C` costs
/// one compare before the control test, since this runs once per cell
/// painted.
#[must_use]
pub fn withheld_from_grid(c: char) -> bool {
    if c < '\u{61c}' {
        return c0_or_c1(c);
    }
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}')
        || ('\u{202a}'..='\u{202e}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

fn c0_or_c1(c: char) -> bool {
    c < ' ' || ('\u{7f}'..='\u{9f}').contains(&c)
}

/// `text` with every [`withheld`] character dropped, line breaks included,
/// and a tab written as a space so the words on either side stay apart.
#[must_use]
pub fn clean(text: &str) -> String {
    text.chars().filter_map(shown).collect()
}

/// `text` with every [`withheld`] character dropped from each of its lines,
/// the line breaks between them kept as `\n` and a tab written as a space.
#[must_use]
pub fn clean_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, line) in text.split('\n').enumerate() {
        if at > 0 {
            out.push('\n');
        }
        out.extend(line.chars().filter_map(shown));
    }
    out
}

/// `c` as [`clean`] shows it: `None` for a [`withheld`] character, a space
/// for a tab, and `c` itself otherwise.
#[must_use]
pub fn shown(c: char) -> Option<char> {
    if c == '\t' {
        Some(' ')
    } else if withheld(c) {
        None
    } else {
        Some(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = "a\x1b]52;c;QQ==\x07b\x1b[2;5Hc\u{202e}d\u{9b}e";

    const BIDI: [char; 9] = [
        '\u{61c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}',
        '\u{202b}', '\u{2067}',
    ];

    const INVISIBLE: [char; 11] = [
        '\u{ad}',
        '\u{200b}',
        '\u{2028}',
        '\u{2029}',
        '\u{2060}',
        '\u{2064}',
        '\u{feff}',
        '\u{e0000}',
        '\u{e0001}',
        '\u{e001f}',
        '\u{2062}',
    ];

    #[test]
    fn controls_reorderers_and_invisibles_are_withheld_and_nothing_else() {
        for c in ['\x1b', '\x07', '\t', '\n', '\x7f', '\u{9b}', '\u{9f}']
            .into_iter()
            .chain(BIDI)
            .chain(INVISIBLE)
        {
            assert!(withheld(c), "{c:?}");
        }
        for c in [
            'e',
            ' ',
            '~',
            '\u{a0}',
            '\u{ac}',
            '\u{ae}',
            '\u{2070}',
            '\u{2065}',
            '\u{202f}',
            '\u{200a}',
            '\u{2027}',
            'é',
            '中',
            '\u{e0080}',
            '\u{1f600}',
            '\u{200c}',
            '\u{200d}',
            '\u{e0020}',
            '\u{e0067}',
            '\u{e007f}',
        ] {
            assert!(!withheld(c), "{c:?}");
        }
    }

    #[test]
    fn a_grid_cell_loses_controls_and_reorderers_and_keeps_what_nvim_shows() {
        for c in ['\x1b', '\x07', '\x7f', '\u{9b}'].into_iter().chain(BIDI) {
            assert!(withheld_from_grid(c), "{c:?}");
        }
        for c in INVISIBLE.into_iter().chain(['e', ' ', '\u{a0}', 'é', '中']) {
            assert!(!withheld_from_grid(c), "{c:?}");
        }
    }

    #[test]
    fn clean_drops_every_escape_and_keeps_the_words() {
        assert_eq!(clean(HOSTILE), "a]52;c;QQ==b[2;5Hcde");
        assert_eq!(clean("one\ntwo"), "onetwo");
        assert_eq!(clean("pho\u{200b}to\u{e0001}"), "photo");
    }

    #[test]
    fn an_emoji_sequence_or_a_subdivision_flag_comes_through_whole() {
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let england = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}";
        for text in [family, england] {
            assert_eq!(clean(text), text);
        }
    }

    #[test]
    fn a_tab_keeps_the_words_apart() {
        assert_eq!(clean("one\ttwo"), "one two");
        assert_eq!(clean_lines("one\ttwo\nthree"), "one two\nthree");
    }

    #[test]
    fn clean_lines_keeps_the_breaks_alone() {
        assert_eq!(
            clean_lines(&format!("{HOSTILE}\n\r{HOSTILE}\u{2028}")),
            "a]52;c;QQ==b[2;5Hcde\na]52;c;QQ==b[2;5Hcde"
        );
    }
}
