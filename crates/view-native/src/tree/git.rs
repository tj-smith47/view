//! The tree sidebar's git-status refresh: shells out to
//! `git status --porcelain=v2` on `root`, off the loop, and collapses each
//! reported entry down to the single [`GitMark`] a tree row can carry as a
//! letter, beside the [`GitIcons`] set it draws as glyphs, which keeps the
//! staged and unstaged halves of the `XY` code apart.
//!
//! Shelling out rather than depending on a git library: `git`'s own
//! porcelain v2 output is a stable, documented wire format this module owns
//! the parsing of end to end, while a library dependency would need to
//! track upstream's own status-computation semantics release over release.
//! `git` absent from `PATH`, or `root` not
//! sitting inside a repository, both degrade to an empty result rather than
//! an error -- the tree renders undecorated either way, never blocked on
//! git being installed.
//!
//! # `XY` code collapsing
//!
//! `--porcelain=v2` reports a staged (`X`) and unstaged (`Y`) status
//! character per changed entry. This module shows the change closest to
//! what the editor displays: the unstaged character when it names one,
//! falling back to the staged character otherwise. `A`/`D`/`R`/`C` map onto
//! their like-named [`GitMark`]; `M` and `T` (a type change, e.g. a file
//! becoming a symlink) both read as [`GitMark::Modified`] -- a tree row has
//! no glyph of its own for "type changed", and folding it into "modified"
//! still tells a user the entry needs a look rather than hiding it. Type-2
//! (renamed/copied) lines carry the same `XY` shape and reuse the same
//! mapping; type-`u` (unmerged) lines always map to
//! [`GitMark::Conflicted`] regardless of their own `XY`, since porcelain v2
//! reserves that line type for the conflict states themselves.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use view_core::native::tree::GitEntry;
use view_core::native::views::{GitIcons, GitMark};

/// How long a `git status` child is given before this module gives up on it
/// and reports a timeout rather than blocking forever. Matches
/// `view-oracle::compat::PROBE_TIMEOUT`, the repo's existing precedent for
/// bounding a child process -- reimplemented locally rather than imported,
/// since `view-native` cannot depend on `view-oracle` (dependency direction:
/// `core <- surface <- {native, ai}`). A wedged `git` (a stale index lock, a
/// network-backed credential helper hanging, ...) must still surface as a
/// bounded failure: `TreeState::apply_git` is the only clearer of
/// `git_refresh_in_flight`, so a `status` call that never returns would
/// otherwise freeze the sidebar's git decorations for the rest of the
/// session.
const GIT_STATUS_TIMEOUT: Duration = Duration::from_secs(10);

/// Refreshes `root`'s git status. An empty result is not an error: it is
/// what a clean tree, a tree outside any repository, and a tree with `git`
/// absent from `PATH` all report identically -- see this module's own doc.
/// A wedged `git` also degrades to empty here; a caller that must tell that
/// case apart from the others wants [`status_bounded`] instead.
#[must_use]
pub fn status(root: &Path) -> Vec<GitEntry> {
    status_bounded(root).0
}

/// [`status`], plus a second element that is `true` when the `git` child
/// was killed for outliving [`GIT_STATUS_TIMEOUT`] rather than exiting on
/// its own -- the one case among this module's empty-result degrades that a
/// caller may want to surface to the user instead of rendering identically
/// to "nothing to decorate".
#[must_use]
pub fn status_bounded(root: &Path) -> (Vec<GitEntry>, bool) {
    status_bounded_with(root, Path::new("git"), GIT_STATUS_TIMEOUT)
}

/// [`status_bounded`]'s degrade, taking the program and the deadline so a
/// test can prove the mapping itself: every failure [`run_git_status`] names
/// -- a `git` nothing resolves, one the kernel refuses to exec, a `fork` a
/// memory-pressed host declines -- reaches a caller as the same empty,
/// untimed-out result a clean tree reports, since the tree renders
/// undecorated either way.
fn status_bounded_with(root: &Path, program: &Path, timeout: Duration) -> (Vec<GitEntry>, bool) {
    #[cfg(windows)]
    keep_the_file_watcher_outside_view(root, program, timeout);
    run_git_status(root, program, timeout).unwrap_or((Vec::new(), false))
}

/// A `git` command run in `root` with `args` after its global options, its
/// standard input empty and its standard output piped.
fn git_in(root: &Path, program: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        // a refresh write is optional to `git status`, and a status killed
        // at the deadline, or killed with view, while holding `index.lock`
        // leaves the lock behind in the user's repository
        .arg("--no-optional-locks")
        .args(args);
    cmd
}

