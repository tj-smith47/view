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

/// This user's own folder under `temp` for the pictures a terminal reads
/// from files, made once per process: its name carries
/// [`PICTURE_FILE_MARK`], since a terminal reads only a path that does, and
/// it is readable by this user alone, so no other user can plant a name in
/// it or have its files swept. An error is why it could not be made so, and
/// pictures are then written inline.
#[cfg(unix)]
pub(crate) fn private_picture_dir(temp: &std::path::Path) -> Result<std::path::PathBuf, String> {
    PRIVATE_DIR.get_or_init(|| make_private_dir(temp)).clone()
}

/// The folder [`private_picture_dir`] made, or why it could not, or `None`
/// where nothing has asked for it.
#[cfg(unix)]
pub(crate) fn made_picture_dir() -> Option<Result<std::path::PathBuf, String>> {
    PRIVATE_DIR.get().cloned()
}

#[cfg(unix)]
static PRIVATE_DIR: std::sync::OnceLock<Result<std::path::PathBuf, String>> =
    std::sync::OnceLock::new();

/// Makes or takes `view-<mark>-<uid>` under `temp` for this user alone. A
/// folder of that name is taken only where it is this user's and is no
/// link; its mode is then narrowed to this user's.
#[cfg(unix)]
fn make_private_dir(temp: &std::path::Path) -> Result<std::path::PathBuf, String> {
    use rustix::fs::{Mode, OFlags};
    let uid = rustix::process::geteuid();
    let dir = temp.join(format!("view-{PICTURE_FILE_MARK}-{}", uid.as_raw()));
    let refused = |why: String| {
        format!(
            "Pictures are written inline because {} {why}. \
             Remove it to have the terminal read them from files.",
            dir.display()
        )
    };
    match rustix::fs::mkdir(&dir, Mode::RWXU) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(err) => return Err(refused(format!("could not be made: {err}"))),
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let folder = rustix::fs::open(&dir, flags, Mode::empty())
        .map_err(|err| refused(format!("is no folder of its own: {err}")))?;
    let stat =
        rustix::fs::fstat(&folder).map_err(|err| refused(format!("could not be read: {err}")))?;
    if stat.st_uid != uid.as_raw() {
        return Err(refused("belongs to another user".to_owned()));
    }
    if Mode::from_raw_mode(stat.st_mode).intersects(Mode::RWXG | Mode::RWXO) {
        rustix::fs::fchmod(&folder, Mode::RWXU)
            .map_err(|err| refused(format!("could not be made private: {err}")))?;
    }
    Ok(dir)
}

/// Removes, once per process and on a thread of its own, the picture files
/// in `dir` that a view process no longer running left there, which a crash
/// does. The folder can hold many of them, and no frame waits on the sweep.
#[cfg(unix)]
pub(crate) fn sweep_once(dir: &std::path::Path) {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| {
        let dir = dir.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("view-picture-sweep".into())
            .spawn(move || remove_orphaned_files(&dir));
    });
}

/// Removes the frame and probe files in `dir` whose process is no longer
/// running. A process that still runs, or one this user may not signal,
/// keeps its files.
#[cfg(unix)]
fn remove_orphaned_files(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("view-{PICTURE_FILE_MARK}-");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<i32>().ok())
            .and_then(rustix::process::Pid::from_raw)
        else {
            continue;
        };
        if rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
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

    /// A frame or probe file whose process is gone is removed, and one of a
    /// running process, or of a name view does not write, is kept.
    #[test]
    fn files_left_by_a_process_that_is_gone_are_removed() {
        let scratch = view_test_support::ScratchDir::new("picture-sweep").unwrap();
        let mark = PICTURE_FILE_MARK;
        let gone = scratch.path().join(format!("view-{mark}-{}-7-3", i32::MAX));
        let probe = scratch
            .path()
            .join(format!("view-{mark}-{}-probe", i32::MAX));
        let ours = scratch
            .path()
            .join(format!("view-{mark}-{}-7-3", std::process::id()));
        let other = scratch.path().join(format!("view-{mark}-notapid-7-3"));
        for path in [&gone, &probe, &ours, &other] {
            std::fs::write(path, b"x").unwrap();
        }
        remove_orphaned_files(scratch.path());
        assert!(!gone.exists() && !probe.exists());
        assert!(ours.exists() && other.exists());
    }

    /// The folder is made this user's alone, a looser one of this user's is
    /// narrowed, and a link standing under its name is refused with a reason
    /// that says what to do.
    #[test]
    fn the_picture_folder_is_this_users_alone() {
        let scratch = view_test_support::ScratchDir::new("picture-folder").unwrap();
        let dir = make_private_dir(scratch.path()).unwrap();
        assert!(dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(PICTURE_FILE_MARK)));
        let mode = |path: &std::path::Path| {
            std::fs::symlink_metadata(path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&dir), 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(make_private_dir(scratch.path()).unwrap(), dir);
        assert_eq!(mode(&dir), 0o700);

        let linked = view_test_support::ScratchDir::new("picture-folder-link").unwrap();
        let elsewhere = linked.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o750)).unwrap();
        let name = dir.file_name().unwrap();
        std::os::unix::fs::symlink(&elsewhere, linked.path().join(name)).unwrap();
        let refused = make_private_dir(linked.path()).unwrap_err();
        assert!(
            refused.starts_with("Pictures are written inline because ")
                && refused.ends_with("Remove it to have the terminal read them from files."),
            "{refused}"
        );
        assert_eq!(
            mode(&elsewhere),
            0o750,
            "the folder a link names was changed"
        );
    }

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
