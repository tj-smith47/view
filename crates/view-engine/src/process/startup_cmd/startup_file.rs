//! The file a local spawn's startup chunk is read from on Windows, where
//! the chunk is longer than the whole command line the host accepts: one
//! file per build of view, shared by every editor that build starts.

use std::ffi::OsString;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

use crate::process::EngineConfig;

/// The path of a file holding exactly `body`, written if no such file is
/// there yet.
///
/// The file is named after a hash of `body`, so every editor one build
/// starts reads the same file. It sits in `view\startup` under the
/// directory view keeps its per-user state in (`%XDG_STATE_HOME%`, else
/// `%HOME%\.local\state`, else `%LOCALAPPDATA%`), and in `view-startup`
/// under [`crate::env::isolated_socket_root`] for an editor no person runs.
/// The directory is made open to this user alone, and one that is already
/// there is used only when [`private::ensure`] accepts it. The directories
/// above it are not checked.
///
/// No file is ever removed: a build that has run on this machine leaves
/// its one file behind. A test binary therefore keeps none in the
/// account's own state directory: an editor it starts there is refused,
/// and one it starts with the directory moved by a variable is not.
///
/// # Errors
///
/// An error naming the directory and what the host said, where no state
/// directory is set, the directory cannot be made, it is open to another
/// user, or the file cannot be written; and one naming the directory and
/// the config to build, for a test binary whose config is not isolated
/// and whose state directory is the account's own.
pub(super) fn keep(cfg: &EngineConfig, body: &str) -> io::Result<PathBuf> {
    let dir = if cfg.isolated_sockets {
        crate::env::isolated_socket_root().join("view-startup")
    } else {
        let (root, own) = state_root_with(|name| std::env::var_os(name)).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "view could not keep its startup file: none of \
                 XDG_STATE_HOME, HOME and LOCALAPPDATA is set",
            )
        })?;
        let dir = root.join("view").join("startup");
        if own && std::env::current_exe().is_ok_and(|exe| is_test_binary(&exe)) {
            return Err(io::Error::other(format!(
                "a test started an editor that would keep view's startup \
                 file in {}, this account's own state directory: build its \
                 config with `EngineConfig::isolated()` or \
                 `with_isolated_sockets(true)`, or point XDG_STATE_HOME at \
                 a scratch folder",
                dir.display()
            )));
        }
        dir
    };
    keep_in(&dir, body)
}

/// Whether `exe` is a test binary: one cargo built, named with a dash and
/// sixteen hex digits in a folder named `deps`, or a doctest, which rustdoc
/// names `rust_out`. No view a person installs is named either way.
fn is_test_binary(exe: &Path) -> bool {
    let stem = exe.file_stem().and_then(|stem| stem.to_str());
    let hashed = stem
        .and_then(|stem| stem.rsplit_once('-'))
        .is_some_and(|(_, hash)| {
            hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
    let in_deps = exe.parent().and_then(Path::file_name) == Some("deps".as_ref());
    (hashed && in_deps) || stem == Some("rust_out")
}

/// The directory view's per-user state goes under, by the rule the view
/// binary's own caches follow, read from `var`; and whether it is the
/// account's own, the one no variable moved: `%HOME%` naming the account's
/// profile folder, or `%LOCALAPPDATA%` naming the one inside it. A host
/// that names no profile folder in `USERPROFILE` counts `HOME` and
/// `LOCALAPPDATA` as the account's own.
fn state_root_with(var: impl Fn(&str) -> Option<OsString>) -> Option<(PathBuf, bool)> {
    let set = |name: &str| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let profile = set("USERPROFILE");
    if let Some(dir) = set("XDG_STATE_HOME") {
        return Some((dir, false));
    }
    if let Some(home) = set("HOME") {
        let own = profile.is_none_or(|profile| profile == home);
        return Some((home.join(".local").join("state"), own));
    }
    let dir = set("LOCALAPPDATA")?;
    let own = profile.is_none_or(|profile| profile.join("AppData").join("Local") == dir);
    Some((dir, own))
}

/// [`keep`] in `dir`.
fn keep_in(dir: &Path, body: &str) -> io::Result<PathBuf> {
    write_in(dir, body).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!(
                "view could not keep its startup file in {}: {err}",
                dir.display()
            ),
        )
    })
}