/// The repositories whose file-watching daemon has been seen to, keyed by
/// [`repository_key`].
#[cfg(windows)]
static FILE_WATCHER_SEEN: std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Starts git's file-watching daemon for `root` where `core.fsmonitor` asks
/// for one and none is running, as a process outside view's jobs.
///
/// A `git status` that finds the setting on and no daemon starts one
/// itself, and Git for Windows starts it inside the status's own job. The
/// daemon a status view runs started would then end with the status at its
/// deadline, and with view when view exits, and the user's next git would
/// start it again cold.
///
/// The setting, the daemon's status and the start run once per repository
/// per session, and the start is waited on until `timeout` at most. A
/// daemon that ends later is started again by the user's next git, as it
/// would be from a shell.
#[cfg(windows)]
fn keep_the_file_watcher_outside_view(root: &Path, program: &Path, timeout: Duration) {
    // outside the lock: canonicalize and the `.git` probes can block on a slow drive
    let key = repository_key(root);
    let first = FILE_WATCHER_SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key);
    if !first {
        return;
    }
    let set = git_answer(
        root,
        program,
        timeout,
        &["config", "--type=bool", "--get", "core.fsmonitor"],
    )
    .is_some_and(|out| out.status.success() && out.stdout.trim_ascii() == b"true");
    let running = || {
        git_answer(root, program, timeout, &["fsmonitor--daemon", "status"])
            .is_some_and(|out| out.status.success())
    };
    if !set || running() {
        return;
    }
    let mut start = git_in(
        root,
        program,
        &["fsmonitor--daemon", "start", "--start-timeout=5"],
    );
    start.stdout(std::process::Stdio::null());
    // untied and in no job of view's, so the daemon it starts outlives view;
    // a starter still running at the deadline is left to finish on its own
    let Ok(mut starter) = start.spawn() else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while matches!(starter.try_wait(), Ok(None)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The canonical top level of the repository holding `root`: the nearest
/// directory at or above it that holds a `.git`, or `root` itself, canonical
/// where it can be, when none does. Every spelling of one repository maps to
/// one key: a subdirectory, another case of the same path, a junction.
#[cfg(windows)]
fn repository_key(root: &Path) -> std::path::PathBuf {
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let top = canonical
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf);
    top.unwrap_or(canonical)
}

/// What a short `git` query in `root` answered, run tied and in its own job
/// and ended at `timeout`. `None` where it could not run or did not finish.
#[cfg(windows)]
fn git_answer(
    root: &Path,
    program: &Path,
    timeout: Duration,
    args: &[&str],
) -> Option<std::process::Output> {
    let (child, group) = spawn_in_own_group(git_in(root, program, args)).ok()?;
    wait_with_timeout(child, timeout, |child| end_group(child, &group))
        .ok()
        .flatten()
}

/// `status`'s implementation, taking the program to run so a test can prove
/// both spawn-side degrades -- a `git` that is not installed, and one that
/// never exits -- without mutating the test process's own environment,
/// which every other test in the binary shares.
///
/// The program itself rather than a `PATH` override, because a `PATH`
/// override does not mean the same thing everywhere: Unix resolves the
/// child's program through the `PATH` the child is given, while Windows
/// falls back to the parent process's own, so an emptied `PATH` there
/// still finds the real `git` and proves nothing. A name nothing resolves
/// fails to spawn identically on every platform. `timeout` is injected
/// (rather than always [`GIT_STATUS_TIMEOUT`]) so a test can prove the
/// bound itself without waiting out the real production deadline.
///
/// The spawn's own `io::Error` travels out rather than folding into the
/// empty result [`status_bounded_with`] degrades it to: a `git` the kernel
/// refuses to exec and a `fork` a memory-pressed host declines are both
/// indistinguishable from a clean tree once the cause is dropped, so a test
/// that meant to prove one of them passes on the other, and a failure names
/// nothing. `std::io::Result` rather than an enum of this module's own,
/// since a payload only `cfg(test)` reads trips `dead_code` in the plain
/// lib build.
fn run_git_status(
    root: &Path,
    program: &Path,
    timeout: Duration,
) -> std::io::Result<(Vec<GitEntry>, bool)> {
    let cmd = git_in(
        root,
        program,
        &[
            "-c",
            "core.quotePath=false",
            "status",
            "--porcelain=v2",
            "--untracked-files=all",
            // scopes the report to `root` itself: without this, a `root` that
            // is not a repository's own top level (a subdirectory tree, or --
            // the case this module's own tests caught -- a scratch directory
            // that resolves upward to an unrelated enclosing repository) gets
            // back the WHOLE repository's status, with paths climbing back out
            // of `root` via `../` that can never match a `TreeEntry` this tree
            // ever lists
            "--",
            ".",
        ],
    );
    let (child, group) = spawn_in_own_group(cmd)?;
    let Some(output) = wait_with_timeout(child, timeout, |child| end_group(child, &group))? else {
        return Ok((Vec::new(), true));
    };
    match output.status.code() {
        // a directory outside any repository is `git`'s own 128, and every
        // other refusal it reports reads the same way here: nothing to
        // decorate
        Some(code) if code != 0 => return Ok((Vec::new(), false)),
        // no code at all is a signal, which is not `git` answering
        None => {
            return Err(std::io::Error::other(format!(
                "git did not exit on its own: {}",
                output.status
            )))
        }
        Some(_) => {}
    }
    let Ok(text) = String::from_utf8(output.stdout) else {
        return Ok((Vec::new(), false));
    };
    Ok((parse_porcelain_v2(&text), false))
}

/// How long the read of a `git` that exited on its own may run past the
/// deadline, so one that exits just before it keeps the output it wrote.
const READ_AFTER_EXIT: Duration = Duration::from_millis(100);

/// Every process a `git` child started, as one unit [`end_group`] ends:
/// the child's own process group on unix, a job object on Windows.
#[derive(Default)]
struct Group(#[cfg(windows)] Option<view_proc::ChildJob>);

/// Spawns `cmd` as the leader of a process group of its own, tied to this
/// process so it ends when view does.
///
/// The tie reaches the `git` itself. A process `git` started loses the
/// reader of the pipe it writes and the `git` that waits on it when the
/// tie fires.
#[cfg(not(windows))]
fn spawn_in_own_group(mut cmd: Command) -> std::io::Result<(Child, Group)> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    Ok((
        view_proc::spawn_tied_to_this_process(cmd)?,
        Group::default(),
    ))
}

/// Spawns `cmd` in a job object of its own, assigned before it runs and
/// nested in the job that ends with this process, so every process it
/// starts ends with view.
#[cfg(windows)]
fn spawn_in_own_group(cmd: Command) -> std::io::Result<(Child, Group)> {
    let (child, job) = view_proc::spawn_tied_in_own_job(cmd)?;
    Ok((child, Group(job)))
}

