//! The far listing and the far git status, run by a local nvim standing in
//! for the far one: the chunk is the same text whichever host runs it.
//!
//! What a real far host can do that this stand-in cannot: run a different
//! `find` or `git` than this host's (BSD `find`, an old git), hold a tree
//! large enough that the listing takes longer than the bound, or answer
//! across a link slow enough to reorder nothing here. The missing root and a
//! host with no git are reproduced here, the second by emptying the editor's
//! `PATH` down to a scratch directory of links.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use rmpv::Value;
use view_core::msg::Msg;
use view_core::native::tree::{entries_from_paths, GitEntry};
use view_core::native::views::GitMark;
use view_engine::process::{Engine, EngineConfig};
use view_engine::{DamagePump, SinkCutover};
use view_test_support::ScratchDir;

/// The base of the wait for a listing or a status to come back.
const WAIT: Duration = Duration::from_secs(20);

/// The bound a listing runs under when a test sets its cap.
const BOUND: Duration = Duration::from_secs(10);

/// The bound a test sets to see a program ended at it.
const SHORT: Duration = Duration::from_millis(200);

/// A spawned editor with its pump running, ended on drop.
struct Live {
    engine: Engine,
    rx: Receiver<Msg>,
    _pump: (DamagePump, SinkCutover),
}

fn live() -> Live {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(4096);
    let pump = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    Live {
        engine,
        rx,
        _pump: pump,
    }
}

impl Live {
    fn lua(&self, chunk: &str, args: Vec<Value>) -> Value {
        self.engine
            .handle
            .request(
                "nvim_exec_lua",
                vec![Value::from(chunk), Value::Array(args)],
            )
            .unwrap()
    }

    /// Points the editor's own `PATH`, and so every program it starts, at
    /// `dir` alone.
    fn path_only(&self, dir: &Path) {
        self.lua(
            "vim.env.PATH = ...",
            vec![Value::from(dir.to_str().unwrap())],
        );
    }

    fn listing(&self, generation: u64) -> (String, Vec<(String, bool)>, bool) {
        self.listing_within(generation, WAIT)
    }

    fn listing_within(
        &self,
        generation: u64,
        base: Duration,
    ) -> (String, Vec<(String, bool)>, bool) {
        let deadline = Instant::now() + view_test_support::host_deadline(base);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Msg::FarTreeListing {
                    generation: g,
                    root,
                    paths,
                    truncated,
                }) if g == generation => return (root, paths, truncated),
                Ok(_) => {}
                Err(e) => panic!("no listing for generation {generation}: {e}"),
            }
        }
    }

    fn status(&self, generation: u64) -> (Vec<GitEntry>, bool) {
        self.status_within(generation, WAIT)
    }

    fn status_within(&self, generation: u64, base: Duration) -> (Vec<GitEntry>, bool) {
        let deadline = Instant::now() + view_test_support::host_deadline(base);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Msg::TreeGitResult {
                    generation: g,
                    status,
                    timed_out,
                }) if g == generation => return (status, timed_out),
                Ok(_) => {}
                Err(e) => panic!("no status for generation {generation}: {e}"),
            }
        }
    }
}

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(root)
        .args(args)
        .status()
        .expect("git is on PATH for this test's own setup");
    assert!(status.success(), "git {args:?} failed in {root:?}");
}

fn repo(root: &Path) {
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["config", "user.name", "test"]);
}

fn write(root: &Path, rel: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "one\n").unwrap();
}

fn root_str(root: &Path) -> &str {
    root.to_str().unwrap()
}

fn sorted(mut paths: Vec<(String, bool)>) -> Vec<(String, bool)> {
    paths.sort();
    paths
}

/// `paths` without the `.git` folder and what the listing gives of it.
fn outside_git_dir(paths: Vec<(String, bool)>) -> Vec<(String, bool)> {
    paths
        .into_iter()
        .filter(|(p, _)| p != ".git" && !p.starts_with(".git/"))
        .collect()
}

