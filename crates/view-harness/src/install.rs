//! A release archive installed the way a person with nothing else installs
//! it: unpacked into an empty folder and run with an environment that holds
//! only that folder, a scratch home and the system's own programs. Each
//! check prints one line saying what it saw, and the first check that fails
//! ends the run naming itself.

mod env;
mod libs;
mod report;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use portable_pty::CommandBuilder;
use view_engine::process::BundledEngine;
use view_oracle::{PtySession, QueryPolicy};

use env::{join_path, person_env, system_dirs, this_host, Folders, Os};
use libs::Lister;
pub use report::{check_decoy, check_doctor, doctor_rows, DoctorRow};

/// The files and folders a bundle holds under its one top folder, as
/// `README.md` prints them. An entry ending in `/` is a folder whose whole
/// contents belong to the layout; any other entry is one file, carrying the
/// platform's executable suffix.
pub const LAYOUT: [&str; 4] = [
    "bin/view",
    "libexec/view/nvim",
    "libexec/view/share/nvim/runtime/",
    "libexec/view/adapters/",
];

/// The text the edit check types into the file it opens.
pub const TYPED: &str = "hello from the bundle";

/// The file the edit check opens, in an empty working folder.
const EDITED: &str = "note.txt";

// Each child bound is a liveness bound, many times what a working run takes,
// so only a wedged child reaches it; a loaded host makes a run slower and
// never wrong, so no bound is scaled by the host's load.
const UNPACK_BOUND: Duration = Duration::from_secs(300);
const VERSION_BOUND: Duration = Duration::from_secs(30);
const DOCTOR_BOUND: Duration = Duration::from_secs(120);
const COSIGN_BOUND: Duration = Duration::from_secs(300);
const LIBRARIES_BOUND: Duration = Duration::from_secs(30);

/// How long the edit check waits for the session to draw the file it opened,
/// and then for it to quit once the keys are typed.
#[derive(Debug, Clone, Copy)]
pub struct EditBounds {
    /// Spawn to the first screen naming the opened file.
    pub draw: Duration,
    /// The last key typed to the process exiting.
    pub exit: Duration,
}

/// The bounds a real run uses.
// liveness bounds, unscaled for the reason the child bounds above give: a
// working session draws and quits in well under a second
pub const EDIT_BOUNDS: EditBounds = EditBounds {
    draw: Duration::from_secs(30),
    exit: Duration::from_secs(30),
};

const GRID_COLS: u16 = 120;
const GRID_ROWS: u16 = 40;

/// The check of an install that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Signature,
    Unpack,
    Libraries,
    Version,
    Doctor,
    Decoy,
    Edit,
    Layout,
    Writes,
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Signature => "signature",
            Self::Unpack => "unpack",
            Self::Libraries => "libraries",
            Self::Version => "version",
            Self::Doctor => "doctor",
            Self::Decoy => "decoy",
            Self::Edit => "edit",
            Self::Layout => "layout",
            Self::Writes => "writes",
        })
    }
}

/// A check that failed, and what it saw.
#[derive(Debug, thiserror::Error)]
#[error("{check}: {detail}")]
pub struct Failure {
    pub check: Check,
    pub detail: String,
}

fn fail(check: Check) -> impl Fn(String) -> Failure {
    move |detail| Failure { check, detail }
}

/// What an install run is asked to do.
#[derive(Debug, Clone)]
pub struct Options {
    /// The archive `scripts/package-bundle.sh archive` wrote.
    pub artifact: PathBuf,
    /// Skip the signature check, for a bundle staged on this machine.
    pub unsigned: bool,
    /// The certificate identity `cosign verify-blob` requires, as a
    /// regular expression.
    pub identity: String,
    /// The bundle is meant for this machine alone, so a library its editor
    /// loads from outside the bundle and the system's library folders is
    /// printed as a note and passes.
    pub this_machine_only: bool,
}

