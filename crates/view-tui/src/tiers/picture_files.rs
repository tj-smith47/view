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

/// The picture [`QUERY_PICTURE_FILE`] names, removed when this is dropped
/// whether or not the terminal read and deleted it.
#[derive(Debug)]
pub(super) struct PictureFile(std::path::PathBuf);

impl PictureFile {
    /// Where the picture is.
    pub(super) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for PictureFile {
    fn drop(&mut self) {
        // a terminal may delete a file whose name carries the mark, though
        // kitty 0.45 leaves the one a query names, so it may be gone already
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The temporary-file query's picture while its answer may still come,
/// shared by the terminal and the late-reply guard. Whichever learns first
/// that the answer is in, or that the session is over, releases it, and the
/// file is removed then or when the last holder drops.
#[derive(Clone, Debug, Default)]
pub struct OwedPicture(std::sync::Arc<std::sync::Mutex<Option<PictureFile>>>);

impl OwedPicture {
    pub(super) fn new(file: Option<PictureFile>) -> Self {
        #[cfg(unix)]
        if let Some(file) = &file {
            unlink_on_abort(&file.0);
        }
        Self(std::sync::Arc::new(std::sync::Mutex::new(file)))
    }

    /// Removes the picture, for every holder.
    pub fn release(&self) {
        let file = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(file);
    }
}

/// The owed picture as the path `unlink` takes, built ahead for
/// [`unlink_owed_picture`] since a signal handler can allocate nothing.
#[cfg(unix)]
static ABORT_UNLINK: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();

#[cfg(unix)]
fn unlink_on_abort(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt as _;
    if let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) {
        let _ = ABORT_UNLINK.set(path);
    }
}

/// Removes the capability probe's picture from a `SIGABRT` handler, with
/// one `unlink` and nothing else. Removing it once it has gone is harmless,
/// since the name carries this process's id.
#[cfg(unix)]
pub(crate) fn unlink_owed_picture() {
    if let Some(path) = ABORT_UNLINK.get() {
        let _ = rustix::fs::unlink(path.as_c_str());
    }
}

/// Writes the one-pixel picture [`QUERY_PICTURE_FILE`] names into `dir`,
/// under a name of this process's own that carries [`PICTURE_FILE_MARK`],
/// readable by this user alone.
///
/// A file of that name left by an earlier process is removed first and the
/// new one is created exclusively, so a symlink planted under the name is
/// removed itself and never followed.
pub(super) fn write_picture_file(dir: &std::path::Path) -> std::io::Result<PictureFile> {
    use std::io::Write as _;
    let path = dir.join(format!(
        "view-{PICTURE_FILE_MARK}-{}-probe",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path)?;
    let picture = PictureFile(path);
    file.write_all(&PICTURE_FILE_PIXEL)?;
    Ok(picture)
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// The picture is this user's alone, and a symlink planted under its
    /// name is replaced and never written through.
    ///
    /// Disconfirm: `std::fs::write` in place of the exclusive create writes
    /// the pixel into the symlink's target and leaves the mode to the umask.
    #[test]
    fn the_picture_is_private_and_follows_no_symlink() {
        let scratch = view_test_support::ScratchDir::new("picture-file").unwrap();
        let target = scratch.path().join("target");
        std::fs::write(&target, b"kept").unwrap();
        let name = scratch.path().join(format!(
            "view-{PICTURE_FILE_MARK}-{}-probe",
            std::process::id()
        ));
        std::os::unix::fs::symlink(&target, &name).unwrap();
        let picture = write_picture_file(scratch.path()).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");
        let meta = std::fs::symlink_metadata(&name).unwrap();
        assert!(meta.file_type().is_file(), "{meta:?}");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&name).unwrap(), PICTURE_FILE_PIXEL);
        drop(picture);
        assert!(!name.exists());
    }
}