fn pairs(listed: &[(&str, bool)]) -> Vec<(String, bool)> {
    sorted(listed.iter().map(|(p, d)| ((*p).to_owned(), *d)).collect())
}

/// Where this host's `name` lives, read off the test's own `PATH`.
fn host_program(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{name} is on this host's PATH"))
}

/// A directory holding a link per `(name, target)`, to stand as the whole
/// of a `PATH`.
fn bin(scratch: &Path, links: &[(&str, PathBuf)]) -> PathBuf {
    let dir = scratch.join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, target) in links {
        std::os::unix::fs::symlink(target, dir.join(name)).unwrap();
    }
    dir
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures")
        .join(name)
        .canonicalize()
        .expect("the test fixtures are committed alongside the crate")
}

#[test]
fn far_tree_lists_a_git_work_tree_without_ignored_files() {
    let scratch = ScratchDir::new("far-tree-git").unwrap();
    let root = scratch.path();
    repo(root);
    write(root, ".gitignore");
    std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    write(root, "src/main.rs");
    write(root, "ignored.txt");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "init"]);
    write(root, "new.txt");

    let live = live();
    live.engine.handle.list_far_tree(7, root_str(root)).unwrap();
    let (echoed, paths, truncated) = live.listing(7);

    assert_eq!(echoed, root_str(root));
    assert!(!truncated);
    assert_eq!(
        sorted(outside_git_dir(paths)),
        pairs(&[
            (".gitignore", false),
            ("new.txt", false),
            ("src/main.rs", false)
        ])
    );
}

#[test]
fn far_tree_outside_git_stops_at_the_cap() {
    let scratch = ScratchDir::new("far-tree-find").unwrap();
    let root = scratch.path();
    for i in 0..12 {
        write(root, &format!("sub/f{i:02}"));
    }
    std::fs::create_dir_all(root.join("empty")).unwrap();

    let live = live();
    live.engine
        .handle
        .list_far_tree_with(1, root_str(root), 5, BOUND)
        .unwrap();
    let (_, cut, truncated) = live.listing(1);
    assert!(truncated, "{cut:?}");
    assert_eq!(cut.len(), 5, "{cut:?}");

    live.engine.handle.list_far_tree(2, root_str(root)).unwrap();
    let (_, whole, truncated) = live.listing(2);
    assert!(!truncated);
    let mut expected = vec![("empty", true), ("sub", true)];
    let files: Vec<String> = (0..12).map(|i| format!("sub/f{i:02}")).collect();
    expected.extend(files.iter().map(|f| (f.as_str(), false)));
    assert_eq!(sorted(whole), pairs(&expected));
}

#[test]
fn far_tree_status_reports_porcelain_v2() {
    let scratch = ScratchDir::new("far-tree-status").unwrap();
    let root = scratch.path();
    repo(root);
    write(root, "a.txt");
    write(root, "b.txt");
    write(root, "dir with space/naïve.txt");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "init"]);
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    std::fs::write(root.join("dir with space/naïve.txt"), "two\n").unwrap();
    git(root, &["mv", "b.txt", "c.txt"]);
    write(root, "staged.rs");
    git(root, &["add", "staged.rs"]);
    write(root, "日本.txt");

    let live = live();
    live.engine
        .handle
        .far_git_status(3, root_str(root))
        .unwrap();
    let (status, timed_out) = live.status(3);

    assert!(!timed_out);
    let mut marks: Vec<(String, GitMark)> = status
        .into_iter()
        .map(|e| (e.path.to_string_lossy().into_owned(), e.mark))
        .collect();
    marks.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        marks,
        [
            ("a.txt".to_owned(), GitMark::Modified),
            ("c.txt".to_owned(), GitMark::Renamed),
            ("dir with space/naïve.txt".to_owned(), GitMark::Modified),
            ("staged.rs".to_owned(), GitMark::Added),
            ("日本.txt".to_owned(), GitMark::Untracked),
        ]
    );
}