/// The identity a release archive is signed with: the release workflow of
/// this repository, run for a tag.
#[must_use]
pub fn release_identity() -> String {
    let repository = env!("CARGO_PKG_REPOSITORY").replace('.', "\\.");
    format!("^{repository}/\\.github/workflows/release\\.yml@refs/tags/")
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Runs every check against `options.artifact` inside `scratch`, an empty
/// folder the caller made, handing each check's line to `say`.
///
/// # Errors
///
/// The first check that fails, with what it saw.
pub fn run(options: &Options, scratch: &Path, say: &mut dyn FnMut(&str)) -> Result<(), Failure> {
    let folders = Folders::create(scratch)
        .map_err(|err| fail(Check::Unpack)(format!("could not make the scratch folders: {err}")))?;
    say(&signature(options, &folders.logs)?);

    let root =
        unpack(&options.artifact, &folders.prefix, &folders.logs).map_err(fail(Check::Unpack))?;
    let before = files_under(&root).map_err(|err| fail(Check::Unpack)(err.to_string()))?;
    let bin = root.join("bin");
    let view = bin.join(exe("view"));
    let env = person_env(Os::HERE, &this_host, &folders, &bin, None);
    say(&format!(
        "unpack: {} into an empty folder, {} files under {}; HOME, the temporary and the \
         runtime folder are under {}; PATH is {}{}",
        options.artifact.display(),
        before.len(),
        root.display(),
        scratch.display(),
        join_path(
            Os::HERE,
            &[bin.clone()]
                .into_iter()
                .chain(system_dirs(Os::HERE, &this_host))
                .collect::<Vec<_>>()
        )
        .to_string_lossy(),
        nvim_on_system_path(),
    ));

    let (line, engine) = check_holds(&root).map_err(fail(Check::Layout))?;
    say(&line);

    say(
        &libraries(&engine, &root, &folders.logs, options.this_machine_only)
            .map_err(fail(Check::Libraries))?,
    );

    say(&version(&view, &env, &folders.work, &folders.logs).map_err(fail(Check::Version))?);

    let pin =
        crate::fixture::current_engine_pin().map_err(|err| fail(Check::Doctor)(err.to_string()))?;
    let adapter_staged = root.join("libexec").join("view").join("adapters").is_dir();
    let (code, report) =
        doctor(&view, &env, &folders.work, &[], &folders.logs).map_err(fail(Check::Doctor))?;
    say(&check_doctor(&report, code, &engine, &pin, adapter_staged).map_err(fail(Check::Doctor))?);

    let decoy = plant_decoy(&folders.decoy).map_err(fail(Check::Decoy))?;
    let decoy_env = person_env(Os::HERE, &this_host, &folders, &bin, Some(&folders.decoy));
    let (_, report) = doctor(&view, &decoy_env, &folders.work, &["engine"], &folders.logs)
        .map_err(fail(Check::Decoy))?;
    say(&check_decoy(&report, &engine, &decoy).map_err(fail(Check::Decoy))?);

    // the session runs with the decoy ahead too, so a session that starts
    // it draws nothing or writes nothing and fails here by name
    say(&edit(&view, &decoy_env, &folders.work, EDIT_BOUNDS)
        .map(|line| line.replacen("edit: ", "edit: with the decoy first on PATH, ", 1))
        .map_err(fail(Check::Edit))?);

    let after = files_under(&root).map_err(|err| fail(Check::Layout)(err.to_string()))?;
    say(&check_layout(&root, &before, &after).map_err(fail(Check::Layout))?);

    say(&writes(&folders).map_err(|err| fail(Check::Writes)(err.to_string()))?);
    Ok(())
}

/// What a bounded command left behind.
struct Ran {
    status: ExitStatus,
    stdout: String,
    /// The last line it wrote to standard error, its control characters
    /// removed.
    reason: String,
}

impl Ran {
    /// `detail`, with the child's own reason after it when it gave one.
    fn because(&self, detail: String) -> String {
        if self.reason.is_empty() {
            detail
        } else {
            format!("{detail}: {}", self.reason)
        }
    }
}

/// Runs `cmd`, called `name` in what a failure says, through
/// `view_proc::output_within` within `bound`, with standard input empty and
/// standard error written to `logs/<label>.stderr`.
fn run_bounded(
    mut cmd: Command,
    name: &str,
    bound: Duration,
    logs: &Path,
    label: &str,
) -> Result<Ran, String> {
    let log = logs.join(format!("{label}.stderr"));
    let file = std::fs::File::create(&log)
        .map_err(|err| format!("could not make {}: {err}", log.display()))?;
    // output_within reads no standard error, and a pipe nobody reads stops
    // a child once it fills
    cmd.stdin(Stdio::null()).stderr(file);
    let out = view_proc::output_within(cmd, bound)
        .map_err(|err| format!("{name} could not start: {err}"))?
        .ok_or_else(|| format!("{name} did not finish within {bound:?}"))?;
    Ok(Ran {
        status: out.status,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        reason: last_line(&log),
    })
}

/// The last line in `log` with text in it, its control characters removed.
fn last_line(log: &Path) -> String {
    let text = std::fs::read(log).unwrap_or_default();
    String::from_utf8_lossy(&text)
        .lines()
        .rev()
        .map(|line| line.chars().filter(|c| !c.is_control()).collect::<String>())
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
        .unwrap_or_default()
}

/// The signature line: skipped for a local bundle, otherwise the verdict of
/// `cosign verify-blob` against the `.sig` and `.pem` published beside the
/// archive.
///
/// # Errors
///
/// A missing signature or certificate, or a `cosign` that refuses.
pub fn signature(options: &Options, logs: &Path) -> Result<String, Failure> {
    if options.unsigned {
        return Ok("signature: skipped (local bundle)".to_owned());
    }
    let beside = |suffix: &str| {
        let mut path = options.artifact.clone().into_os_string();
        path.push(suffix);
        PathBuf::from(path)
    };
    let (sig, pem) = (beside(".sig"), beside(".pem"));
    for needed in [&sig, &pem] {
        if !needed.is_file() {
            return Err(fail(Check::Signature)(format!(
                "no {} beside the archive; a bundle staged on this machine carries none, \
                 so pass --unsigned",
                needed.display()
            )));
        }
    }
    let mut cosign = Command::new("cosign");
    cosign
        .arg("verify-blob")
        .arg("--certificate")
        .arg(&pem)
        .arg("--signature")
        .arg(&sig)
        .arg("--certificate-identity-regexp")
        .arg(&options.identity)
        .arg("--certificate-oidc-issuer")
        .arg("https://token.actions.githubusercontent.com")
        .arg(&options.artifact);
    let ran = run_bounded(cosign, "cosign", COSIGN_BOUND, logs, "cosign")
        .map_err(fail(Check::Signature))?;
    if !ran.status.success() {
        return Err(fail(Check::Signature)(ran.because(format!(
            "cosign verify-blob refused {} ({})",
            options.artifact.display(),
            ran.status
        ))));
    }
    Ok(format!(
        "signature: cosign verify-blob accepted {} from {}",
        sig.display(),
        options.identity
    ))
}

/// Unpacks `artifact` into the empty folder `prefix` and answers with the
/// one folder the archive holds at its top.
fn unpack(artifact: &Path, prefix: &Path, logs: &Path) -> Result<PathBuf, String> {
    let mut tar = Command::new(tar_program());
    tar.arg("-xf").arg(artifact).arg("-C").arg(prefix);
    let ran = run_bounded(tar, "tar", UNPACK_BOUND, logs, "tar")?;
    if !ran.status.success() {
        return Err(ran.because(format!("tar refused the archive ({})", ran.status)));
    }
    top_folder(prefix)
}

/// The one member at the top of `prefix`, which has to be a folder of its
/// own: a link there would install the bundle somewhere the archive does
/// not hold.
fn top_folder(prefix: &Path) -> Result<PathBuf, String> {
    let top: Vec<PathBuf> = std::fs::read_dir(prefix)
        .map_err(|err| err.to_string())?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    let [one] = top.as_slice() else {
        return Err(format!(
            "the archive holds {} entries at its top where the layout has one folder: {top:?}",
            top.len()
        ));
    };
    let kind = std::fs::symlink_metadata(one).map_err(|err| err.to_string())?;
    if kind.file_type().is_symlink() {
        return Err(format!(
            "the archive's top member {} is a symbolic link where the layout has a folder",
            one.display()
        ));
    }
    if !kind.is_dir() {
        return Err(format!(
            "the archive's top member {} is a file where the layout has a folder",
            one.display()
        ));
    }
    one.canonicalize().map_err(|err| err.to_string())
}

fn tar_program() -> PathBuf {
    // the bsdtar Windows ships reads the zip the release writes for it, and
    // the tar a Git Bash PATH carries ahead of it does not
    match Os::HERE {
        Os::Windows => system_dirs(Os::HERE, &this_host)
            .first()
            .map_or_else(|| PathBuf::from("tar.exe"), |dir| dir.join("tar.exe")),
        Os::Unix => PathBuf::from("tar"),
    }
}

/// A note on whether a system folder the scrubbed `PATH` keeps holds an
/// `nvim` of its own, which the bundled editor has to outrank.
fn nvim_on_system_path() -> String {
    let found: Vec<String> = system_dirs(Os::HERE, &this_host)
        .into_iter()
        .map(|dir| dir.join(exe("nvim")))
        .filter(|nvim| nvim.exists())
        .map(|nvim| nvim.display().to_string())
        .collect();
    if found.is_empty() {
        ", which holds no nvim".to_owned()
    } else {
        format!(
            ", where {} is an nvim the bundle has to outrank",
            found.join(" and ")
        )
    }
}

/// Holds the unpacked tree at `root` to what a person needs from it: the
/// `view` binary, the editor that binary finds beside itself, and a runtime
/// folder with files in it. The adapter folder is optional. Answers with
/// the line and the editor's path.
fn check_holds(root: &Path) -> Result<(String, PathBuf), String> {
    let missing: Vec<String> = LAYOUT[..3]
        .iter()
        .filter(|entry| {
            let at = root.join(entry.trim_end_matches('/'));
            if entry.ends_with('/') {
                !at.is_dir()
            } else {
                !root.join(exe(entry)).is_file()
            }
        })
        .map(|entry| {
            if entry.ends_with('/') {
                (*entry).to_owned()
            } else {
                exe(entry)
            }
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "the bundle under {} holds no {}",
            root.display(),
            missing.join(" and no ")
        ));
    }
    let view = root.join("bin").join(exe("view"));
    let engine = BundledEngine::resolve_from(&view).ok_or_else(|| {
        format!(
            "{} finds no bundled editor beside itself in the tree it was unpacked with",
            view.display()
        )
    })?;
    view_engine::process::runtime_folder::check(&engine.runtime).map_err(|err| err.to_string())?;
    let runtime = files_under(&engine.runtime).map_err(|err| err.to_string())?;
    if runtime.is_empty() {
        return Err(format!(
            "the runtime folder {} is empty",
            engine.runtime.display()
        ));
    }
    let adapters = if root.join(LAYOUT[3]).is_dir() {
        "an adapter folder"
    } else {
        "no adapter folder"
    };
    Ok((
        format!(
            "layout: the bundle holds {}, the editor it finds at {}, a runtime of {} files and \
             {adapters}",
            exe(LAYOUT[0]),
            engine.bin.display(),
            runtime.len()
        ),
        engine.bin,
    ))
}