/// [`keep_in`], with the host's own error.
// ponytail: one file per build that ever ran here stays for good; a sweep
// by age is the upgrade if the directory is ever found large
fn write_in(dir: &Path, body: &str) -> io::Result<PathBuf> {
    private::ensure(dir)?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    body.hash(&mut hasher);
    let name = hasher.finish();
    let path = dir.join(format!("{name:016x}.lua"));
    if holds(&path, body) {
        return Ok(path);
    }
    // written beside the name and moved onto it, so an editor reading the
    // file never finds half of it
    let partial = dir.join(format!("{name:016x}.{}.part", std::process::id()));
    let _ = std::fs::remove_file(&partial);
    let moved = std::fs::write(&partial, body).and_then(|()| std::fs::rename(&partial, &path));
    if let Err(err) = moved {
        let _ = std::fs::remove_file(&partial);
        // another launch of this build may have put the file there first,
        // and a file an editor is reading refuses the move
        if !holds(&path, body) {
            return Err(err);
        }
    }
    Ok(path)
}

/// Whether `path` holds exactly `body`.
fn holds(path: &Path, body: &str) -> bool {
    std::fs::read(path).is_ok_and(|held| held == body.as_bytes())
}

/// The check that a directory is one user's own.
mod private {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetAce, GetTokenInformation, IsWellKnownSid, TokenUser,
        WinBuiltinAdministratorsSid, WinCreatorOwnerSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE,
        ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// `ACCESS_ALLOWED_ACE_TYPE` and `ACCESS_DENIED_ACE_TYPE`.
    const ALLOWS: u8 = 0;
    const DENIES: u8 = 1;

    /// Every right that changes a directory, what it holds or who may reach
    /// it: add a file, add a directory, write extended attributes, delete a
    /// child, write attributes, `DELETE`, `WRITE_DAC`, `WRITE_OWNER`,
    /// `GENERIC_ALL` and `GENERIC_WRITE`.
    const WRITES: u32 = 0x2
        | 0x4
        | 0x10
        | 0x40
        | 0x100
        | 0x1_0000
        | 0x4_0000
        | 0x8_0000
        | 0x1000_0000
        | 0x4000_0000;

    /// Makes `dir` if it is absent, with an access list that names this
    /// user alone and inherits nothing, and accepts the directory that is
    /// then there only when it belongs to this user, the Administrators
    /// group or the system, and its access list lets no one else change it
    /// or what it holds. An entry for the creator of a file counts as no
    /// one else.
    ///
    /// # Errors
    ///
    /// The host's error where the directory cannot be made or read, and a
    /// `PermissionDenied` saying what is open where it is refused.
    pub(super) fn ensure(dir: &Path) -> io::Result<()> {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        // room for a TOKEN_USER and the longest SID behind it, aligned for
        // the pointer the struct opens with
        let mut held = [0u64; 32];
        let user = token_user(&mut held)?;
        create(&wide, user)?;
        verify(&wide, user)
    }

    /// The SID of the user this process runs as, kept in `held`.
    #[allow(unsafe_code)]
    fn token_user(held: &mut [u64; 32]) -> io::Result<PSID> {
        let len = u32::try_from(size_of_val(held)).map_err(io::Error::other)?;
        let mut token: HANDLE = null_mut();
        // SAFETY: the out-param is a live local, and the pseudo-handle of
        // the current process is always valid.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut needed = 0u32;
        // SAFETY: `held` is writable for `len` bytes and outlives the call,
        // and `token` is the handle the call above opened.
        let got = unsafe {
            GetTokenInformation(token, TokenUser, held.as_mut_ptr().cast(), len, &mut needed)
        };
        let failed = io::Error::last_os_error();
        // SAFETY: `token` was opened above and is closed once.
        unsafe { CloseHandle(token) };
        if got == 0 {
            return Err(failed);
        }
        // SAFETY: the call succeeded, so `held` opens with a TOKEN_USER
        // whose SID pointer points into `held` itself.
        Ok(unsafe { (*held.as_ptr().cast::<TOKEN_USER>()).User.Sid })
    }

