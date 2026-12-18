//! The browser's profile folder: a new one per run, locked for the run's
//! life and removed when it ends, or the one kept profile; and the sweep
//! that removes what a view that died left behind.

use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions};
use std::hash::BuildHasher as _;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The file in a run's profile folder its view holds locked while it runs.
const LOCK: &str = "view.lock";

/// The name the lock file is made under, locked, and then renamed to
/// [`LOCK`], so the sweep never finds [`LOCK`] unlocked while it is made.
const LOCK_MAKING: &str = "view.lock.new";

/// How old a run folder with no lock file has to be before the sweep takes
/// it for one a view died making, and not one being made now.
const UNLOCKED_AGE: Duration = Duration::from_secs(60);

/// How many new names a run tries before it gives up on its profile.
const NAME_TRIES: usize = 8;

/// The file beside the kept profile that a view holds locked while its
/// browser uses the profile.
const KEPT_LOCK: &str = "profile.lock";

/// How long a run waits for the browser before it to let go of the kept
/// profile. A stopped browser saves it and is ended within the run's close
/// bound, so one held longer is another view's.
const KEPT_WAIT: Duration = Duration::from_secs(3);

/// How long a run waits between two tries of the kept profile's lock.
const KEPT_RETRY: Duration = Duration::from_millis(20);

/// A run's profile folder.
pub(super) struct Profile {
    dir: PathBuf,
    /// The lock the profile is held under for the run.
    lock: File,
    /// Whether it is the kept profile, which outlives the run.
    kept: bool,
}

impl Profile {
    /// The profile a run uses under `root`: the kept `<root>/profile` when
    /// `persistent`, else a new `<root>/run-<random>`, each readable by
    /// this user alone. An error is the reason the tile ends with.
    ///
    /// The kept profile is one browser's at a time. While another holds it
    /// `wait` is called with how long to wait before the next try, and
    /// answers `false` to give up, as it does once the run is stopped.
    pub(super) fn make(
        root: &Path,
        persistent: bool,
        wait: &mut dyn FnMut(Duration) -> bool,
    ) -> Result<Self, String> {
        let failed = |dir: &Path, err: std::io::Error| {
            format!(
                "view: the browser's profile folder {} could not be made: {err}",
                dir.display()
            )
        };
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)
            .map_err(|err| failed(root, err))?;
        if persistent {
            let dir = root.join("profile");
            kept(&dir)?;
            let lock = hold_kept(root, wait).map_err(|err| match err.kind() {
                ErrorKind::WouldBlock => format!(
                    "view: the browser's profile {} is in use by the browser of another view. \
                     Close that view's browser tile, then open this one again",
                    dir.display()
                ),
                _ => failed(&root.join(KEPT_LOCK), err),
            })?;
            return Ok(Self {
                dir,
                lock,
                kept: true,
            });
        }
        let dir = new_dir(root, random_name).map_err(|err| failed(root, err))?;
        match hold_lock(&dir) {
            Ok(lock) => Ok(Self {
                dir,
                lock,
                kept: false,
            }),
            Err(err) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(failed(&dir, err))
            }
        }
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Removes an ephemeral profile, and lets go of the profile's lock
    /// once it is gone.
    pub(super) fn finish(self) {
        if !self.kept {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
        drop(self.lock);
    }
}

/// `--user-data-dir=<dir>`, the path's own bytes kept.
pub(super) fn user_data_dir(dir: &Path) -> OsString {
    let mut arg = OsString::from("--user-data-dir=");
    arg.push(dir);
    arg
}

/// A run folder name no other run has used.
fn random_name() -> String {
    let random = std::collections::hash_map::RandomState::new().hash_one(std::process::id());
    format!("run-{random:016x}")
}

/// Makes a new folder under `root` named by `name`, readable by this user
/// alone, trying another name while one is taken.
pub(super) fn new_dir(root: &Path, mut name: impl FnMut() -> String) -> std::io::Result<PathBuf> {
    let mut taken = std::io::Error::from(ErrorKind::AlreadyExists);
    for _ in 0..NAME_TRIES {
        let dir = root.join(name());
        match DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                private(&dir)?;
                return Ok(dir);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => taken = err,
            Err(err) => return Err(err),
        }
    }
    Err(taken)
}

/// Sets `dir` readable by this user alone, whatever the umask left.
fn private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Makes the kept profile `dir`, or checks the one there is a folder this
/// user owns. An error is the reason the tile ends with.
fn kept(dir: &Path) -> Result<(), String> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let usable = std::fs::symlink_metadata(dir).is_ok_and(|meta| {
                usable_profile(
                    meta.is_dir(),
                    meta.uid(),
                    rustix::process::geteuid().as_raw(),
                )
            });
            if !usable {
                return Err(format!(
                    "view: the browser's profile {} is not a folder you own, so view will not \
                     use it. Move it away to start a new profile",
                    dir.display()
                ));
            }
        }
        Err(err) => {
            return Err(format!(
                "view: the browser's profile folder {} could not be made: {err}",
                dir.display()
            ))
        }
    }
    private(dir).map_err(|err| {
        format!(
            "view: the browser's profile folder {} could not be made private: {err}",
            dir.display()
        )
    })
}

/// Whether a profile found on disk may be used: a folder as
/// `symlink_metadata` reads it, so a link is refused, owned by `me`.
pub(super) fn usable_profile(is_dir: bool, owner: u32, me: u32) -> bool {
    is_dir && owner == me
}

/// Locks the kept profile's lock file under `root` for as long as the
/// answer is held, trying again while another holds it until `wait` gives
/// up or [`KEPT_WAIT`] has passed, which answers `WouldBlock`.
fn hold_kept(root: &Path, wait: &mut dyn FnMut(Duration) -> bool) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join(KEPT_LOCK))?;
    let deadline = std::time::Instant::now() + KEPT_WAIT;
    loop {
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(file),
            Err(rustix::io::Errno::WOULDBLOCK)
                if std::time::Instant::now() < deadline && wait(KEPT_RETRY) => {}
            Err(err) => return Err(err.into()),
        }
    }
}

/// Locks the lock file in `dir` for as long as the answer is held.
fn hold_lock(dir: &Path) -> std::io::Result<File> {
    let making = dir.join(LOCK_MAKING);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&making)?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
    std::fs::rename(&making, dir.join(LOCK))?;
    Ok(file)
}

/// Removes every `run-*` folder under `root` no running view holds: one
/// whose lock file this process can lock at once, or one with no lock file
/// that is past [`UNLOCKED_AGE`]. A link is never followed.
pub(super) fn sweep(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let is_run = entry.file_name().as_encoded_bytes().starts_with(b"run-");
        if is_run && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_if_left(&entry.path());
        }
    }
}

/// Removes the run folder `dir` when no view holds it, holding its lock
/// while it goes.
fn remove_if_left(dir: &Path) {
    let lock = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(LOCK));
    let held = match lock {
        Ok(file) => {
            let free =
                rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive);
            if free.is_err() {
                return;
            }
            Some(file)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let old = std::fs::symlink_metadata(dir)
                .and_then(|meta| meta.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > UNLOCKED_AGE));
            if !old {
                return;
            }
            None
        }
        Err(_) => return,
    };
    let _ = std::fs::remove_dir_all(dir);
    drop(held);
}