/// Lists the shared libraries the bundled editor at `engine` loads, and
/// refuses one loaded from outside the bundle at `root` and the system's
/// library folders unless the bundle is for this machine only.
fn libraries(
    engine: &Path,
    root: &Path,
    logs: &Path,
    this_machine_only: bool,
) -> Result<String, String> {
    let Some(lister) = Lister::HERE else {
        return Ok("libraries: skipped on Windows, which has no ldd or otool".to_owned());
    };
    let (program, words) = lister.command();
    let mut cmd = Command::new(program);
    cmd.args(words).arg(engine);
    let ran = run_bounded(cmd, program, LIBRARIES_BOUND, logs, "libraries")?;
    let listed = if ran.status.success() {
        ran.stdout
    } else if format!("{} {}", ran.stdout, ran.reason).contains("not a dynamic executable") {
        // glibc's ldd says this of a binary built for another architecture
        // as well, so the binary's own loader is asked: with
        // LD_TRACE_LOADED_OBJECTS set it prints what it loads in ldd's
        // format and exits, under a user-mode emulator too, while a static
        // binary ignores the variable and prints its version
        let mut traced = Command::new(engine);
        traced.arg("--version").env("LD_TRACE_LOADED_OBJECTS", "1");
        let own = run_bounded(
            traced,
            "the bundled editor's own loader",
            LIBRARIES_BOUND,
            logs,
            "libraries-traced",
        )?;
        if !libs::is_listing(&own.stdout) {
            return Ok(format!(
                "libraries: {} is statically linked and loads none",
                engine.display()
            ));
        }
        own.stdout
    } else {
        return Err(ran.because(format!(
            "{program} could not list what {} loads ({})",
            engine.display(),
            ran.status
        )));
    };
    let found = libs::classify(lister, &listed, root);
    if !found.missing.is_empty() {
        return Err(format!(
            "the dynamic loader finds no {} for {}",
            found.missing.join(", no "),
            engine.display()
        ));
    }
    let folders = lister
        .system_folders()
        .iter()
        .map(|folder| folder.trim_end_matches('/'))
        .collect::<Vec<_>>()
        .join(", ");
    if found.outside.is_empty() {
        return Ok(format!(
            "libraries: the bundled editor loads {} libraries, each from the bundle or a \
             folder the dynamic loader searches by default ({folders})",
            found.total
        ));
    }
    let named = format!(
        "{} of its {} libraries from outside the bundle and the system's library folders \
         ({folders}): {}",
        found.outside.len(),
        found.total,
        found.outside.join(", ")
    );
    if this_machine_only {
        return Ok(format!(
            "libraries: note: the bundle is for this machine only; the bundled editor loads \
             {named}"
        ));
    }
    Err(format!(
        "the bundled editor loads {named}; a machine without those paths cannot start it, and \
         a bundle meant for this machine alone passes --this-machine-only"
    ))
}