    /// Makes the directory at `wide` for `user` alone. One that is already
    /// there is left as it is.
    #[allow(unsafe_code)]
    fn create(wide: &[u16], user: PSID) -> io::Result<()> {
        let mut text: *mut u16 = null_mut();
        // SAFETY: `user` is the SID `token_user` read, and the out-param is
        // a live local.
        if unsafe { ConvertSidToStringSidW(user, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut sid = Vec::new();
        // SAFETY: the call succeeded, so `text` is a NUL-terminated string
        // the system allocated, read up to its NUL and freed once.
        unsafe {
            let mut at = text;
            while *at != 0 {
                sid.push(*at);
                at = at.add(1);
            }
            LocalFree(text.cast());
        }
        // protected, so nothing is inherited from the directory above, and
        // full access for the user on the directory and all it will hold
        let sddl: Vec<u16> = "D:P(A;OICI;FA;;;"
            .encode_utf16()
            .chain(sid)
            .chain(")\0".encode_utf16())
            .collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl` is NUL-terminated and the out-param is a live
        // local; the size out-param may be null.
        let built = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if built == 0 {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).map_err(io::Error::other)?,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // SAFETY: `wide` is NUL-terminated, and `attributes` and the
        // descriptor it points at are live for the call.
        let made = unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) };
        let failed = io::Error::last_os_error();
        // SAFETY: the descriptor was allocated by the conversion above and
        // is freed once.
        unsafe { LocalFree(descriptor) };
        if made == 0 && failed.kind() != io::ErrorKind::AlreadyExists {
            return Err(failed);
        }
        Ok(())
    }

    /// Whether the directory at `wide` is `user`'s own and closed to
    /// every other user's writes.
    #[allow(unsafe_code)]
    fn verify(wide: &[u16], user: PSID) -> io::Result<()> {
        let mut owner: PSID = null_mut();
        let mut list: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `wide` is NUL-terminated and every out-param is a live
        // local; the two not asked for are null.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut list,
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(
                i32::try_from(status).map_or_else(io::Error::other, io::Error::from_raw_os_error)
            );
        }
        // SAFETY: the call succeeded, so `owner` and `list` point into
        // `descriptor`, which is live until the free below.
        let verdict = unsafe { judge(owner, list, user) };
        // SAFETY: the descriptor was allocated by the call above and is
        // freed once, after its last reader.
        unsafe { LocalFree(descriptor) };
        verdict
    }

    /// [`verify`] over an owner and an access list read off one descriptor.
    ///
    /// # Safety
    ///
    /// `owner` and `list` are null or point into a live security
    /// descriptor, and `user` is a valid SID.
    #[allow(unsafe_code)]
    unsafe fn judge(owner: PSID, list: *mut ACL, user: PSID) -> io::Result<()> {
        let refuse = |why: &str| Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
        // SAFETY: every SID handed in is valid by this function's contract.
        let trusted = |sid: PSID| unsafe {
            EqualSid(sid, user) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                || IsWellKnownSid(sid, WinLocalSystemSid) != 0
        };
        if owner.is_null() || !trusted(owner) {
            return refuse("the directory belongs to another user");
        }
        if list.is_null() {
            return refuse("the directory has no access list, so every user may write to it");
        }
        // SAFETY: `list` is a valid access list by this function's
        // contract, and each entry is read only after `GetAce` found it.
        unsafe {
            for index in 0..u32::from((*list).AceCount) {
                let mut entry: *mut c_void = null_mut();
                if GetAce(list, index, &mut entry) == 0 {
                    return Err(io::Error::last_os_error());
                }
                match (*entry.cast::<ACE_HEADER>()).AceType {
                    DENIES => {}
                    ALLOWS => {
                        let allowed = entry.cast::<ACCESS_ALLOWED_ACE>();
                        let sid: PSID = std::ptr::addr_of_mut!((*allowed).SidStart).cast();
                        // a creator-owner entry gives a file to whoever made
                        // it, and making one takes an entry refused here
                        let creator = IsWellKnownSid(sid, WinCreatorOwnerSid) != 0;
                        if (*allowed).Mask & WRITES != 0 && !trusted(sid) && !creator {
                            return refuse("another user may write to the directory");
                        }
                    }
                    _ => {
                        return refuse(
                            "the directory's access list has an entry of a kind view does not read",
                        )
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    /// A fresh directory under the build tree's isolated root.
    fn scratch(name: &str) -> PathBuf {
        let dir = crate::env::isolated_socket_root()
            .join(format!("view-startup-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn icacls(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("icacls")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A second launch of one build finds the file the first wrote, a
    /// different body gets a file of its own, and a file holding other text
    /// under the body's name is replaced.
    #[test]
    fn one_body_keeps_one_file() {
        let dir = scratch("one");
        let first = keep_in(&dir, "-- first body").unwrap();
        assert_eq!(keep_in(&dir, "-- first body").unwrap(), first);
        assert_ne!(keep_in(&dir, "-- second body").unwrap(), first);
        std::fs::write(&first, "-- not the body").unwrap();
        assert_eq!(keep_in(&dir, "-- first body").unwrap(), first);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "-- first body");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The directory a launch makes inherits nothing and names one account,
    /// whatever the directory above it grants.
    #[test]
    fn the_directory_made_is_open_to_this_user_alone() {
        let dir = scratch("made");
        keep_in(&dir, "-- body").unwrap();
        let listed = icacls(&dir, &[]);
        let entries: Vec<&str> = listed.lines().filter(|line| line.contains(":(")).collect();
        assert_eq!(entries.len(), 1, "{listed}");
        assert!(
            entries[0].contains("(OI)(CI)(F)") && !entries[0].contains("(I)"),
            "{listed}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A directory already there that lets every user write is refused, and
    /// the launch's error names the directory and says why.
    #[test]
    fn a_directory_another_user_may_write_to_is_refused() {
        let dir = scratch("open");
        // made as a launch makes it: one made plainly inherits the build
        // tree's entries, and a hosted runner's drive lets every signed-in
        // user write there, which is refused before the entry this test adds
        private::ensure(&dir).unwrap();
        // S-1-1-0 is Everyone, under whatever name the host's language
        // gives it
        icacls(&dir, &["/grant", "*S-1-1-0:(OI)(CI)M"]);
        let refused = keep_in(&dir, "-- body").unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        let said = refused.to_string();
        assert!(
            said.contains("another user may write") && said.contains(&dir.display().to_string()),
            "{said}"
        );
        assert!(
            std::fs::read_dir(&dir).unwrap().next().is_none(),
            "a file was written into the refused directory"
        );
        // read access alone is no way in
        icacls(&dir, &["/remove", "*S-1-1-0"]);
        icacls(&dir, &["/grant", "*S-1-1-0:(OI)(CI)RX"]);
        keep_in(&dir, "-- body").unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A launch whose startup file cannot be kept fails with an error that
    /// names the directory and the host's reason.
    #[test]
    fn a_file_that_cannot_be_kept_fails_the_launch_by_name() {
        let dir = scratch("blocked");
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        // a file where the directory would go
        std::fs::write(&dir, "in the way").unwrap();
        let said = keep_in(&dir, "-- body").unwrap_err().to_string();
        let opens = format!(
            "view could not keep its startup file in {}: ",
            dir.display()
        );
        assert!(
            said.starts_with(&opens) && said.len() > opens.len(),
            "{said}"
        );
        let _ = std::fs::remove_file(dir);
    }

    /// Cargo's and rustdoc's names for a test binary are told from every
    /// name a person's view has.
    #[test]
    fn a_test_binary_is_told_by_its_name_and_its_folder() {
        for (exe, test) in [
            (r"C:\src\target\debug\deps\view-0123456789abcdef.exe", true),
            (
                r"C:\src\target\debug\deps\bridge_live-0123456789ABCDEF.exe",
                true,
            ),
            ("/tmp/rustdoctestXyZ/rust_out", true),
            (
                r"C:\Users\a\AppData\Local\Temp\rustdoctestXyZ\rust_out.exe",
                true,
            ),
            (r"C:\src\target\debug\view.exe", false),
            (r"C:\tools\deps\view.exe", false),
            (r"C:\tools\deps\view-nightly.exe", false),
            (r"C:\tools\bin\view-0123456789abcdef.exe", false),
        ] {
            assert_eq!(
                is_test_binary(Path::new(&exe.replace('\\', "/"))),
                test,
                "{exe}"
            );
        }
    }

    /// The state directory is the account's own unless a variable moved it:
    /// `XDG_STATE_HOME` always does, and `HOME` or `LOCALAPPDATA` do when
    /// they name anything but the profile folder or the one inside it.
    #[test]
    fn the_state_directory_is_the_accounts_own_unless_a_variable_moved_it() {
        let profile = PathBuf::from("/u/ada");
        let local = profile.join("AppData").join("Local");
        let read = |pairs: &[(&str, PathBuf)]| {
            let pairs = pairs.to_vec();
            state_root_with(move |name| {
                pairs
                    .iter()
                    .find(|(known, _)| *known == name)
                    .map(|(_, value)| value.clone().into_os_string())
            })
        };
        let scratch = PathBuf::from("/scratch");
        assert_eq!(
            read(&[
                ("USERPROFILE", profile.clone()),
                ("LOCALAPPDATA", local.clone())
            ]),
            Some((local.clone(), true))
        );
        assert_eq!(
            read(&[("USERPROFILE", profile.clone()), ("HOME", profile.clone())]),
            Some((profile.join(".local").join("state"), true))
        );
        assert_eq!(
            read(&[
                ("USERPROFILE", profile.clone()),
                ("LOCALAPPDATA", scratch.clone())
            ]),
            Some((scratch.clone(), false))
        );
        assert_eq!(
            read(&[("USERPROFILE", profile.clone()), ("HOME", scratch.clone())]),
            Some((scratch.join(".local").join("state"), false))
        );
        assert_eq!(
            read(&[
                ("HOME", profile.clone()),
                ("XDG_STATE_HOME", scratch.clone())
            ]),
            Some((scratch.clone(), false))
        );
        assert_eq!(
            read(&[("HOME", scratch.clone())]),
            Some((scratch.join(".local").join("state"), true))
        );
        assert_eq!(read(&[]), None);
    }

    /// This test binary, run with the account's own state directory, is
    /// refused it by an error naming the directory and the config to
    /// build, and nothing is written there.
    #[test]
    fn a_test_binary_keeps_no_file_in_the_accounts_state_directory() {
        let own = state_root_with(|name| std::env::var_os(name));
        if !own.as_ref().is_some_and(|(_, own)| *own) {
            // this run's state directory was moved, which the refusal leaves alone
            return;
        }
        let body = format!("-- a test binary's body {}", std::process::id());
        let refused = keep(&EngineConfig::default(), &body).inspect(|path| {
            let _ = std::fs::remove_file(path);
        });
        let exe = std::env::current_exe();
        let said = match refused {
            Err(err) => err.to_string(),
            Ok(path) => panic!(
                "a test binary kept {}; this binary is {exe:?}, judged a test \
                 binary: {}, and the state directory read is {own:?}",
                path.display(),
                exe.as_deref().is_ok_and(is_test_binary),
            ),
        };
        assert!(said.contains("with_isolated_sockets(true)"), "{said}");
        assert!(
            said.contains("this account's own state directory"),
            "{said}"
        );
    }

    /// An isolated config's file is under the build tree and a person's
    /// under view's own state directory.
    #[test]
    fn an_isolated_launch_keeps_its_file_under_the_build_tree() {
        let path = keep(&EngineConfig::isolated(), "-- isolated body").unwrap();
        assert!(
            path.starts_with(crate::env::isolated_socket_root().join("view-startup")),
            "{}",
            path.display()
        );
        let _ = std::fs::remove_file(path);
    }
}