#[test]
fn the_far_listing_never_blocks_typing() {
    let scratch = ScratchDir::new("far-tree-typing").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    // a git that answers nothing for seconds holds the listing open while
    // the keys go in
    let path = bin(
        scratch.path(),
        &[
            ("git", fixture("fake-git-wedged")),
            ("sleep", host_program("sleep")),
        ],
    );

    let live = live();
    live.path_only(&path);
    let asked = Instant::now();
    live.engine
        .handle
        .list_far_tree(9, root_str(&root))
        .unwrap();
    live.engine.handle.input("ityped<Esc>").unwrap();
    let lines = live.lua("return vim.api.nvim_buf_get_lines(0, 0, -1, false)", vec![]);
    let answered = asked.elapsed();
    assert_eq!(lines, Value::Array(vec![Value::from("typed")]));
    assert!(
        answered < view_test_support::host_deadline(Duration::from_secs(1)),
        "the keys waited on the listing: answered after {answered:?} of the \
         wedged git's 5 s"
    );
    let (_, paths, _) = live.listing(9);
    let listed = asked.elapsed();
    assert!(paths.is_empty(), "{paths:?}");
    assert!(
        listed >= Duration::from_secs(4),
        "the listing came back after {listed:?}, before the wedged git could \
         have ended"
    );
}

#[test]
fn far_listing_round_trips_spaces_and_non_ascii_names() {
    let scratch = ScratchDir::new("far-tree-names").unwrap();
    let names = ["dir with space/naïve file.txt", "日本/語.rs", "plain"];

    let plain = scratch.path().join("plain");
    let tracked = scratch.path().join("tracked");
    for root in [&plain, &tracked] {
        for name in names {
            write(root, name);
        }
    }
    repo(&tracked);
    git(&tracked, &["add", "."]);
    git(&tracked, &["commit", "-q", "-m", "init"]);

    let live = live();
    live.engine
        .handle
        .list_far_tree(1, root_str(&plain))
        .unwrap();
    let (_, outside, _) = live.listing(1);
    assert_eq!(
        sorted(outside),
        pairs(&[
            ("dir with space", true),
            ("dir with space/naïve file.txt", false),
            ("plain", false),
            ("日本", true),
            ("日本/語.rs", false),
        ])
    );

    live.engine
        .handle
        .list_far_tree(2, root_str(&tracked))
        .unwrap();
    let (_, inside, _) = live.listing(2);
    assert_eq!(
        sorted(outside_git_dir(inside)),
        pairs(&[
            ("dir with space/naïve file.txt", false),
            ("plain", false),
            ("日本/語.rs", false),
        ])
    );
}

#[test]
fn a_missing_far_root_lists_nothing() {
    let scratch = ScratchDir::new("far-tree-missing").unwrap();
    let gone = scratch.path().join("gone");

    let live = live();
    live.engine
        .handle
        .list_far_tree(4, root_str(&gone))
        .unwrap();
    let (echoed, paths, truncated) = live.listing(4);
    assert_eq!(echoed, root_str(&gone));
    assert!(paths.is_empty() && !truncated, "{paths:?}");

    live.engine
        .handle
        .far_git_status(5, root_str(&gone))
        .unwrap();
    let (status, timed_out) = live.status(5);
    assert!(status.is_empty() && !timed_out, "{status:?}");
}

#[test]
fn a_root_inside_a_folder_git_ignores_lists_what_it_holds() {
    let scratch = ScratchDir::new("far-tree-ignored").unwrap();
    let repo_root = scratch.path().join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();
    repo(&repo_root);
    std::fs::write(repo_root.join(".gitignore"), "out/\n").unwrap();
    write(&repo_root, "out/built.txt");
    write(&repo_root, "out/deep/more.txt");
    let root = repo_root.join("out");

    let live = live();
    live.engine
        .handle
        .list_far_tree(6, root_str(&root))
        .unwrap();
    let (_, paths, truncated) = live.listing(6);
    assert_eq!(
        sorted(paths),
        pairs(&[
            ("built.txt", false),
            ("deep", true),
            ("deep/more.txt", false)
        ])
    );
    assert!(!truncated);
}