fn person_command(program: &Path, env: &[(OsString, OsString)], cwd: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .current_dir(cwd);
    cmd
}

/// The version line `view --version` prints.
fn version(
    view: &Path,
    env: &[(OsString, OsString)],
    cwd: &Path,
    logs: &Path,
) -> Result<String, String> {
    let mut cmd = person_command(view, env, cwd);
    cmd.arg("--version");
    let name = format!("{} --version", view.display());
    let ran = run_bounded(cmd, &name, VERSION_BOUND, logs, "version")?;
    let line = ran.stdout.lines().next().unwrap_or("").trim();
    if !ran.status.success() || !line.starts_with("view ") {
        return Err(ran.because(format!(
            "{name} printed {line:?} ({}), where view prints its own version",
            ran.status
        )));
    }
    Ok(format!("version: {line}"))
}

/// Runs `view doctor` with `words` after it and answers with its exit code
/// and its report.
fn doctor(
    view: &Path,
    env: &[(OsString, OsString)],
    cwd: &Path,
    words: &[&str],
    logs: &Path,
) -> Result<(i32, String), String> {
    let mut cmd = person_command(view, env, cwd);
    cmd.arg("doctor").args(words);
    let label = if words.is_empty() {
        "doctor".to_owned()
    } else {
        format!("doctor-{}", words.join("-"))
    };
    let ran = run_bounded(cmd, "view doctor", DOCTOR_BOUND, logs, &label)?;
    let code = ran.status.code().unwrap_or(-1);
    if code != 0 && code != 1 {
        return Err(ran.because(format!(
            "view doctor exited {code}, where a report exits 0 or 1"
        )));
    }
    Ok((code, ran.stdout))
}

