//! The spelling of a resolved path that nvim and a user write.

use std::path::PathBuf;

/// `path` without the `\\?\` or `\\?\UNC\` prefix Windows puts on a path
/// [`std::fs::canonicalize`] resolves, where what follows is a drive or a
/// share and so names the same file without it. nvim names no file with the
/// prefix, so a resolved path that keeps it equals no name nvim reports. On
/// unix the path is its own spelling.
#[must_use]
pub fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(spelled) = path.to_str() {
        if let Some(share) = spelled.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{share}"));
        }
        if let Some(drive) = spelled.strip_prefix(r"\\?\") {
            if drive.as_bytes().get(1) == Some(&b':') {
                return PathBuf::from(drive);
            }
        }
    }
    path
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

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
}
