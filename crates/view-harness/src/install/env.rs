//! The folders of one install run and the environment its commands see.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The operating system a run's environment is built for, so the Windows
/// shape can be built and read on any host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Os {
    Unix,
    Windows,
}

impl Os {
    /// The system this harness was built for.
    pub(super) const HERE: Self = if cfg!(windows) {
        Self::Windows
    } else {
        Self::Unix
    };

    fn path_separator(self) -> &'static str {
        match self {
            Self::Unix => ":",
            Self::Windows => ";",
        }
    }
}

/// Where a Windows host keeps the system itself when its environment does
/// not say: a stock install's `C:\Windows`.
const STOCK_SYSTEM_ROOT: &str = "C:\\Windows";

/// The value a Windows system variable takes when the host has none.
#[derive(Debug, Clone, Copy)]
enum Fallback {
    /// Left out of the environment.
    None,
    /// A stock install's value.
    Stock(&'static str),
    /// A path under the system root the environment carries.
    UnderRoot(&'static str),
}

/// The variables that describe a Windows system itself, each carried from
/// the host, else set to its fallback. Process creation reads the root,
/// `PATHEXT` is how a `PATH` lookup finds `nvim.exe` from the bare name, and
/// `COMSPEC` is the shell a child runs commands through. Every name is one
/// `view_engine::env::HERMETIC_PASSTHROUGH_VARS` keeps for a child, which a
/// test holds.
const WINDOWS_SYSTEM: [(&str, Fallback); 11] = [
    ("SYSTEMROOT", Fallback::Stock(STOCK_SYSTEM_ROOT)),
    ("WINDIR", Fallback::UnderRoot("")),
    ("SYSTEMDRIVE", Fallback::Stock("C:")),
    ("COMSPEC", Fallback::UnderRoot("\\System32\\cmd.exe")),
    ("PATHEXT", Fallback::Stock(".COM;.EXE;.BAT;.CMD")),
    ("OS", Fallback::Stock("Windows_NT")),
    ("PROGRAMDATA", Fallback::None),
    ("PROGRAMFILES", Fallback::None),
    ("PROGRAMFILES(X86)", Fallback::None),
    ("NUMBER_OF_PROCESSORS", Fallback::None),
    ("PROCESSOR_ARCHITECTURE", Fallback::None),
];

/// A host's environment, read one variable at a time.
pub(super) type Host<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// This process's own environment.
pub(super) fn this_host(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn system_root(host: Host<'_>) -> OsString {
    host("SYSTEMROOT").unwrap_or_else(|| STOCK_SYSTEM_ROOT.into())
}

fn under(root: &OsString, rest: &str) -> OsString {
    let mut path = root.clone();
    path.push(rest);
    path
}

/// The folders a machine's own programs live in, which the scrubbed `PATH`
/// keeps.
pub(super) fn system_dirs(os: Os, host: Host<'_>) -> Vec<PathBuf> {
    match os {
        Os::Windows => {
            let root = system_root(host);
            vec![under(&root, "\\System32").into(), root.into()]
        }
        Os::Unix => vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
    }
}

/// `dirs` as one `PATH` value in the syntax of `os`.
pub(super) fn join_path(os: Os, dirs: &[PathBuf]) -> OsString {
    let mut path = OsString::new();
    for (at, dir) in dirs.iter().enumerate() {
        if at > 0 {
            path.push(os.path_separator());
        }
        path.push(dir);
    }
    path
}

/// The folders of one run, all under the scratch folder the caller creates
/// empty and owns.
pub(super) struct Folders {
    pub(super) prefix: PathBuf,
    pub(super) home: PathBuf,
    pub(super) tmp: PathBuf,
    pub(super) runtime: PathBuf,
    pub(super) decoy: PathBuf,
    pub(super) work: PathBuf,
    /// What each command the run starts writes to standard error.
    pub(super) logs: PathBuf,
}

impl Folders {
    pub(super) fn under(scratch: &Path) -> Self {
        Self {
            prefix: scratch.join("prefix"),
            home: scratch.join("home"),
            tmp: scratch.join("tmp"),
            runtime: scratch.join("run"),
            decoy: scratch.join("decoy"),
            work: scratch.join("work"),
            logs: scratch.join("logs"),
        }
    }

    pub(super) fn create(scratch: &Path) -> std::io::Result<Self> {
        let folders = Self::under(scratch);
        for dir in [
            &folders.prefix,
            &folders.home,
            &folders.tmp,
            &folders.runtime,
            &folders.decoy,
            &folders.work,
            &folders.logs,
        ] {
            std::fs::create_dir(dir)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // a login's runtime folder is private to its owner, and a
            // program that checks before it puts a socket there refuses
            // any other mode
            std::fs::set_permissions(&folders.runtime, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(folders)
    }
}

/// The environment of a person on `os` who has unpacked the archive and
/// nothing else: a home, a temporary folder and a runtime folder of their
/// own, the variables that describe the system read from `host`, and a
/// `PATH` holding `ahead` (when given), the bundle's `bin/` and the
/// system's folders.
pub(super) fn person_env(
    os: Os,
    host: Host<'_>,
    folders: &Folders,
    bin: &Path,
    ahead: Option<&Path>,
) -> Vec<(OsString, OsString)> {
    let mut dirs: Vec<PathBuf> = ahead.into_iter().map(Path::to_path_buf).collect();
    dirs.push(bin.to_path_buf());
    dirs.extend(system_dirs(os, host));
    let mut env: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), join_path(os, &dirs)),
        ("HOME".into(), folders.home.clone().into_os_string()),
        ("TERM".into(), "xterm-256color".into()),
    ];
    match os {
        Os::Windows => {
            let root = system_root(host);
            for (name, fallback) in WINDOWS_SYSTEM {
                let value = host(name).or_else(|| match fallback {
                    Fallback::None => None,
                    Fallback::Stock(value) => Some(value.into()),
                    Fallback::UnderRoot(rest) => Some(under(&root, rest)),
                });
                if let Some(value) = value {
                    env.push((name.into(), value));
                }
            }
            let home = &folders.home;
            env.push(("USERPROFILE".into(), home.clone().into_os_string()));
            let app_data = home.join("AppData");
            env.push(("APPDATA".into(), app_data.join("Roaming").into_os_string()));
            env.push((
                "LOCALAPPDATA".into(),
                app_data.join("Local").into_os_string(),
            ));
            env.push(("TEMP".into(), folders.tmp.clone().into_os_string()));
            env.push(("TMP".into(), folders.tmp.clone().into_os_string()));
        }
        Os::Unix => {
            env.push(("TMPDIR".into(), folders.tmp.clone().into_os_string()));
            env.push((
                "XDG_RUNTIME_DIR".into(),
                folders.runtime.clone().into_os_string(),
            ));
        }
    }
    env
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::collections::HashMap;

    fn value<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a str> {
        env.iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.to_str())
    }

    fn windows_folders() -> Folders {
        Folders::under(Path::new("D:\\s"))
    }

    #[test]
    fn a_windows_run_carries_the_hosts_system_variables() {
        let host: HashMap<&str, &str> = [
            ("SYSTEMROOT", "D:\\Win"),
            ("PATHEXT", ".COM;.EXE;.PS1"),
            ("COMSPEC", "D:\\Win\\System32\\cmd.exe"),
            ("SYSTEMDRIVE", "D:"),
            ("PROGRAMFILES", "D:\\Program Files"),
        ]
        .into_iter()
        .collect();
        let read = |name: &str| host.get(name).map(OsString::from);
        let env = person_env(
            Os::Windows,
            &read,
            &windows_folders(),
            Path::new("D:\\i\\bin"),
            Some(Path::new("D:\\s\\decoy")),
        );
        assert_eq!(
            value(&env, "PATH"),
            Some("D:\\s\\decoy;D:\\i\\bin;D:\\Win\\System32;D:\\Win")
        );
        assert_eq!(value(&env, "PATHEXT"), Some(".COM;.EXE;.PS1"));
        assert_eq!(value(&env, "SYSTEMROOT"), Some("D:\\Win"));
        assert_eq!(value(&env, "WINDIR"), Some("D:\\Win"));
        assert_eq!(value(&env, "SYSTEMDRIVE"), Some("D:"));
        assert_eq!(value(&env, "PROGRAMFILES"), Some("D:\\Program Files"));
        assert_eq!(value(&env, "PROGRAMDATA"), None);
        assert_eq!(value(&env, "TMPDIR"), None);
    }

    #[test]
    fn a_windows_host_without_system_variables_gets_a_stock_installs() {
        let env = person_env(
            Os::Windows,
            &|_| None,
            &windows_folders(),
            Path::new("D:\\i\\bin"),
            None,
        );
        assert_eq!(value(&env, "PATHEXT"), Some(".COM;.EXE;.BAT;.CMD"));
        assert_eq!(
            value(&env, "COMSPEC"),
            Some("C:\\Windows\\System32\\cmd.exe")
        );
        assert_eq!(value(&env, "SYSTEMDRIVE"), Some("C:"));
        assert_eq!(
            value(&env, "PATH"),
            Some("D:\\i\\bin;C:\\Windows\\System32;C:\\Windows")
        );
    }

    #[test]
    fn a_unix_run_keeps_only_its_own_folders_and_the_system_programs() {
        let folders = Folders::under(Path::new("/s"));
        let env = person_env(
            Os::Unix,
            &|_| Some("host".into()),
            &folders,
            Path::new("/i/bin"),
            None,
        );
        assert_eq!(value(&env, "PATH"), Some("/i/bin:/usr/bin:/bin"));
        // joined the way the host this test runs on joins a path, which is
        // how the folders themselves are made
        let under = |name: &str| Path::new("/s").join(name);
        let folder = |name: &str| value(&env, name).map(PathBuf::from);
        assert_eq!(folder("HOME"), Some(under("home")));
        assert_eq!(folder("TMPDIR"), Some(under("tmp")));
        assert_eq!(folder("XDG_RUNTIME_DIR"), Some(under("run")));
        assert_eq!(value(&env, "PATHEXT"), None);
    }

    /// The variables a person's identity and locale are, which the run
    /// leaves out so nothing of the host's login reaches the bundle.
    const LEFT_OUT: [&str; 9] = [
        "USER",
        "LOGNAME",
        "SHELL",
        "COLORTERM",
        "LANG",
        "LANGUAGE",
        "USERNAME",
        "HOMEDRIVE",
        "HOMEPATH",
    ];

    /// Every variable view's own children are given is set by the run on
    /// some system or left out by name, so a variable added there is one
    /// this harness answers for.
    #[test]
    fn every_variable_a_child_is_given_is_set_by_the_run_or_left_out_by_name() {
        let everything = |_: &str| Some(OsString::from("x"));
        let mut set: Vec<OsString> = Vec::new();
        for os in [Os::Unix, Os::Windows] {
            let env = person_env(os, &everything, &windows_folders(), Path::new("b"), None);
            set.extend(env.into_iter().map(|(name, _)| name));
        }
        for name in view_engine::env::HERMETIC_PASSTHROUGH_VARS {
            assert!(
                set.iter().any(|key| key == name) || LEFT_OUT.contains(name),
                "{name} is passed to view's children and the install run neither sets it \
                 nor leaves it out by name"
            );
        }
        for (name, _) in WINDOWS_SYSTEM {
            assert!(
                view_engine::env::HERMETIC_PASSTHROUGH_VARS.contains(&name),
                "{name} is carried by the install run and not passed to view's children"
            );
        }
    }
}
