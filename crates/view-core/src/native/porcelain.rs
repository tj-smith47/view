//! Reading `git status --porcelain=v2` into the entries a tree row
//! decorates.
//!
//! `--porcelain=v2` reports a staged (`X`) and unstaged (`Y`) status
//! character per changed entry. This module shows the change closest to
//! what the editor displays: the unstaged character when it names one,
//! falling back to the staged character otherwise. `A`/`D`/`R`/`C` map onto
//! their like-named [`GitMark`]; `M` and `T` (a type change, e.g. a file
//! becoming a symlink) both read as [`GitMark::Modified`] -- a tree row has
//! no glyph of its own for "type changed", and folding it into "modified"
//! still tells a user the entry needs a look. Type-2
//! (renamed/copied) lines carry the same `XY` shape and reuse the same
//! mapping; type-`u` (unmerged) lines always map to
//! [`GitMark::Conflicted`] regardless of their own `XY`, since porcelain v2
//! reserves that line type for the conflict states themselves.

use super::tree::GitEntry;
use super::views::{GitIcons, GitMark};

/// The entries of `git status --porcelain=v2` output, one per line.
#[must_use]
pub fn parse_porcelain_v2(text: &str) -> Vec<GitEntry> {
    text.lines().filter_map(parse_line).collect()
}

/// The entries of `git status --porcelain=v2 -z` output, whose records end
/// in a NUL and carry their paths unquoted. A rename or copy record is
/// followed by a field holding its source path, which names no entry.
#[must_use]
pub fn parse_porcelain_v2_z(text: &str) -> Vec<GitEntry> {
    let mut out = Vec::new();
    let mut fields = text.split('\0');
    while let Some(field) = fields.next() {
        if field.starts_with("2 ") {
            fields.next();
        }
        out.extend(parse_record(field, true));
    }
    out
}

/// `entries`, whose paths porcelain names from the top of the work tree,
/// named from the folder `git rev-parse --show-prefix` answered `prefix`
/// for. An entry outside that folder, or the folder itself, is left out.
#[must_use]
pub fn from_prefix(entries: Vec<GitEntry>, prefix: &str) -> Vec<GitEntry> {
    let prefix = std::path::Path::new(prefix);
    entries
        .into_iter()
        .filter_map(|mut entry| {
            let path = entry.path.strip_prefix(prefix).ok()?;
            if path.as_os_str().is_empty() {
                return None;
            }
            entry.path = path.to_path_buf();
            Some(entry)
        })
        .collect()
}

fn parse_line(line: &str) -> Option<GitEntry> {
    parse_record(line, false)
}

/// One record, `nul_separated` saying whether it came from the `-z` form,
/// where a rename's source is a field of its own and a tab is part of a
/// name.
fn parse_record(line: &str, nul_separated: bool) -> Option<GitEntry> {
    match line.split(' ').next()? {
        "1" => parse_ordinary(line),
        "2" => parse_rename_or_copy(line, nul_separated),
        "u" => parse_unmerged(line),
        "?" => parse_untracked(line),
        "!" => parse_ignored(line),
        _ => None,
    }
}

/// `1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>` -- 9 space-separated
/// fields, the last of which is the path itself (which may contain spaces,
/// hence `splitn`).
fn parse_ordinary(line: &str) -> Option<GitEntry> {
    let mut parts = line.splitn(9, ' ');
    parts.next()?; // "1"
    let xy = parts.next()?;
    for _ in 0..6 {
        parts.next()?; // sub, mH, mI, mW, hH, hI
    }
    let path = parts.next()?;
    Some(GitEntry::new(path.into(), mark_from_xy(xy)?).with_icons(GitIcons::from_xy(xy)))
}

/// `2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>\t<origPath>` --
/// 10 space-separated fields, the last carrying the current path and the
/// rename/copy source separated by a tab. The `-z` form ends the record at
/// the path and carries the source in the next field.
fn parse_rename_or_copy(line: &str, nul_separated: bool) -> Option<GitEntry> {
    let mut parts = line.splitn(10, ' ');
    parts.next()?; // "2"
    let xy = parts.next()?;
    for _ in 0..7 {
        parts.next()?; // sub, mH, mI, mW, hH, hI, X-score
    }
    let rest = parts.next()?;
    let path = if nul_separated {
        rest
    } else {
        rest.split('\t').next()?
    };
    Some(GitEntry::new(path.into(), mark_from_xy(xy)?).with_icons(GitIcons::from_xy(xy)))
}

/// `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>` -- 11
/// space-separated fields. Always [`GitMark::Conflicted`]: this line type
/// exists precisely for the unmerged states, regardless of its own `XY`.
fn parse_unmerged(line: &str) -> Option<GitEntry> {
    let mut parts = line.splitn(11, ' ');
    parts.next()?; // "u"
    let xy = parts.next()?;
    for _ in 0..8 {
        parts.next()?; // sub, m1, m2, m3, mW, h1, h2, h3
    }
    let path = parts.next()?;
    Some(GitEntry::new(path.into(), GitMark::Conflicted).with_icons(GitIcons::from_xy(xy)))
}

