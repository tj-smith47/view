//! The temporary-file query's picture: where it is written, and the query
//! that names it.

use super::QUERY_PICTURE_FILE;

/// The text the protocol requires in a temporary file's path before a
/// terminal deletes it.
pub(crate) const PICTURE_FILE_MARK: &str = "tty-graphics-protocol";

/// The one RGB pixel [`QUERY_PICTURE_FILE`]'s file holds.
pub(super) const PICTURE_FILE_PIXEL: [u8; 3] = [0, 0, 0];

/// The system's temporary directory, which the protocol names as one a
/// terminal reads and deletes a temporary file in, or `None` inside an ssh
/// login (`is_set` answers whether a variable is set) and off unix.
pub(super) fn local_picture_dir(is_set: impl Fn(&str) -> bool) -> Option<std::path::PathBuf> {
    let remote = ["SSH_CONNECTION", "SSH_TTY"].into_iter().any(is_set);
    (cfg!(unix) && !remote).then(std::env::temp_dir)
}

/// [`QUERY_PICTURE_FILE`] naming `path`, whole.
pub(super) fn picture_file_query(path: &std::path::Path) -> Vec<u8> {
    let mut query = QUERY_PICTURE_FILE.to_vec();
    crate::terminal::base64_into(path.as_os_str().as_encoded_bytes(), &mut query);
    query.extend_from_slice(b"\x1b\\");
    query
}

/// Writes the one-pixel picture [`QUERY_PICTURE_FILE`] names into `dir`,
/// under a name of this process's own that carries [`PICTURE_FILE_MARK`].
pub(super) fn write_picture_file(dir: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let path = dir.join(format!(
        "view-{PICTURE_FILE_MARK}-{}-probe",
        std::process::id()
    ));
    std::fs::write(&path, PICTURE_FILE_PIXEL)?;
    Ok(path)
}