/// Puts an `nvim` in `dir` that is one of the system's own programs, which
/// starts no editor.
fn plant_decoy(dir: &Path) -> Result<PathBuf, String> {
    let decoy = dir.join(exe("nvim"));
    #[cfg(unix)]
    {
        let target = system_dirs(Os::HERE, &this_host)
            .into_iter()
            .map(|dir| dir.join("false"))
            .find(|path| path.is_file())
            .ok_or_else(|| "no false program in the system folders".to_owned())?;
        std::os::unix::fs::symlink(&target, &decoy).map_err(|err| err.to_string())?;
    }
    #[cfg(windows)]
    {
        let source = system_dirs(Os::HERE, &this_host)
            .first()
            .map(|dir| dir.join("whoami.exe"))
            .ok_or_else(|| "no system folder".to_owned())?;
        std::fs::copy(&source, &decoy).map_err(|err| err.to_string())?;
    }
    Ok(decoy)
}

/// Whether `held`, the edited file's text, is the typed line with one line
/// ending of either kind after it. nvim writes a new buffer with `\r\n` on
/// Windows, where `'fileformats'` starts with `dos`.
fn holds_typed(held: &str) -> bool {
    held.replace("\r\n", "\n") == format!("{TYPED}\n")
}

/// Opens `EDITED` in an empty `work` folder inside a pty, types [`TYPED`]
/// into it, writes it and quits, then reads the file back.
///
/// # Errors
///
/// A session that draws nothing naming the file within `bounds.draw`, takes
/// no keys, does not quit within `bounds.exit`, quits with a failure, or
/// leaves a file that does not hold the text. Each carries the screen the
/// session left.
pub fn edit(
    program: &Path,
    env: &[(OsString, OsString)],
    work: &Path,
    bounds: EditBounds,
) -> Result<String, String> {
    let mut cmd = CommandBuilder::new(program);
    cmd.arg(EDITED);
    cmd.cwd(work);
    let mut session =
        PtySession::spawn_with_only(cmd, env, GRID_COLS, GRID_ROWS, QueryPolicy::AnswerFullTier)
            .map_err(|err| format!("{} could not start in a pty: {err}", program.display()))?;
    if !session.wait_for(EDITED, bounds.draw) {
        return Err(format!(
            "nothing naming {EDITED} was drawn within {:?}; the screen:\n{}",
            bounds.draw,
            session.screen()
        ));
    }
    let keys = format!("i{TYPED}\x1b:wq\r");
    if let Err(err) = session.send(keys.as_bytes()) {
        return Err(format!(
            "the keys could not be typed ({err}); the screen:\n{}",
            session.screen()
        ));
    }
    let status = session.wait_for_exit(bounds.exit);
    let screen = session.screen();
    let Some(status) = status else {
        return Err(format!(
            "the session did not quit within {:?} of :wq and was killed; the screen:\n{screen}",
            bounds.exit
        ));
    };
    if !status.success() {
        return Err(format!(
            "the session quit with {status:?}; the screen:\n{screen}"
        ));
    }
    let file = work.join(EDITED);
    let held = std::fs::read_to_string(&file)
        .map_err(|err| format!("{EDITED} was not written ({err}); the screen:\n{screen}"))?;
    if !holds_typed(&held) {
        return Err(format!(
            "{EDITED} holds {held:?} where {TYPED:?} was typed; the screen:\n{screen}"
        ));
    }
    Ok(format!(
        "edit: opened {EDITED} in a {GRID_COLS}x{GRID_ROWS} pty, typed {TYPED:?}, wrote it \
         with :wq and the session quit; the file holds the text"
    ))
}

/// Every file and link under `root`, as paths relative to it written with
/// `/`, sorted.
fn files_under(root: &Path) -> std::io::Result<Vec<String>> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else if let Ok(relative) = path.strip_prefix(root) {
                let parts: Vec<String> = relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect();
                found.push(parts.join("/"));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Whether `file`, relative to the bundle's top folder, is part of
/// [`LAYOUT`].
#[must_use]
pub fn in_layout(file: &str) -> bool {
    LAYOUT.iter().any(|entry| {
        if entry.ends_with('/') {
            file.starts_with(entry)
        } else {
            file == exe(entry)
        }
    }) || engine_sibling(file)
}

/// The programs and libraries the engine keeps beside its binary on
/// Windows, which `scripts/package-bundle.sh` copies with it.
fn engine_sibling(file: &str) -> bool {
    cfg!(windows)
        && file.strip_prefix("libexec/view/").is_some_and(|name| {
            !name.contains('/')
                && Path::new(name).extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("dll") || ext.eq_ignore_ascii_case("exe")
                })
        })
}