#[test]
fn a_far_host_without_git_lists_with_find() {
    let scratch = ScratchDir::new("far-tree-nogit").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    repo(&root);
    std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    write(&root, "ignored.txt");
    let path = bin(scratch.path(), &[("find", host_program("find"))]);

    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .list_far_tree(6, root_str(&root))
        .unwrap();
    let (_, paths, truncated) = live.listing(6);
    assert!(!truncated);
    let mut expected = pairs(&[(".gitignore", false), ("ignored.txt", false)]);
    expected.extend(git_dir_pairs(&root.join(".git"), ".git"));
    assert_eq!(
        sorted(paths),
        sorted(expected),
        "without git nothing is ignored, and nothing below what sits directly \
         in .git is listed"
    );

    live.engine
        .handle
        .far_git_status(7, root_str(&root))
        .unwrap();
    let (status, timed_out) = live.status(7);
    assert!(status.is_empty() && !timed_out, "{status:?}");
}

/// `--remote host:~/app` and `--remote host:/etc/app.conf` name the root
/// the way a person types it: the home folder spelled `~`, and a file whose
/// folder is the one listed.
#[test]
fn a_far_root_spelled_with_home_or_naming_a_file_lists_its_folder() {
    let scratch = ScratchDir::new("far-tree-spelled").unwrap();
    let root = scratch.path().join("app");
    std::fs::create_dir_all(&root).unwrap();
    repo(&root);
    write(&root, "app.conf");
    git(&root, &["add", "app.conf"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    std::fs::write(root.join("app.conf"), "two\n").unwrap();

    let live = live();
    live.lua(
        "vim.env.HOME = ...",
        vec![Value::from(root_str(scratch.path()))],
    );
    for (generation, named) in [
        (8, "~/app".to_owned()),
        (9, format!("{}/app.conf", root_str(&root))),
    ] {
        live.engine
            .handle
            .list_far_tree(generation, &named)
            .unwrap();
        let (echoed, paths, _) = live.listing(generation);
        assert_eq!(echoed, root_str(&root), "{named}");
        assert_eq!(
            sorted(outside_git_dir(paths)),
            pairs(&[("app.conf", false)]),
            "{named}"
        );
    }

    live.engine
        .handle
        .far_git_status(10, &format!("{}/app.conf", root_str(&root)))
        .unwrap();
    let (status, _) = live.status(10);
    assert!(
        status
            .iter()
            .any(|entry| entry.path == Path::new("app.conf") && entry.mark == GitMark::Modified),
        "{status:?}"
    );
}

fn git_out(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .expect("git is on PATH for this test's own setup");
    assert!(out.status.success(), "git {args:?} failed in {root:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Whether `pid` has ended within a short host-scaled wait: the reaper
/// collects a killed process in its own time.
fn ended(pid: u32) -> bool {
    let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(2));
    while view_test_support::pid_running(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// The rows the tree draws for a listing, as `(path, is_dir)`.
fn rows(paths: Vec<(String, bool)>) -> Vec<(String, bool)> {
    let paths = paths
        .into_iter()
        .map(|(p, d)| (PathBuf::from(p), d))
        .collect();
    entries_from_paths(paths, usize::MAX)
        .0
        .into_iter()
        .map(|e| (e.path.to_string_lossy().into_owned(), e.is_dir))
        .collect()
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// What a local scan lists for the `.git` folder `dir`: the folder itself
/// and what sits directly in it, under `prefix`.
fn git_dir_pairs(dir: &Path, prefix: &str) -> Vec<(String, bool)> {
    let mut out = vec![(prefix.to_owned(), true)];
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        out.push((
            format!("{prefix}/{}", entry.file_name().to_str().unwrap()),
            entry.path().is_dir(),
        ));
    }
    out
}

/// A tree rooted below a repository's top level lists, and reports the
/// status of, paths relative to that root, so each status entry names a row
/// the listing holds. An untracked folder is reported file by file, the way
/// it is listed.
#[test]
fn a_subdirectory_root_lists_and_reports_paths_relative_to_itself() {
    let scratch = ScratchDir::new("far-tree-subdir").unwrap();
    let repo_root = scratch.path();
    repo(repo_root);
    write(repo_root, "top.txt");
    write(repo_root, "sub/t.txt");
    git(repo_root, &["add", "."]);
    git(repo_root, &["commit", "-q", "-m", "init"]);
    std::fs::write(repo_root.join("sub/t.txt"), "two\n").unwrap();
    write(repo_root, "sub/u/deep/f");
    write(repo_root, "sub/u/g");
    write(repo_root, "top2.txt");
    let root = repo_root.join("sub");

    let live = live();
    live.engine
        .handle
        .list_far_tree(1, root_str(&root))
        .unwrap();
    let (_, paths, _) = live.listing(1);
    assert_eq!(
        sorted(paths.clone()),
        pairs(&[("t.txt", false), ("u/deep/f", false), ("u/g", false)])
    );

    live.engine
        .handle
        .far_git_status(2, root_str(&root))
        .unwrap();
    let (status, _) = live.status(2);
    let mut marks: Vec<(String, GitMark)> = status
        .into_iter()
        .map(|e| (e.path.to_string_lossy().into_owned(), e.mark))
        .collect();
    marks.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        marks,
        [
            ("t.txt".to_owned(), GitMark::Modified),
            ("u/deep/f".to_owned(), GitMark::Untracked),
            ("u/g".to_owned(), GitMark::Untracked),
        ]
    );
    for (path, _) in &marks {
        assert!(
            paths.iter().any(|(listed, _)| listed == path),
            "{path} names no listed row: {paths:?}"
        );
    }
}

/// A process the far git started that keeps the output pipe open after git
/// is ended, or after git exits on its own, holds neither answer past its
/// bound, and is ended with git.
#[test]
fn a_grandchild_holding_the_pipe_never_holds_the_answer() {
    let _watchdog = view_test_support::watchdog();
    let scratch = ScratchDir::new("far-tree-orphan").unwrap();
    let path = bin(
        scratch.path(),
        &[
            ("git", fixture("fake-git-orphan")),
            ("sleep", host_program("sleep")),
        ],
    );
    let live = live();
    live.path_only(&path);
    let mut generation = 0;
    for exits_on_its_own in [false, true] {
        for listing in [true, false] {
            generation += 1;
            let root = scratch.path().join(format!("r{generation}"));
            std::fs::create_dir_all(&root).unwrap();
            if exits_on_its_own {
                std::fs::write(root.join("exit-now"), "").unwrap();
            }
            let case = format!("exits on its own: {exits_on_its_own}, listing: {listing}");
            let asked = Instant::now();
            let stopped_short = if listing {
                live.engine
                    .handle
                    .list_far_tree_with(generation, root_str(&root), 100, SHORT)
                    .unwrap();
                live.listing_within(generation, Duration::from_secs(2)).2
            } else {
                live.engine
                    .handle
                    .far_git_status_with(generation, root_str(&root), SHORT)
                    .unwrap();
                live.status_within(generation, Duration::from_secs(2)).1
            };
            let took = asked.elapsed();
            let grandchild = read_pid(&root.join("grandchild.pid"));
            let left_behind = grandchild.filter(|pid| !ended(*pid));
            if let Some(pid) = left_behind {
                let _ = Command::new("kill").arg(pid.to_string()).status();
            }
            assert!(grandchild.is_some(), "the fixture never started ({case})");
            assert!(stopped_short, "a bound reached says so ({case})");
            assert!(
                left_behind.is_none(),
                "the grandchild outlived the answer, {took:?} after the ask ({case})"
            );
        }
    }
}

/// Starts a request whose program writes nothing and never ends, then
/// ends the editor: the program, which leads a process group of its own,
/// is ended with it.
fn ends_with_the_editor(name: &str, ask: impl Fn(&Live, &str)) {
    let _watchdog = view_test_support::watchdog();
    let scratch = ScratchDir::new(name).unwrap();
    let root = scratch.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let path = bin(
        scratch.path(),
        &[
            ("git", fixture("fake-git-orphan")),
            ("sleep", host_program("sleep")),
        ],
    );
    let live = live();
    live.path_only(&path);
    ask(&live, root_str(&root));
    let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
    let pid = loop {
        let pid = read_pid(&root.join("grandchild.pid"));
        if pid.is_some() || Instant::now() >= deadline {
            break pid;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(live);
    let left_behind = pid.filter(|pid| !ended(*pid));
    if let Some(pid) = left_behind {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
    assert!(pid.is_some(), "the fixture never started");
    assert!(left_behind.is_none(), "the program outlived the editor");
}

#[test]
fn a_listing_ends_with_the_far_editor() {
    ends_with_the_editor("far-tree-exit", |live, root| {
        live.engine
            .handle
            .list_far_tree_with(1, root, 100, Duration::from_secs(60))
            .unwrap();
    });
}

#[test]
fn a_status_ends_with_the_far_editor() {
    ends_with_the_editor("far-git-exit", |live, root| {
        live.engine
            .handle
            .far_git_status_with(1, root, Duration::from_secs(60))
            .unwrap();
    });
}

/// A listing that never ends on its own answers once it reaches its cap,
/// and the program writing it is ended.
#[test]
fn an_endless_listing_answers_at_its_cap_and_is_ended() {
    let _watchdog = view_test_support::watchdog();
    let scratch = ScratchDir::new("far-tree-endless").unwrap();
    let root = scratch.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let dir = bin(scratch.path(), &[("find", fixture("fake-find-endless"))]);

    let live = live();
    live.path_only(&dir);
    live.engine
        .handle
        .list_far_tree_with(1, root_str(&root), 50, BOUND)
        .unwrap();
    let (_, paths, truncated) = live.listing_within(1, Duration::from_secs(2));
    let pid = read_pid(&dir.join("find.pid"));
    let left_behind = pid.filter(|pid| !ended(*pid));
    if let Some(pid) = left_behind {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
    assert!(truncated);
    assert_eq!(paths.len(), 50);
    assert!(pid.is_some(), "the endless listing never started");
    assert!(
        left_behind.is_none(),
        "the endless listing outlived its cap"
    );
}

/// Names long enough that the listing arrives in several reads, each name
/// made of characters several bytes wide, come back whole in both modes.
#[test]
fn long_wide_names_split_across_reads_come_back_whole() {
    let scratch = ScratchDir::new("far-tree-wide").unwrap();
    let plain = scratch.path().join("plain");
    let tracked = scratch.path().join("tracked");
    let names: Vec<String> = (0..300)
        .map(|i| format!("{i:03}{}", "\u{8a9e}".repeat(80)))
        .collect();
    for root in [&plain, &tracked] {
        std::fs::create_dir_all(root).unwrap();
        for name in &names {
            std::fs::write(root.join(name), "").unwrap();
        }
    }
    repo(&tracked);
    let expected = sorted(names.iter().map(|n| (n.clone(), false)).collect());
    assert!(names.iter().map(|n| n.len() + 1).sum::<usize>() > 64 * 1024);

    let live = live();
    for (generation, root) in [(1, &plain), (2, &tracked)] {
        live.engine
            .handle
            .list_far_tree(generation, root_str(root))
            .unwrap();
        let (_, paths, truncated) = live.listing(generation);
        assert!(!truncated, "{root:?}");
        assert_eq!(sorted(outside_git_dir(paths)), expected, "{root:?}");
    }
}

/// A wedged program reached by a short bound answers at that bound and
/// says it stopped short, for the listing and the status alike.
#[test]
fn a_wedged_program_answers_stopped_short_at_a_short_bound() {
    let _watchdog = view_test_support::watchdog();
    let scratch = ScratchDir::new("far-tree-short").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let path = bin(
        scratch.path(),
        &[
            ("git", fixture("fake-git-wedged")),
            ("sleep", host_program("sleep")),
        ],
    );
    let live = live();
    live.path_only(&path);

    live.engine
        .handle
        .list_far_tree_with(1, root_str(&root), 100, SHORT)
        .unwrap();
    let (_, paths, truncated) = live.listing_within(1, Duration::from_secs(2));
    assert!(truncated && paths.is_empty(), "{paths:?}");

    live.engine
        .handle
        .far_git_status_with(2, root_str(&root), SHORT)
        .unwrap();
    let (status, timed_out) = live.status_within(2, Duration::from_secs(2));
    assert!(timed_out && status.is_empty(), "{status:?}");
}

/// A name that is not UTF-8 is left out of the listing, and the listing
/// says it is incomplete, so no row can stand for a different file.
#[test]
fn a_name_that_is_not_utf8_is_left_out_and_the_listing_says_so() {
    use std::os::unix::ffi::OsStrExt;
    let scratch = ScratchDir::new("far-tree-bytes").unwrap();
    let root = scratch.path();
    write(root, "good.txt");
    std::fs::write(root.join(std::ffi::OsStr::from_bytes(b"bad\xff.txt")), "").unwrap();

    let live = live();
    live.engine.handle.list_far_tree(1, root_str(root)).unwrap();
    let (_, paths, truncated) = live.listing(1);
    assert_eq!(sorted(paths), pairs(&[("good.txt", false)]));
    assert!(truncated);
}

/// The far listing of one folder, read through git and through `find`,
/// lists what the local scan of that folder lists: a link to a folder, a
/// submodule and a nested repository as folders, what sits directly in a
/// `.git` folder and nothing deeper, and no tracked file deleted from disk.
/// The two modes differ in what git leaves out: ignored files, and what is
/// inside a submodule or a nested repository.
#[test]
fn the_far_listing_reads_like_the_local_scan_in_both_modes() {
    let scratch = ScratchDir::new("far-tree-shapes").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    repo(&root);
    write(&root, "tracked.txt");
    write(&root, "gone.txt");
    write(&root, "real/x");
    std::os::unix::fs::symlink("real", root.join("linked")).unwrap();
    let sm = root.join("sm");
    std::fs::create_dir_all(&sm).unwrap();
    repo(&sm);
    write(&sm, "inner.txt");
    git(&sm, &["add", "."]);
    git(&sm, &["commit", "-q", "-m", "inner"]);
    let head = git_out(&sm, &["rev-parse", "HEAD"]);
    git(&root, &["add", "tracked.txt", "gone.txt", "real", "linked"]);
    git(
        &root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},sm"),
        ],
    );
    git(&root, &["commit", "-q", "-m", "init"]);
    std::fs::remove_file(root.join("gone.txt")).unwrap();
    std::os::unix::fs::symlink("real", root.join("ulinked")).unwrap();
    let nested = root.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    repo(&nested);
    write(&nested, "n.txt");

    let mut through_git = pairs(&[
        ("tracked.txt", false),
        ("real", true),
        ("real/x", false),
        ("linked", true),
        ("ulinked", true),
        ("sm", true),
        ("nested", true),
    ]);
    through_git.extend(git_dir_pairs(&root.join(".git"), ".git"));
    let mut through_find = through_git.clone();
    through_find.push(("sm/inner.txt".to_owned(), false));
    through_find.extend(git_dir_pairs(&sm.join(".git"), "sm/.git"));
    through_find.push(("nested/n.txt".to_owned(), false));
    through_find.extend(git_dir_pairs(&nested.join(".git"), "nested/.git"));

    let live = live();
    live.engine
        .handle
        .list_far_tree(1, root_str(&root))
        .unwrap();
    let (_, paths, _) = live.listing(1);
    assert_eq!(rows(paths), rows(through_git), "through git");

    let path = bin(
        scratch.path(),
        &[
            ("find", host_program("find")),
            ("test", host_program("test")),
        ],
    );
    live.path_only(&path);
    live.engine
        .handle
        .list_far_tree(2, root_str(&root))
        .unwrap();
    let (_, paths, _) = live.listing(2);
    assert_eq!(rows(paths), rows(through_find), "through find");
}

/// Prints how long the far editor stops answering while it reads and sends
/// a listing at the cap: the worst wait of trivial requests sent back to
/// back with nothing listed and until the listing lands, then the send and
/// the read of one pipe-sized chunk, each timed inside the editor.
#[test]
#[ignore = "a measurement: run with --ignored --nocapture"]
fn the_far_editor_stall_for_a_listing_at_the_cap() {
    let scratch = ScratchDir::new("far-tree-stall").unwrap();
    let root = scratch.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let dir = bin(scratch.path(), &[("find", fixture("fake-find-flood"))]);
    let live = live();
    live.path_only(&dir);
    let mut idle = Duration::ZERO;
    for _ in 0..300 {
        let sent = Instant::now();
        live.lua("return 1", vec![]);
        idle = idle.max(sent.elapsed());
    }
    eprintln!("worst request wait with nothing listed, over 300 requests: {idle:?}");
    // a 1 ms timer in the editor's own loop, whose longest gap is the
    // longest the loop was held
    live.lua(
        "_G.view_gap, _G.view_beat = 0, vim.uv.new_timer()
        local last = vim.uv.hrtime()
        _G.view_beat:start(1, 1, function()
          local now = vim.uv.hrtime()
          _G.view_gap = math.max(_G.view_gap, now - last)
          last = now
        end)",
        vec![],
    );
    live.engine
        .handle
        .list_far_tree(1, root_str(&root))
        .unwrap();
    let deadline = Instant::now() + view_test_support::host_deadline(WAIT);
    let mut worst = Duration::ZERO;
    let mut asked = 0;
    let count = loop {
        let sent = Instant::now();
        live.lua("return 1", vec![]);
        worst = worst.max(sent.elapsed());
        asked += 1;
        match live.rx.try_recv() {
            Ok(Msg::FarTreeListing { paths, .. }) => break paths.len(),
            Ok(_) | Err(mpsc::TryRecvError::Empty) => {}
            Err(e) => panic!("{e}"),
        }
        assert!(Instant::now() < deadline, "no listing");
    };
    let gap = live.lua(
        "_G.view_beat:stop()
        _G.view_beat:close()
        return _G.view_gap / 1e6",
        vec![],
    );
    eprintln!(
        "while {count} paths were read and sent: worst request wait {worst:?} \
         over {asked} requests; longest the editor's loop was held: {gap} ms"
    );
}

/// The root is the folder of that exact name: a `$` in it is part of the
/// name. A relative root is taken from the far editor's working folder,
/// and the listing names it as the absolute path it resolved to.
#[test]
fn a_far_root_is_never_expanded_and_a_relative_one_resolves_from_the_editor() {
    let scratch = ScratchDir::new("far-tree-literal").unwrap();
    let dollar = scratch.path().join("$VIEW_FAR_ROOT_PROBE");
    write(&dollar, "inside.txt");
    let elsewhere = scratch.path().join("elsewhere");
    write(&elsewhere, "wrong.txt");
    let relative = scratch.path().join("rel");
    write(&relative, "here.txt");

    let live = live();
    live.lua(
        "vim.env.VIEW_FAR_ROOT_PROBE = ...",
        vec![Value::from(root_str(&elsewhere))],
    );
    live.engine
        .handle
        .list_far_tree(1, root_str(&dollar))
        .unwrap();
    let (echoed, paths, _) = live.listing(1);
    assert_eq!(echoed, root_str(&dollar));
    assert_eq!(sorted(paths), pairs(&[("inside.txt", false)]));

    live.lua(
        "vim.fn.chdir(...)",
        vec![Value::from(root_str(scratch.path()))],
    );
    live.engine.handle.list_far_tree(2, "rel").unwrap();
    let (echoed, paths, _) = live.listing(2);
    assert_eq!(echoed, root_str(&relative));
    assert_eq!(sorted(paths), pairs(&[("here.txt", false)]));
}