/// Kills every process in `child`'s group, `child` included.
///
/// `child` must not have been reaped: on unix the group id is its pid, and
/// a reaped pid can lead some other process's group.
fn end_group(child: &Child, group: &Group) {
    #[cfg(unix)]
    {
        let _ = group;
        let _ = rustix::process::kill_process_group(
            rustix::process::Pid::from_child(child),
            rustix::process::Signal::KILL,
        );
    }
    #[cfg(windows)]
    {
        let _ = child;
        if let Some(job) = &group.0 {
            let _ = job.terminate();
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (child, group);
}

/// Runs `child` to completion, polling rather than blocking, and ends it
/// with `end`, which ends every process in its group, if `timeout` elapses
/// first. Mirrors `view-oracle::compat::wait_with_timeout`'s own shape --
/// see that function's doc for why `stdout` is drained on a background
/// thread from the moment `child` is handed in, rather than read
/// synchronously after it exits.
///
/// The deadline also bounds the read after a normal exit, extended by
/// [`READ_AFTER_EXIT`]: a process `git` started can hold the pipe open after
/// `git` itself has exited, and its output is then reported as `None`, like
/// a kill at the deadline, with the group ended. Ending the group closes the
/// pipe, so neither path leaves a process or a drain thread behind.
///
/// `child` is reaped only after `end` has run, on both paths.
///
/// # Errors
///
/// A wait on `child` that fails. A failed look for its exit means its pid
/// may already be free for another process to take, so neither `end` nor a
/// kill is sent to it.
fn wait_with_timeout(
    mut child: Child,
    timeout: Duration,
    end: impl Fn(&Child),
) -> std::io::Result<Option<std::process::Output>> {
    let stdout_reader = child.stdout.take().and_then(spawn_pipe_drain);

    let deadline = Instant::now() + timeout;
    while !view_proc::exited_unreaped(&mut child)? {
        if Instant::now() >= deadline {
            end(&child);
            let _ = child.kill();
            let _ = view_proc::wait(&mut child);
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let read_until = deadline.max(Instant::now() + READ_AFTER_EXIT);
    let stdout = match stdout_reader {
        Some(chunks) => drained(&chunks, read_until),
        None => Some(Vec::new()),
    };
    let Some(stdout) = stdout else {
        end(&child);
        let _ = view_proc::wait(&mut child);
        return Ok(None);
    };
    let status = view_proc::wait(&mut child)?;
    Ok(Some(std::process::Output {
        status,
        stdout,
        stderr: Vec::new(),
    }))
}

/// Spawns a background thread that reads `pipe` and sends each chunk it
/// reads, then an empty chunk at end of file. The thread ends at the end of
/// file, or at the first send its receiver is no longer there for.
fn spawn_pipe_drain(
    mut pipe: impl Read + Send + 'static,
) -> Option<std::sync::mpsc::Receiver<Vec<u8>>> {
    let (chunks, receiver) = std::sync::mpsc::channel();
    crate::spawn_thread("view-git-drain", move || {
        let mut buf = vec![0; 64 * 1024];
        loop {
            let read = match pipe.read(&mut buf) {
                Ok(read) => read,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => 0,
            };
            if chunks.send(buf[..read].to_vec()).is_err() || read == 0 {
                break;
            }
        }
    })
    .ok()?;
    Some(receiver)
}

/// Everything [`spawn_pipe_drain`] read, or `None` when the end of file
/// does not arrive by `deadline` or the drain ended without reaching it.
fn drained(chunks: &std::sync::mpsc::Receiver<Vec<u8>>, deadline: Instant) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let chunk = chunks
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()?;
        if chunk.is_empty() {
            return Some(out);
        }
        out.extend_from_slice(&chunk);
    }
}

fn parse_porcelain_v2(text: &str) -> Vec<GitEntry> {
    text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<GitEntry> {
    match line.split(' ').next()? {
        "1" => parse_ordinary(line),
        "2" => parse_rename_or_copy(line),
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
/// rename/copy source separated by a tab.
fn parse_rename_or_copy(line: &str) -> Option<GitEntry> {
    let mut parts = line.splitn(10, ' ');
    parts.next()?; // "2"
    let xy = parts.next()?;
    for _ in 0..7 {
        parts.next()?; // sub, mH, mI, mW, hH, hI, X-score
    }
    let rest = parts.next()?;
    let path = rest.split('\t').next()?;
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
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn scratch(nonce: &str) -> std::path::PathBuf {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("tree-git-status-{}-{nonce}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create scratch root");
        root
    }

    /// A program a test runs is a committed file, never one the test writes:
    /// a sibling test's `fork` landing inside the write's open-descriptor
    /// window inherits the writable descriptor, and Linux then refuses the
    /// exec with `ETXTBSY`.
    fn fixture(name: &str) -> std::path::PathBuf {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/test-fixtures")
            .join(name)
            .canonicalize()
            .expect("the test fixtures are committed alongside the crate");
        assert!(path.is_file(), "{path:?} is not a file");
        path
    }

    fn git(root: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .current_dir(root)
            .args(args)
            .status()
            .expect("git is on PATH for this test's own setup");
        assert!(status.success(), "git {args:?} failed in {root:?}");
    }

    fn init_repo(root: &Path) {
        git(root, &["init", "-q"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["config", "user.name", "test"]);
    }

    #[test]
    fn a_clean_repo_reports_no_decorations() {
        let root = scratch("clean");
        init_repo(&root);
        std::fs::write(root.join("a.txt"), "one\n").expect("write a.txt");
        git(&root, &["add", "a.txt"]);
        git(&root, &["commit", "-q", "-m", "init"]);

        assert!(
            status(&root).is_empty(),
            "a clean tree must report no decorations"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn modified_added_and_untracked_entries_map_to_the_right_mark() {
        let root = scratch("mixed");
        init_repo(&root);
        std::fs::write(root.join("tracked.txt"), "one\n").expect("write tracked.txt");
        git(&root, &["add", "tracked.txt"]);
        git(&root, &["commit", "-q", "-m", "init"]);

        std::fs::write(root.join("tracked.txt"), "two\n").expect("modify tracked.txt");
        std::fs::write(root.join("staged.txt"), "new\n").expect("write staged.txt");
        git(&root, &["add", "staged.txt"]);
        std::fs::write(root.join("untracked.txt"), "new\n").expect("write untracked.txt");

        let entries = status(&root);
        let find = |name: &str| {
            entries
                .iter()
                .find(|e| e.path == std::path::Path::new(name))
                .unwrap_or_else(|| panic!("{name} missing from status: {entries:?}"))
        };
        assert_eq!(find("tracked.txt").mark, GitMark::Modified);
        assert_eq!(find("staged.txt").mark, GitMark::Added);
        assert_eq!(find("untracked.txt").mark, GitMark::Untracked);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_directory_outside_any_repository_reports_no_decorations_not_an_error() {
        let root = scratch("no-repo");
        std::fs::write(root.join("a.txt"), "one\n").expect("write a.txt");

        assert!(
            status(&root).is_empty(),
            "a directory with no git repository must degrade to no \
             decorations rather than erroring"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The falsifiable check the tree's git-decoration support exists to
    /// satisfy: with no `git` to run, the tree still lists files (proven
    /// separately by `tree::fs::scan`, which never shells out to git at
    /// all) with no decorations, rather than erroring or blocking. The
    /// repository is real and dirty, so anything short of a failed spawn
    /// would report a decoration here. See `run_git_status`'s doc for why
    /// the absence is a program nothing resolves rather than an emptied
    /// `PATH`.
    ///
    /// Both halves are asserted, because the empty result alone cannot tell
    /// a missing program from a `git` this host refused to exec for an
    /// unrelated reason: the kind names which one happened, and the degrade
    /// is read through the same function production calls.
    #[test]
    fn an_unrunnable_git_reports_no_decorations_not_an_error() {
        let root = scratch("no-git-on-path");
        init_repo(&root);
        std::fs::write(root.join("a.txt"), "one\n").expect("write a.txt");
        git(&root, &["add", "a.txt"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        std::fs::write(root.join("a.txt"), "two\n").expect("modify a.txt");

        let missing = Path::new("view-git-that-is-not-installed");
        let err = run_git_status(&root, missing, GIT_STATUS_TIMEOUT)
            .expect_err("a git that never started is a spawn failure, not a result");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound, "{err}");

        let (entries, timed_out) = status_bounded_with(&root, missing, GIT_STATUS_TIMEOUT);
        assert!(
            entries.is_empty(),
            "with no git to run the tree must report no decorations, not \
             an error: {entries:?}"
        );
        assert!(
            !timed_out,
            "a git that never started is a spawn failure, not a timeout"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The other spawn-side refusal, and the one the dropped cause used to
    /// render as a clean tree: a program the kernel will not exec while
    /// anyone holds a write descriptor on it. `target_os = "linux"` for the
    /// reason `view-engine`'s own `ETXTBSY` pin states -- macOS runs a `#!`
    /// script with a writer still holding it, so the premise is false there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_git_this_host_refuses_to_exec_is_named_as_that_refusal() {
        let root = scratch("busy-git");
        let program = root.join("git");
        std::fs::copy(fixture("fake-git-wedged"), &program).expect("copy the fixture");
        let _writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&program)
            .expect("hold a write descriptor open on the program");

        let err = run_git_status(&root, &program, GIT_STATUS_TIMEOUT)
            .expect_err("a program the kernel refuses to exec is not a clean tree");
        assert_eq!(err.kind(), std::io::ErrorKind::ExecutableFileBusy, "{err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The falsifiable check the deadline exists to satisfy: a `git` that
    /// never exits must not hang this module forever, or the sidebar's git
    /// decorations freeze for the rest of the session (`apply_git` is the
    /// only clearer of `git_refresh_in_flight`). A fake `git` -- the
    /// committed `fake-git-wedged` fixture, which sleeps well past a short
    /// injected timeout, handed to the status call outright as the program
    /// to run -- proves the call returns `(empty, true)` in bounded
    /// wall-clock time rather than blocking for the sleep's full duration.
    // The fake `git` this test spawns is a `#!/bin/sh` fixture: a
    // wedged-child bound is not a platform-specific property, but this
    // particular way of simulating one is, so the test is unix-only rather
    // than the bound it proves.
    #[cfg(unix)]
    #[test]
    fn a_wedged_git_is_killed_at_its_deadline_not_awaited_forever() {
        let root = scratch("wedged-git");

        // named outright rather than shadowed onto a `PATH`: the
        // environment stays untouched, so the fixture's own `sleep` and the
        // `/bin/sh` its shebang names resolve exactly as they always would
        let started = std::time::Instant::now();
        let (entries, timed_out) = run_git_status(
            &root,
            &fixture("fake-git-wedged"),
            Duration::from_millis(200),
        )
        .unwrap_or_else(|err| panic!("the wedged-git fixture must run: {err}"));
        let elapsed = started.elapsed();

        assert!(entries.is_empty(), "a killed child reports no decorations");
        assert!(timed_out, "outliving the deadline must report timed_out");
        assert!(
            elapsed < Duration::from_secs(2),
            "the wedged child must be killed near its 200ms deadline, not \
             awaited for its full 5s sleep: took {elapsed:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A process the status started that still holds stdout when the status
    /// ends does not hold the call past its deadline, whether the status is
    /// killed there or exits on its own first, and is ended with it. The
    /// fixture's grandchild sleeps far longer than the bound, so a read that
    /// waits for the pipe to close fails here.
    #[cfg(unix)]
    #[test]
    fn a_grandchild_holding_stdout_does_not_hold_the_call_past_its_deadline() {
        let _watchdog = view_test_support::watchdog();
        for exits_on_its_own in [false, true] {
            let root = scratch(if exits_on_its_own {
                "orphan-exits"
            } else {
                "orphan-killed"
            });
            if exits_on_its_own {
                std::fs::write(root.join("exit-now"), "").expect("write exit-now");
            }

            let started = Instant::now();
            let (_, timed_out) = run_git_status(
                &root,
                &fixture("fake-git-orphan"),
                Duration::from_millis(200),
            )
            .unwrap_or_else(|err| panic!("the orphan fixture must run: {err}"));
            let elapsed = started.elapsed();
            let grandchild = std::fs::read_to_string(root.join("grandchild.pid"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            let left_behind = !ended_within_deadline(&grandchild);
            if left_behind {
                let _ = std::process::Command::new("kill").arg(&grandchild).status();
            }

            assert!(
                !grandchild.is_empty(),
                "the fixture never started its grandchild, so this run shows \
                 nothing (exits on its own: {exits_on_its_own})"
            );
            assert!(
                timed_out,
                "output still open at the deadline reports a timeout \
                 (exits on its own: {exits_on_its_own})"
            );
            assert!(
                elapsed < view_test_support::host_deadline(Duration::from_secs(2)),
                "the call waited on the grandchild holding stdout past its \
                 200ms deadline: took {elapsed:?} (exits on its own: \
                 {exits_on_its_own})"
            );
            assert!(
                !left_behind,
                "the grandchild holding stdout outlived the call: the status \
                 must be ended with its whole process group (exits on its \
                 own: {exits_on_its_own})"
            );

            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// A status whose exit is seen only once its deadline has passed keeps
    /// the output it wrote: the call is handed a child that has already
    /// exited and a deadline that ends as it is entered, so the drain has
    /// read nothing when the exit is seen.
    #[cfg(unix)]
    #[test]
    fn a_status_exiting_at_its_deadline_keeps_its_output() {
        let _watchdog = view_test_support::watchdog();
        let child = Command::new("sh")
            .args(["-c", "printf kept"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh must run");
        assert!(
            ended_within_deadline(&child.id().to_string()),
            "the child never exited"
        );

        let output = wait_with_timeout(child, Duration::ZERO, |_| ())
            .expect("the wait must succeed")
            .expect("an exit seen at the deadline keeps its output");

        assert_eq!(output.stdout, b"kept");
    }

    /// The group is ended while the status that exited still holds its pid:
    /// once reaped, the pid and the group id it named can belong to another
    /// process. The leader exits at once and a member of its group holds
    /// stdout, so the read gives up and the group is ended.
    #[cfg(unix)]
    #[test]
    fn a_status_that_exited_is_reaped_only_after_its_group_is_ended() {
        let _watchdog = view_test_support::watchdog();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 &"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped());
        let (child, group) = spawn_in_own_group(cmd).expect("sh must run");
        let held = std::cell::Cell::new(None);

        let output = wait_with_timeout(child, Duration::from_millis(200), |child| {
            use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
            let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
            held.set(Some(
                waitid(WaitId::Pid(Pid::from_child(child)), options).is_ok_and(|s| s.is_some()),
            ));
            end_group(child, &group);
        })
        .expect("the wait must succeed");

        assert!(output.is_none(), "stdout held open reads as a timeout");
        assert_eq!(
            held.get(),
            Some(true),
            "the group was ended after the status was reaped (None: it was \
             never ended), when its pid was free for another process to take"
        );
    }

    /// A status whose exit cannot be looked for is reported as a failed
    /// wait and sent nothing: something else has reaped it, so its pid can
    /// name another process. Reaped here behind the `Child`'s back, which is
    /// what an inherited `SIG_IGN` for `SIGCHLD` has the kernel do.
    #[cfg(unix)]
    #[test]
    fn a_status_reaped_elsewhere_is_never_signalled() {
        use rustix::process::{waitpid, Pid, WaitOptions};

        let _watchdog = view_test_support::watchdog();
        let child = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh must run");
        waitpid(Some(Pid::from_child(&child)), WaitOptions::empty())
            .expect("the reap must succeed");
        let ended = std::cell::Cell::new(false);

        let result = wait_with_timeout(child, Duration::from_millis(200), |_| ended.set(true));

        assert!(
            result.is_err(),
            "a failed look reads as an error: {result:?}"
        );
        assert!(!ended.get(), "the group of a reaped pid was signalled");
    }

    /// Set on the re-executed copy of this binary that plays view being
    /// killed. Absent in an ordinary run, where [`the_intermediate_view`] is
    /// a no-op.
    const INTERMEDIATE: &str = "VIEW_TREE_GIT_INTERMEDIATE";

    /// The line the intermediate writes to stderr once its child runs.
    const PID_MARKER: &str = "tree-git child pid ";

    /// The view half of [`a_git_ends_when_view_is_killed`]: spawns a long
    /// child the way a status is spawned, reports its pid, and parks on a
    /// read of its own standard input that only its parent can end.
    #[test]
    fn the_intermediate_view() {
        use std::io::Write;

        if std::env::var_os(INTERMEDIATE).is_none() {
            return;
        }
        let mut cmd = if cfg!(windows) {
            let mut cmd = Command::new("ping");
            cmd.args(["-n", "300", "127.0.0.1"]);
            cmd
        } else {
            let mut cmd = Command::new("sleep");
            cmd.arg("300");
            cmd
        };
        cmd.stdout(std::process::Stdio::null());
        let (child, _group) = spawn_in_own_group(cmd).unwrap();
        let mut stderr = std::io::stderr();
        writeln!(stderr, "{PID_MARKER}{}", child.id()).unwrap();
        stderr.flush().unwrap();
        let _ = std::io::stdin().read(&mut [0_u8; 1]);
    }

    /// A status in flight when view is killed outright ends with it: no
    /// destructor runs and no deadline is left watching it.
    #[test]
    fn a_git_ends_when_view_is_killed() {
        use std::io::BufRead;

        let _watchdog = view_test_support::watchdog();
        let mut view = Command::new(std::env::current_exe().unwrap())
            .args([
                "tree::git::tests::the_intermediate_view",
                "--exact",
                "--nocapture",
            ])
            .env(INTERMEDIATE, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = std::io::BufReader::new(view.stderr.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix(PID_MARKER)?.trim().parse::<u32>().ok());
        let Some(pid) = pid else {
            let _ = view.kill();
            let _ = view.wait();
            panic!("the intermediate never reported its child");
        };
        let ran = view_test_support::pid_running(pid);

        view.kill().unwrap();
        view.wait().unwrap();
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(3));
        let mut outlived = view_test_support::pid_running(pid);
        while outlived && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            outlived = view_test_support::pid_running(pid);
        }
        if outlived {
            end_pid(pid);
        }

        assert!(ran, "the child was gone before view was killed");
        assert!(
            !outlived,
            "the child outlived the view that spawned it: a status must be \
             tied to view"
        );
    }

    /// Ends a process this test started through one it started, by pid.
    fn end_pid(pid: u32) {
        let mut kill = if cfg!(windows) {
            let mut kill = Command::new("taskkill");
            kill.args(["/F", "/PID", &pid.to_string()]);
            kill
        } else {
            let mut kill = Command::new("kill");
            kill.args(["-9", &pid.to_string()]);
            kill
        };
        let _ = kill
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    /// The pids of every `ping` whose count is `count`, which each case
    /// below makes unique to itself.
    #[cfg(windows)]
    fn pings(count: u32) -> Vec<u32> {
        pings_with(&format!("-n {count} "))
    }

    /// The pids of every `ping` whose command line holds `arg`.
    #[cfg(windows)]
    fn pings_with(arg: &str) -> Vec<u32> {
        let query = format!(
            "Get-CimInstance Win32_Process -Filter \"Name='ping.exe'\" | \
             Where-Object {{ $_.CommandLine -match '{arg}' }} | \
             ForEach-Object {{ $_.ProcessId }}"
        );
        let listing = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &query])
            .output()
            .expect("powershell must run");
        String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }

    /// A process a Windows status started is ended with it, whether it
    /// writes elsewhere while the status hangs, holds stdout while the status
    /// waits on it, or holds stdout after the status has exited. The
    /// fixture's child is a `ping` with a count unique to the case, seen
    /// running while the call waits and asserted gone once it returns.
    #[cfg(windows)]
    #[test]
    fn a_grandchild_of_a_windows_status_is_ended_with_it() {
        let program = fixture("fake-git-orphan.cmd");
        let mut failures = Vec::new();
        for (case, mode) in (0_u32..).zip(["console", "pipe", "exits"]) {
            // one per case: the three together take most of one bound on an
            // idle host
            let _watchdog = view_test_support::watchdog();
            let root = scratch(&format!("windows-orphan-{mode}"));
            let count = 600 + 3 * (std::process::id() % 3000) + case;
            std::fs::write(root.join("mode.txt"), mode).expect("write mode.txt");
            std::fs::write(root.join("pings.txt"), count.to_string()).expect("write pings.txt");

            let watching = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let seen = std::thread::spawn({
                let watching = std::sync::Arc::clone(&watching);
                move || {
                    while watching.load(std::sync::atomic::Ordering::Relaxed) {
                        if !pings(count).is_empty() {
                            return true;
                        }
                    }
                    false
                }
            });
            let result = run_git_status(
                &root,
                &program,
                view_test_support::host_deadline(Duration::from_secs(5)),
            );
            watching.store(false, std::sync::atomic::Ordering::Relaxed);
            let seen = seen.join().expect("the watcher thread");
            let left = pings(count);
            for pid in &left {
                end_pid(*pid);
            }

            match result {
                Ok((entries, true)) if entries.is_empty() => {}
                other => failures.push(format!(
                    "{mode}: expected no entries and a timeout, got {other:?}"
                )),
            }
            if !seen {
                failures.push(format!(
                    "{mode}: the fixture's child was never seen running, so \
                     this run shows nothing"
                ));
            }
            if !left.is_empty() {
                failures.push(format!(
                    "{mode}: the child the status started outlived the call: {left:?}"
                ));
            }

            let _ = std::fs::remove_dir_all(&root);
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Names the repository [`the_intermediate_status_reader`] reads, and
    /// makes it a no-op where unset.
    #[cfg(windows)]
    const STATUS_READER: &str = "VIEW_TREE_GIT_STATUS_READER";

    /// The view half of [`a_file_watcher_view_started_outlives_view`]: reads
    /// the repository's status the way the tree does, then exits.
    #[cfg(windows)]
    #[test]
    fn the_intermediate_status_reader() {
        let Some(root) = std::env::var_os(STATUS_READER) else {
            return;
        };
        let _ = status(Path::new(&root));
    }

    /// Whether git's file-watching daemon is watching `root`.
    #[cfg(windows)]
    fn file_watcher_running(root: &Path) -> bool {
        Command::new("git")
            .current_dir(root)
            .args(["fsmonitor--daemon", "status"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Stops the file-watching daemon in `root`, where one runs, and removes
    /// the repository.
    #[cfg(windows)]
    fn stop_file_watcher_and_remove(root: &Path) {
        let _ = Command::new("git")
            .current_dir(root)
            .args(["fsmonitor--daemon", "stop"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let _ = std::fs::remove_dir_all(root);
    }

    /// A repository with `core.fsmonitor` on keeps the daemon view's read
    /// started once view has exited. The read runs in a process of its own,
    /// since view exiting is what ends every job it holds.
    #[cfg(windows)]
    #[test]
    fn a_file_watcher_view_started_outlives_view() {
        let _watchdog = view_test_support::watchdog();
        let root = scratch("file-watcher-on");
        init_repo(&root);
        git(&root, &["config", "core.fsmonitor", "true"]);
        let before = file_watcher_running(&root);

        let read = Command::new(std::env::current_exe().unwrap())
            .args([
                "tree::git::tests::the_intermediate_status_reader",
                "--exact",
            ])
            .env(STATUS_READER, &root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        // a job ends its processes as the last handle to it closes, so a
        // daemon inside one is gone within moments of the reader exiting
        let survived = (0..10).all(|_| {
            std::thread::sleep(Duration::from_millis(100));
            file_watcher_running(&root)
        });
        stop_file_watcher_and_remove(&root);

        assert!(!before, "a daemon was watching the new repository already");
        assert!(read.success(), "the status reader failed: {read}");
        assert!(
            survived,
            "the file-watching daemon view's read started ended with view"
        );
    }

    /// A repository whose `core.fsmonitor` is off, or names a hook in place
    /// of git's own daemon, gets no daemon from a read.
    #[cfg(windows)]
    #[test]
    fn no_file_watcher_starts_where_the_setting_is_off() {
        let _watchdog = view_test_support::watchdog();
        let mut started = Vec::new();
        for (case, value) in ["false", "C:/nonexistent/fsmonitor-hook.sh"]
            .into_iter()
            .enumerate()
        {
            let root = scratch(&format!("file-watcher-off-{case}"));
            init_repo(&root);
            git(&root, &["config", "core.fsmonitor", value]);

            let _ = status(&root);
            if file_watcher_running(&root) {
                started.push(value);
            }
            stop_file_watcher_and_remove(&root);
        }
        assert!(
            started.is_empty(),
            "a read started a daemon these settings turn off: {started:?}"
        );
    }

    /// The lines of `root`'s `args.txt` naming `subcommand`, which
    /// `fake-git-fsmonitor.cmd` appends a line to per run.
    #[cfg(windows)]
    fn runs_of(root: &Path, subcommand: &str) -> usize {
        std::fs::read_to_string(root.join("args.txt"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(subcommand))
            .count()
    }

    /// A scratch directory standing as a repository's top level to
    /// `fake-git-fsmonitor.cmd`, so it is keyed apart from the repository
    /// the scratch directories sit in.
    #[cfg(windows)]
    fn fake_repo(nonce: &str) -> std::path::PathBuf {
        let root = scratch(nonce);
        std::fs::create_dir(root.join(".git")).expect("create .git");
        root
    }

    /// Two reads of a repository whose daemon is wanted and never comes up
    /// read the setting, look for the daemon and start it once between them.
    #[cfg(windows)]
    #[test]
    fn the_file_watcher_check_runs_once_per_repository() {
        let _watchdog = view_test_support::watchdog();
        let root = fake_repo("file-watcher-once");
        let program = fixture("fake-git-fsmonitor.cmd");
        let timeout = view_test_support::host_deadline(Duration::from_secs(5));

        let _ = status_bounded_with(&root, &program, timeout);
        let _ = status_bounded_with(&root, &program, timeout);
        let runs = [
            ("config", runs_of(&root, "config")),
            ("daemon status", runs_of(&root, "fsmonitor--daemon status")),
            ("daemon start", runs_of(&root, "fsmonitor--daemon start")),
            ("status", runs_of(&root, "--porcelain=v2")),
        ];
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(
            runs,
            [
                ("config", 1),
                ("daemon status", 1),
                ("daemon start", 1),
                ("status", 2)
            ]
        );
    }

    /// One repository read through a subdirectory, through another case of
    /// its root and through a directory junction to it reads the setting,
    /// looks for the daemon and starts it once between the three reads.
    #[cfg(windows)]
    #[test]
    fn the_file_watcher_check_runs_once_however_the_repository_is_spelled() {
        let _watchdog = view_test_support::watchdog();
        let root = fake_repo("file-watcher-spelled");
        let sub = root.join("sub");
        std::fs::create_dir(&sub).expect("create sub");
        let shouted = std::path::PathBuf::from(root.to_string_lossy().to_uppercase());
        assert_ne!(shouted, root, "the scratch path has no letters to recase");
        // mklink reads a `/` in a path as a switch, and the scratch path has them
        let backslashed = |p: &Path| p.to_string_lossy().replace('/', "\\");
        let junction = std::path::PathBuf::from(format!("{}-junction", backslashed(&root)));
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(backslashed(&root))
            .output()
            .expect("run mklink");
        assert!(made.status.success(), "mklink /J failed: {made:?}");
        let program = fixture("fake-git-fsmonitor.cmd");
        let timeout = view_test_support::host_deadline(Duration::from_secs(5));

        let _ = status_bounded_with(&sub, &program, timeout);
        let _ = status_bounded_with(&shouted, &program, timeout);
        let _ = status_bounded_with(&junction, &program, timeout);
        // rmdir on a junction removes the link and leaves its target alone
        let _ = std::fs::remove_dir(&junction);
        let runs_in_both = |subcommand| runs_of(&root, subcommand) + runs_of(&sub, subcommand);
        let runs = [
            ("config", runs_in_both("config")),
            ("daemon status", runs_in_both("fsmonitor--daemon status")),
            ("daemon start", runs_in_both("fsmonitor--daemon start")),
            ("status", runs_in_both("--porcelain=v2")),
        ];
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(
            runs,
            [
                ("config", 1),
                ("daemon status", 1),
                ("daemon start", 1),
                ("status", 3)
            ]
        );
    }

    /// A daemon start that never ends holds a read up to the read's own
    /// deadline and no longer. The fixture's ping ends on its own within a
    /// minute, so a run whose cleanup misses it leaves nothing for long.
    #[cfg(windows)]
    #[test]
    fn a_file_watcher_start_that_never_ends_does_not_hold_the_read() {
        let _watchdog = view_test_support::watchdog();
        let root = fake_repo("file-watcher-hangs");
        let size = 1000 + std::process::id() % 60_000;
        std::fs::write(root.join("pings.txt"), size.to_string()).expect("write pings.txt");
        let program = fixture("fake-git-fsmonitor.cmd");
        let timeout = view_test_support::host_deadline(Duration::from_secs(2));

        let began = Instant::now();
        let (entries, timed_out) = status_bounded_with(&root, &program, timeout);
        let took = began.elapsed();
        let hung = pings_with(&format!("-l {size} "));
        for pid in &hung {
            end_pid(*pid);
        }
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            !hung.is_empty(),
            "the fixture's start was not running at the deadline, so this \
             run shows nothing"
        );
        assert!(entries.is_empty() && !timed_out, "{entries:?} {timed_out}");
        assert!(
            took < timeout * 2,
            "the read took {took:?} against a {timeout:?} deadline"
        );
    }

    /// Whether the process `pid` names has stopped running by the host
    /// deadline. An empty `pid` names none.
    #[cfg(unix)]
    fn ended_within_deadline(pid: &str) -> bool {
        let Ok(pid) = pid.parse::<u32>() else {
            return true;
        };
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(2));
        while view_test_support::pid_running(pid) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// Waits for `path` to exist, for as long as `host_deadline` allows a
    /// process this test does not own to create it.
    #[cfg(unix)]
    fn wait_for_file(path: &Path) -> bool {
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        while !path.exists() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// A status killed at its deadline leaves the user's repository
    /// committable. The status is parked inside the window where git holds
    /// `index.lock` by construction: the outer repository holds a submodule
    /// whose stat-dirty file runs a clean filter that waits on a gate, and
    /// git only reaches a submodule's own status after it takes the outer
    /// lock. Without `--no-optional-locks` the kill leaves the lock behind.
    /// The parked filter is ended with the status.
    #[cfg(unix)]
    #[test]
    fn a_status_killed_at_its_deadline_leaves_no_index_lock_behind() {
        let _watchdog = view_test_support::watchdog();
        let root = scratch("killed-holding-lock");
        let sub = root.join("sub");
        let parked = root.join("parked");
        let gate = root.join("gate");
        std::fs::create_dir_all(&sub).expect("create the submodule");
        init_repo(&root);
        init_repo(&sub);
        std::fs::write(sub.join("a.txt"), "one\n").expect("write a.txt");
        git(&sub, &["add", "a.txt"]);
        git(&sub, &["commit", "-q", "-m", "init"]);
        git(&root, &["-c", "advice.addEmbeddedRepo=false", "add", "sub"]);
        git(&root, &["commit", "-q", "-m", "init"]);

        // the pid is renamed into place so a reader never sees the file
        // before it holds the pid
        let filter = format!(
            "echo $$ > '{parked}.tmp'; mv '{parked}.tmp' '{parked}'; \
             while [ ! -e '{}' ]; do sleep 0.02; done; cat",
            gate.display(),
            parked = parked.display(),
        );
        git(&sub, &["config", "filter.park.clean", &filter]);
        std::fs::write(sub.join(".gitattributes"), "a.txt filter=park\n")
            .expect("write .gitattributes");
        // the same size at another mtime is what makes git re-read the
        // content through the filter
        std::fs::File::options()
            .write(true)
            .open(sub.join("a.txt"))
            .and_then(|file| file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(86_400)))
            .expect("move a.txt's mtime");

        let (_, timed_out) = run_git_status(
            &root,
            Path::new("git"),
            view_test_support::host_deadline(Duration::from_secs(2)),
        )
        .unwrap_or_else(|err| panic!("git must run: {err}"));
        let reached_the_submodule = wait_for_file(&parked);
        let lock_left = root.join(".git/index.lock").exists();
        let sub_lock_left = sub.join(".git/index.lock").exists();
        let filter_pid = std::fs::read_to_string(&parked).unwrap_or_default();
        let filter_ended = ended_within_deadline(filter_pid.trim());
        std::fs::write(&gate, "").expect("open the gate");

        assert!(
            timed_out,
            "the parked status must be killed at its deadline"
        );
        assert!(
            reached_the_submodule,
            "the status never reached the submodule, so it was killed \
             before it took the outer lock and this run shows nothing"
        );
        assert!(
            !lock_left,
            "a status killed at its deadline left .git/index.lock in the \
             repository, which blocks every commit until it is removed"
        );
        assert!(
            !sub_lock_left,
            "the submodule's own status left its index.lock behind"
        );
        assert!(
            !filter_pid.trim().is_empty(),
            "the filter never wrote its pid, so this run shows nothing"
        );
        assert!(
            filter_ended,
            "the filter the status started outlived it: the status must be \
             ended with its whole process group"
        );

        let _ = std::fs::remove_dir_all(&root);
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
        use view_core::native::views::GitIcon;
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