/// `? <path>` -- the path is everything after the first space.
fn parse_untracked(line: &str) -> Option<GitEntry> {
    let mut parts = line.splitn(2, ' ');
    parts.next()?; // "?"
    let path = parts.next()?;
    Some(GitEntry::new(path.into(), GitMark::Untracked).with_icons(GitIcons::from_xy("??")))
}

/// `! <path>`, the shape of `?` with the ignored mark.
fn parse_ignored(line: &str) -> Option<GitEntry> {
    let mut parts = line.splitn(2, ' ');
    parts.next()?; // "!"
    let path = parts.next()?;
    Some(GitEntry::new(path.into(), GitMark::Ignored).with_icons(GitIcons::from_xy("!!")))
}

/// Collapses a two-character `XY` porcelain code to the single character
/// this module maps to a [`GitMark`] -- see the module doc for why the
/// unstaged half wins when both are present.
fn mark_from_xy(xy: &str) -> Option<GitMark> {
    let mut chars = xy.chars();
    let x = chars.next()?;
    let y = chars.next()?;
    let code = if y == '.' { x } else { y };
    match code {
        'A' => Some(GitMark::Added),
        'D' => Some(GitMark::Deleted),
        'R' => Some(GitMark::Renamed),
        'C' => Some(GitMark::Copied),
        'M' | 'T' => Some(GitMark::Modified),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn the_nul_separated_form_reads_names_as_written_and_skips_a_rename_source() {
        let text = "1 .M N... 100644 100644 100644 aaaa aaaa dir with space/na\u{ef}ve.txt\0\
                    2 R. N... 100644 100644 100644 aaaa aaaa R100 c.txt\0b.txt\0\
                    ? \u{65e5}\u{672c}.txt\0";
        let entries: Vec<_> = parse_porcelain_v2_z(text)
            .into_iter()
            .map(|e| (e.path.to_string_lossy().into_owned(), e.mark))
            .collect();
        assert_eq!(
            entries,
            [
                (
                    "dir with space/na\u{ef}ve.txt".to_owned(),
                    GitMark::Modified
                ),
                ("c.txt".to_owned(), GitMark::Renamed),
                ("\u{65e5}\u{672c}.txt".to_owned(), GitMark::Untracked),
            ]
        );
    }

    #[test]
    fn the_nul_separated_form_keeps_a_tab_in_a_rename_target() {
        let text = "2 R. N... 100644 100644 100644 aaaa aaaa R100 a\tb.txt\0old.txt\0";
        let entries = parse_porcelain_v2_z(text);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, std::path::Path::new("a\tb.txt"));
        assert_eq!(entries[0].mark, GitMark::Renamed);
    }

    #[test]
    fn parses_a_rename() {
        let line = "2 R. N... 100644 100644 100644 aaaa bbbb R100 new.txt\told.txt";
        let entry = parse_line(line).expect("rename line parses");
        assert_eq!(entry.path, std::path::Path::new("new.txt"));
        assert_eq!(entry.mark, GitMark::Renamed);
    }

    #[test]
    fn parses_an_unmerged_conflict() {
        let line = "u UU N... 100644 100644 100644 100644 aaaa bbbb cccc conflict.txt";
        let entry = parse_line(line).expect("unmerged line parses");
        assert_eq!(entry.path, std::path::Path::new("conflict.txt"));
        assert_eq!(entry.mark, GitMark::Conflicted);
    }

    #[test]
    fn an_ignored_line_is_marked_and_a_header_line_is_no_decoration() {
        let ignored = parse_line("! ignored.txt").expect("an ignored line parses");
        assert_eq!(ignored.mark, GitMark::Ignored);
        assert_eq!(ignored.icons, GitIcons::from_xy("!!"));
        assert!(parse_line("# branch.oid deadbeef").is_none());
    }

    #[test]
    fn a_status_line_carries_its_staged_and_unstaged_states_apart() {
        use crate::native::views::GitIcon;
        let both = parse_line("1 MM N... 100644 100644 100644 aaaa bbbb both.rs")
            .expect("an ordinary line parses");
        assert_eq!(both.mark, GitMark::Modified);
        assert_eq!(
            both.icons.iter().collect::<Vec<_>>(),
            [GitIcon::Staged, GitIcon::Unstaged]
        );
        let conflict = parse_line("u UU N... 100644 100644 100644 100644 aaaa bbbb cccc c.txt")
            .expect("an unmerged line parses");
        assert_eq!(
            conflict.icons.iter().collect::<Vec<_>>(),
            [GitIcon::Unmerged]
        );
        let new = parse_line("? new.txt").expect("an untracked line parses");
        assert_eq!(new.icons.iter().collect::<Vec<_>>(), [GitIcon::Untracked]);
    }
}