/// Holds the installed tree to [`LAYOUT`] and to the tree the archive
/// unpacked to before anything ran.
///
/// # Errors
///
/// The files outside the layout, or the files the run added or removed.
pub fn check_layout(root: &Path, before: &[String], after: &[String]) -> Result<String, String> {
    let outside: Vec<&String> = after.iter().filter(|file| !in_layout(file)).collect();
    if !outside.is_empty() {
        return Err(format!(
            "{} files under {} sit outside the layout README.md prints: {outside:?}",
            outside.len(),
            root.display()
        ));
    }
    let added: Vec<&String> = after.iter().filter(|file| !before.contains(file)).collect();
    let removed: Vec<&String> = before.iter().filter(|file| !after.contains(file)).collect();
    if !added.is_empty() || !removed.is_empty() {
        return Err(format!(
            "the run changed the installed tree under {}: added {added:?}, removed {removed:?}",
            root.display()
        ));
    }
    Ok(format!(
        "layout: {} files under {}, each inside the layout README.md prints, and the run \
         added and removed none",
        after.len(),
        root.display()
    ))
}

/// The line naming every file the run left under HOME, the temporary and
/// the runtime folder, and in the work folder besides the edited file.
fn writes(folders: &Folders) -> std::io::Result<String> {
    let mut written = Vec::new();
    for dir in [&folders.home, &folders.tmp, &folders.runtime] {
        let name = dir
            .file_name()
            .map(OsStr::to_string_lossy)
            .unwrap_or_default()
            .into_owned();
        written.extend(
            files_under(dir)?
                .into_iter()
                .map(|file| format!("{name}/{file}")),
        );
    }
    let beside: Vec<String> = files_under(&folders.work)?
        .into_iter()
        .filter(|file| file != EDITED)
        .collect();
    Ok(format!(
        "writes: the run left {} files under HOME, the temporary and the runtime folder: \
         {}; and {} files in the work folder besides {EDITED}{}{}",
        written.len(),
        written.join(", "),
        beside.len(),
        if beside.is_empty() { "" } else { ": " },
        beside.join(", ")
    ))
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn a_skipped_signature_is_printed_as_skipped() {
        let options = Options {
            artifact: PathBuf::from("view-local.tar.gz"),
            unsigned: true,
            identity: release_identity(),
            this_machine_only: false,
        };
        assert_eq!(
            signature(&options, Path::new("logs")).unwrap(),
            "signature: skipped (local bundle)"
        );
    }

    #[test]
    fn an_unsigned_archive_checked_for_a_signature_fails_naming_the_flag() {
        let scratch = view_test_support::ScratchDir::new("install-unsigned").unwrap();
        let artifact = scratch.join("view-local.tar.gz");
        std::fs::write(&artifact, b"").unwrap();
        let options = Options {
            artifact,
            unsigned: false,
            identity: release_identity(),
            this_machine_only: false,
        };
        let failure = signature(&options, &scratch).unwrap_err();
        assert_eq!(failure.check, Check::Signature);
        assert!(failure.detail.contains(".sig"), "{failure}");
        assert!(failure.detail.contains("--unsigned"), "{failure}");
    }

    #[test]
    fn the_release_identity_is_this_repositorys_release_workflow_on_a_tag() {
        let identity = release_identity();
        assert!(identity.starts_with("^https://github\\.com/"), "{identity}");
        assert!(
            identity.ends_with("/\\.github/workflows/release\\.yml@refs/tags/"),
            "{identity}"
        );
    }

    #[test]
    fn a_binary_that_cannot_start_fails_at_the_version_step_by_name() {
        let scratch = view_test_support::ScratchDir::new("install-no-start").unwrap();
        let view = scratch.join(exe("view"));
        // an empty file with no mode that would let it run
        std::fs::write(&view, b"").unwrap();
        let err = version(&view, &[], &scratch, &scratch).unwrap_err();
        assert!(err.contains("--version"), "{err}");
        assert!(err.contains(&view.display().to_string()), "{err}");
    }

    #[test]
    fn the_layout_holds_what_the_bundle_script_stages_and_nothing_else() {
        let exe_suffix = std::env::consts::EXE_SUFFIX;
        for inside in [
            format!("bin/view{exe_suffix}"),
            format!("libexec/view/nvim{exe_suffix}"),
            "libexec/view/share/nvim/runtime/filetype.lua".to_owned(),
            "libexec/view/share/nvim/runtime/parser/c.so".to_owned(),
            "libexec/view/adapters/claude-agent-acp-0.81.2.tgz".to_owned(),
        ] {
            assert!(in_layout(&inside), "{inside}");
        }
        for outside in [
            "bin/nvim",
            "bin/view.bak",
            "libexec/view/share/man/man1/nvim.1",
            "libexec/view/lib/nvim/parser/c.so",
            "README",
        ] {
            assert!(!in_layout(outside), "{outside}");
        }
    }

    #[test]
    fn a_file_the_run_added_or_outside_the_layout_fails_the_layout_step() {
        let root = Path::new("/i/view");
        let before = vec![format!("bin/view{}", std::env::consts::EXE_SUFFIX)];
        let line = check_layout(root, &before, &before).unwrap();
        assert!(line.starts_with("layout: 1 files"), "{line}");
        let mut grown = before.clone();
        grown.push("libexec/view/share/nvim/runtime/new.lua".to_owned());
        let err = check_layout(root, &before, &grown).unwrap_err();
        assert!(err.contains("new.lua"), "{err}");
        let stray = vec!["notes.txt".to_owned()];
        let err = check_layout(root, &stray, &stray).unwrap_err();
        assert!(err.contains("notes.txt"), "{err}");
    }

    /// `README.md` prints the archive's tree, and [`LAYOUT`] is that tree's
    /// leaves.
    #[test]
    fn the_readme_prints_the_layout_the_harness_holds_a_bundle_to() {
        let readme =
            std::fs::read_to_string(crate::fixture::workspace_root().join("README.md")).unwrap();
        let start = readme
            .find("├── bin/view")
            .expect("README.md prints the archive's tree");
        let block = &readme[readme[..start].rfind('\n').unwrap() + 1..];
        let block = &block[..block.find("```").unwrap()];
        let mut open: Vec<(usize, String)> = Vec::new();
        let mut paths: Vec<String> = Vec::new();
        for line in block.lines() {
            let name_at = line
                .char_indices()
                .find(|(_, c)| !matches!(c, ' ' | '│' | '├' | '└' | '─'))
                .map_or(line.len(), |(at, _)| at);
            let depth = line[..name_at].chars().count() / 4;
            let name = line[name_at..].trim();
            if name.is_empty() {
                continue;
            }
            while open.last().is_some_and(|(at, _)| *at >= depth) {
                open.pop();
            }
            let parent = open.last().map_or("", |(_, path)| path.as_str());
            let path = format!("{parent}{name}");
            paths.push(path.clone());
            if name.ends_with('/') {
                open.push((depth, path));
            }
        }
        let leaves: Vec<&str> = paths
            .iter()
            .filter(|path| {
                !paths
                    .iter()
                    .any(|other| other != *path && other.starts_with(path.as_str()))
            })
            .map(String::as_str)
            .collect();
        assert_eq!(leaves, LAYOUT, "README.md's tree and LAYOUT disagree");
    }

    #[test]
    fn the_edited_file_holds_the_line_with_one_line_ending_of_either_kind() {
        assert!(holds_typed(&format!("{TYPED}\n")));
        assert!(holds_typed(&format!("{TYPED}\r\n")));
        assert!(!holds_typed(&format!("{TYPED}\n\n")));
        assert!(!holds_typed(&format!("{TYPED}\r\n\r\n")));
        assert!(!holds_typed(TYPED));
    }

    #[test]
    fn a_link_at_the_top_of_the_archive_is_refused_by_name() {
        let scratch = view_test_support::ScratchDir::new("install-top-link").unwrap();
        let prefix = scratch.join("prefix");
        let elsewhere = scratch.join("elsewhere");
        std::fs::create_dir(&prefix).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&elsewhere, prefix.join("view")).unwrap();
        // a junction, the link to a folder an account needs no privilege
        // to make
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(prefix.join("view"))
                .arg(&elsewhere)
                .output()
                .unwrap();
            assert!(
                made.status.success(),
                "{}",
                String::from_utf8_lossy(&made.stderr)
            );
        }
        let err = top_folder(&prefix).unwrap_err();
        assert!(err.contains("symbolic link"), "{err}");
        #[cfg(unix)]
        std::fs::remove_file(prefix.join("view")).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(prefix.join("view")).unwrap();
        std::fs::create_dir(prefix.join("view")).unwrap();
        assert!(top_folder(&prefix).unwrap().ends_with("view"));
    }

    /// A tree with the layout's files in it, none of them runnable.
    fn planted_bundle(scratch: &Path) -> PathBuf {
        let root = scratch.join("view");
        let runtime = root.join("libexec/view/share/nvim/runtime");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::write(root.join("bin").join(exe("view")), b"").unwrap();
        std::fs::write(root.join("libexec/view").join(exe("nvim")), b"").unwrap();
        std::fs::write(runtime.join("filetype.lua"), b"").unwrap();
        root
    }

    #[test]
    fn a_bundle_holding_what_a_person_needs_passes_without_an_adapter() {
        let scratch = view_test_support::ScratchDir::new("install-holds").unwrap();
        let root = planted_bundle(&scratch).canonicalize().unwrap();
        let (line, engine) = check_holds(&root).unwrap();
        // resolved, since view names the editor without the `\\?\` prefix
        // a resolved root carries on Windows
        assert_eq!(
            engine.canonicalize().unwrap(),
            root.join("libexec/view").join(exe("nvim"))
        );
        assert!(line.contains("a runtime of 1 files"), "{line}");
        assert!(line.contains("no adapter folder"), "{line}");
    }

    /// A bundle unpacked under a folder whose name holds a character the
    /// editor reads as a wildcard fails the layout with view's own refusal,
    /// naming that folder.
    #[test]
    fn a_bundle_in_a_folder_the_editor_cannot_read_fails_the_layout_naming_it() {
        let scratch = view_test_support::ScratchDir::new("install-pattern").unwrap();
        let named = scratch.join("Tools [x64]");
        let root = planted_bundle(&named);
        let err = check_holds(&root).unwrap_err();
        assert!(err.contains(&named.display().to_string()), "{err}");
        assert!(err.contains("`[`"), "{err}");
    }

    #[test]
    fn a_bundle_missing_its_binary_editor_or_runtime_fails_the_layout_naming_it() {
        let scratch = view_test_support::ScratchDir::new("install-holds-not").unwrap();
        let root = planted_bundle(&scratch);
        let view = root.join("bin").join(exe("view"));
        std::fs::remove_file(&view).unwrap();
        let err = check_holds(&root).unwrap_err();
        assert!(err.contains(&format!("no bin/{}", exe("view"))), "{err}");
        std::fs::write(&view, b"").unwrap();

        let nvim = root.join("libexec/view").join(exe("nvim"));
        std::fs::remove_file(&nvim).unwrap();
        let err = check_holds(&root).unwrap_err();
        assert!(
            err.contains(&format!("no libexec/view/{}", exe("nvim"))),
            "{err}"
        );
        std::fs::write(&nvim, b"").unwrap();

        let runtime = root.join("libexec/view/share/nvim/runtime");
        std::fs::remove_file(runtime.join("filetype.lua")).unwrap();
        let err = check_holds(&root).unwrap_err();
        assert!(err.contains("is empty"), "{err}");
        std::fs::remove_dir(&runtime).unwrap();
        let err = check_holds(&root).unwrap_err();
        assert!(err.contains("no libexec/view/share/nvim/runtime/"), "{err}");
    }

    #[test]
    fn the_writes_line_lists_what_the_run_left_and_what_sits_beside_the_edited_file() {
        let scratch = view_test_support::ScratchDir::new("install-writes").unwrap();
        let folders = Folders::create(&scratch).unwrap();
        std::fs::write(folders.home.join("state"), b"").unwrap();
        std::fs::write(folders.work.join(EDITED), b"").unwrap();
        std::fs::write(folders.work.join(".note.txt.swp"), b"").unwrap();
        let line = writes(&folders).unwrap();
        assert_eq!(
            line,
            "writes: the run left 1 files under HOME, the temporary and the runtime folder: \
             home/state; and 1 files in the work folder besides note.txt: .note.txt.swp"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_doctor_that_exits_with_neither_verdict_fails_with_its_own_reason() {
        let scratch = view_test_support::ScratchDir::new("install-doctor-reason").unwrap();
        // sh runs the word doctor as the script of that name in the working
        // folder; a system tool's own failure code varies by system, and BSD
        // ls exits 1 for a missing file, which reads as a verdict
        std::fs::write(
            scratch.join("doctor"),
            "echo 'no report from this stand-in' >&2\nexit 2\n",
        )
        .unwrap();
        let err = doctor(
            Path::new("/bin/sh"),
            &system_env(&scratch),
            &scratch,
            &[],
            &scratch,
        )
        .unwrap_err();
        assert!(err.contains("view doctor exited 2"), "{err}");
        assert!(err.contains("no report from this stand-in"), "{err}");
    }

    #[cfg(unix)]
    fn system_env(scratch: &Path) -> Vec<(OsString, OsString)> {
        vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), scratch.as_os_str().to_owned()),
        ]
    }

    #[cfg(unix)]
    #[test]
    fn a_session_that_never_writes_the_file_fails_at_the_edit_step_with_its_screen() {
        let scratch = view_test_support::ScratchDir::new("install-no-write").unwrap();
        // cat names the file it cannot open, so the screen shows the name,
        // takes the keys and writes nothing
        let err = edit(
            Path::new("/bin/cat"),
            &system_env(&scratch),
            &scratch,
            EditBounds {
                draw: Duration::from_secs(10),
                exit: Duration::from_secs(10),
            },
        )
        .unwrap_err();
        // whichever of the keystroke write and the exit fails first, the
        // failure carries the screen
        assert!(err.contains("the screen:"), "{err}");
        assert!(err.contains("note.txt"), "{err}");
        assert!(err.contains("No such file"), "{err}");
        assert!(!scratch.join(EDITED).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_session_that_never_draws_fails_at_the_draw_bound_with_its_screen() {
        let scratch = view_test_support::ScratchDir::new("install-no-draw").unwrap();
        std::fs::write(scratch.join(EDITED), b"").unwrap();
        // cat prints an empty file and exits, so nothing naming it is drawn
        let err = edit(
            Path::new("/bin/cat"),
            &system_env(&scratch),
            &scratch,
            EditBounds {
                draw: Duration::from_secs(2),
                exit: Duration::from_secs(2),
            },
        )
        .unwrap_err();
        assert!(err.contains("nothing naming note.txt was drawn"), "{err}");
        assert!(err.contains("the screen"), "{err}");
    }
}
