//! The remote session's picker asked of a local nvim standing in for the
//! far one: the file listing, the live grep in each of its three programs
//! and none, and the preview of a file no buffer holds. The chunks are the
//! same text whichever host runs them.
//!
//! What a real far host can do that this stand-in cannot: run an old git,
//! or answer across a link slow enough to stretch the batches. A BSD
//! `grep`'s way of matching what it leaves out is reproduced by a fixture
//! in front of the host's own. A host without `rg`, without git, or
//! without any of the three is reproduced by emptying the editor's `PATH`
//! down to a scratch directory of links.
//!
//! The tests of the `rg` search skip where this host has no `rg`, unless
//! `VIEW_RG_TEST_REQUIRE` is set, as on the CI leg that installs it.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use rmpv::Value;
use view_core::msg::{FarGrepFailure, Msg};
use view_core::native::picker::PickerItem;
use view_engine::process::{AttachTarget, Engine, EngineAddr, EngineConfig};
use view_engine::{DamagePump, SinkCutover};
use view_test_support::ScratchDir;

/// The base of the wait for an answer to come back.
const WAIT: Duration = Duration::from_secs(20);

/// Set on a host that runs the `rg` tests, where a skip would hide them
/// never running.
const REQUIRE_RG: &str = "VIEW_RG_TEST_REQUIRE";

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

/// What one search sent back: every match in arrival order, how many
/// batches carried them, the most one batch carried, and why the search
/// could not search.
struct Search {
    root: String,
    items: Vec<PickerItem>,
    batches: usize,
    largest: usize,
    failure: Option<FarGrepFailure>,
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

    /// The batches of search `generation`, read through the one the far
    /// editor marks as the search's last.
    fn search(&self, generation: u64) -> Search {
        self.batches(generation, true)
    }

    /// The first batch of search `generation`, for a search that never
    /// ends on its own.
    fn first_batch(&self, generation: u64) -> Search {
        self.batches(generation, false)
    }

    fn batches(&self, generation: u64, to_the_last: bool) -> Search {
        let deadline = Instant::now() + view_test_support::host_deadline(WAIT);
        let mut found = Search {
            root: String::new(),
            items: Vec::new(),
            batches: 0,
            largest: 0,
            failure: None,
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Msg::FarGrepLines {
                    generation: g,
                    root,
                    items,
                    failure,
                    done,
                }) if g == generation => {
                    found.root = root;
                    found.batches += 1;
                    found.largest = found.largest.max(items.len());
                    found.items.extend(items);
                    found.failure = failure.map(|failure| *failure);
                    if done || !to_the_last {
                        return found;
                    }
                }
                Ok(_) => {}
                Err(e) => panic!("no last batch for search {generation}: {e}"),
            }
        }
    }

    fn preview(&self, generation: u64) -> Option<Vec<String>> {
        let deadline = Instant::now() + view_test_support::host_deadline(WAIT);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Msg::PickerPreviewFile {
                    generation: g,
                    lines,
                }) if g == generation => return lines,
                Ok(_) => {}
                Err(e) => panic!("no preview for {generation}: {e}"),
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

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn root_str(root: &Path) -> &str {
    root.to_str().unwrap()
}

/// Where this host's `name` lives, read off the test's own `PATH`.
fn host_program(name: &str) -> PathBuf {
    find_program(name).unwrap_or_else(|| panic!("{name} is on this host's PATH"))
}

/// The first file named `name` on this host's `PATH`.
fn find_program(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

/// Where this host's `rg` lives, or `None`, printing why, on a host with
/// none. Where [`REQUIRE_RG`] is set a missing one fails the test.
fn host_rg() -> Option<PathBuf> {
    let found = find_program("rg");
    if found.is_none() {
        let missing = "no rg on this host, so the rg search is not run";
        assert!(
            std::env::var_os(REQUIRE_RG).is_none(),
            "{missing}, and {REQUIRE_RG} says this host runs it"
        );
        eprintln!("skipped: {missing}");
    }
    found
}

/// The programs a search is run with in turn: `rg` where this host has
/// one, then git and grep.
fn each_program() -> Vec<(u64, &'static str, PathBuf)> {
    let rg = host_rg().map(|rg| (1, "rg", rg));
    rg.into_iter()
        .chain([
            (2, "git", host_program("git")),
            (3, "grep", host_program("grep")),
        ])
        .collect()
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

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The pid a fixture writes to `path`, waited for within a host-scaled
/// bound.
fn wait_pid(path: &Path) -> Option<u32> {
    let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(5));
    loop {
        let pid = read_pid(path);
        if pid.is_some() || Instant::now() >= deadline {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether `pid` has ended within a short host-scaled wait.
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

/// Ends `pid` if a test's assertion is about to fail with it running, so
/// no fixture outlives the test that started it.
fn reap(pid: Option<u32>) -> Option<u32> {
    let left = pid.filter(|pid| !ended(*pid));
    if let Some(pid) = left {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
    left
}

/// `(path, line)` of each match, sorted.
fn sites(items: &[PickerItem]) -> Vec<(String, u64)> {
    let mut sites: Vec<_> = items
        .iter()
        .map(|i| (i.path.clone().unwrap(), i.line.unwrap()))
        .collect();
    sites.sort();
    sites
}

/// A work tree holding the needle in a tracked file, an untracked one, an
/// ignored one and a hidden one, and the decoy text in none of them.
fn tree(root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    write(root, ".gitignore", "ignored.txt\n");
    write(root, "src/main.rs", "fn main() {}\nlet x = \"needle\";\n");
    write(root, "notes.txt", "one\ntwo\na needle here\n");
    write(root, "ignored.txt", "needle\n");
    write(root, ".hidden/h.txt", "needle\n");
    git(root, &["add", ".gitignore", "src/main.rs"]);
}

#[test]
fn rg_finds_the_literal_text_and_leaves_hidden_and_ignored_files_out() {
    let Some(rg) = host_rg() else {
        return;
    };
    let scratch = ScratchDir::resolved("far-grep-rg").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    let path = bin(scratch.path(), &[("rg", rg)]);
    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "needle")
        .unwrap();
    let found = live.search(1);
    assert_eq!(found.failure, None);
    assert_eq!(found.root, root_str(&root));
    assert_eq!(
        sites(&found.items),
        [("notes.txt".to_owned(), 3), ("src/main.rs".to_owned(), 2)]
    );
    let text = &found.items[0].label[found.items[0].match_start..];
    assert!(text.contains("needle"), "{text}");
}

#[test]
fn without_rg_git_searches_a_work_tree_tracked_and_untracked_leaving_hidden_files_out() {
    let scratch = ScratchDir::resolved("far-grep-git").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    let path = bin(scratch.path(), &[("git", host_program("git"))]);
    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "needle")
        .unwrap();
    let found = live.search(1);
    assert_eq!(found.failure, None);
    assert_eq!(
        sites(&found.items),
        [("notes.txt".to_owned(), 3), ("src/main.rs".to_owned(), 2)]
    );
}

/// A search by git runs no program the repository's own `core.fsmonitor`
/// names. A search finding nothing asks git whether the root is ignored,
/// and that question reads the index where `git grep --untracked` does not.
#[test]
fn a_git_search_runs_no_program_the_repository_config_names() {
    let scratch = ScratchDir::resolved("far-grep-fsmonitor").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    let hook = format!("sh '{}'", fixture("fsmonitor-marker").display());
    git(&root, &["config", "core.fsmonitor", &hook]);
    let marker = root.join("fsmonitor-ran");
    let ignored = std::process::Command::new("git")
        .args(["-C", root_str(&root), "check-ignore", "-q", "."])
        .status()
        .unwrap();
    assert!(!ignored.success());
    assert!(
        marker.exists(),
        "the fixture never ran, so this shows nothing"
    );
    std::fs::remove_file(&marker).unwrap();
    let path = bin(
        scratch.path(),
        &[("git", host_program("git")), ("sh", host_program("sh"))],
    );
    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "absent-from-every-file")
        .unwrap();
    let found = live.search(1);

    assert!(
        !marker.exists(),
        "a git search ran the program core.fsmonitor names"
    );
    assert_eq!(found.failure, None);
    assert!(found.items.is_empty(), "{:?}", sites(&found.items));
}

#[test]
fn without_rg_or_a_work_tree_grep_searches_everything_but_hidden_files() {
    let scratch = ScratchDir::resolved("far-grep-grep").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    // git is on the path, and the root holds a `.git` folder that is no
    // repository, so git refuses it
    let plain = scratch.path().join("plain");
    write(&plain, "a.txt", "x\nneedle\n");
    write(&plain, ".git/config", "needle\n");
    let path = bin(
        scratch.path(),
        &[("git", host_program("git")), ("grep", host_program("grep"))],
    );
    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .far_grep(1, root_str(&plain), "needle")
        .unwrap();
    let found = live.search(1);
    assert_eq!(found.failure, None);
    assert_eq!(sites(&found.items), [("a.txt".to_owned(), 2)]);

    let only_grep = scratch.path().join("only-grep");
    std::fs::create_dir_all(&only_grep).unwrap();
    std::os::unix::fs::symlink(host_program("grep"), only_grep.join("grep")).unwrap();
    live.path_only(&only_grep);
    live.engine
        .handle
        .far_grep(2, root_str(&root), "needle")
        .unwrap();
    let found = live.search(2);
    let expected =
        [("ignored.txt", 1), ("notes.txt", 3), ("src/main.rs", 2)].map(|(p, l)| (p.to_owned(), l));
    assert_eq!(sites(&found.items), expected);
}

/// git leaves out every file of a root inside a folder it ignores, where
/// the files are still there to search, so the search falls back to grep.
#[test]
fn a_root_inside_a_folder_git_ignores_is_searched_with_grep() {
    let scratch = ScratchDir::resolved("far-grep-ignored").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    write(&root, "build/out/log.txt", "x\nneedle\n");
    write(&root, ".gitignore", "ignored.txt\nbuild/\n");
    let path = bin(
        scratch.path(),
        &[("git", host_program("git")), ("grep", host_program("grep"))],
    );
    let live = live();
    live.path_only(&path);
    let inside = root.join("build/out");
    live.engine
        .handle
        .far_grep(1, root_str(&inside), "needle")
        .unwrap();
    let found = live.search(1);
    assert_eq!(sites(&found.items), [("log.txt".to_owned(), 2)]);

    // a search git answers with no match stays answered by git
    live.engine
        .handle
        .far_grep(2, root_str(&root), "absent text")
        .unwrap();
    assert!(live.search(2).items.is_empty());
}

#[test]
fn a_host_with_none_of_the_three_programs_says_so() {
    let scratch = ScratchDir::resolved("far-grep-none").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let path = bin(scratch.path(), &[]);
    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "x")
        .unwrap();
    let found = live.search(1);
    let tried = ["rg", "git", "grep"].map(str::to_owned).to_vec();
    assert_eq!(found.failure, Some(FarGrepFailure::NoProgram(tried)));
    assert!(found.items.is_empty());

    // git starts and finds no work tree, and grep is missing: what was
    // tried is named, git among it
    let only_git = scratch.path().join("only-git");
    std::fs::create_dir_all(&only_git).unwrap();
    std::os::unix::fs::symlink(host_program("git"), only_git.join("git")).unwrap();
    live.path_only(&only_git);
    live.engine
        .handle
        .far_grep(2, root_str(&root), "x")
        .unwrap();
    let found = live.search(2);
    let tried = ["rg", "git", "grep"].map(str::to_owned).to_vec();
    assert_eq!(found.failure, Some(FarGrepFailure::NoProgram(tried)));
}

/// A git too old for a flag the search passes answers with its usage and
/// exit 129, and grep searches in its place.
#[test]
fn a_git_that_fails_is_answered_by_grep() {
    let scratch = ScratchDir::resolved("far-grep-old-git").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    let path = bin(
        scratch.path(),
        &[
            ("git", fixture("fake-git-old")),
            ("grep", host_program("grep")),
        ],
    );
    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "needle")
        .unwrap();
    let found = live.search(1);
    assert_eq!(found.failure, None);
    assert!(
        sites(&found.items).contains(&("notes.txt".to_owned(), 3)),
        "{:?}",
        sites(&found.items)
    );
}

/// The BSD grep a Mac far host has matches what it leaves out against the
/// whole path, `./` included, where `*` matches a `/` too, and still finds
/// every file but the hidden ones.
#[test]
fn grep_leaves_out_hidden_files_alone_where_it_matches_as_bsd_grep_does() {
    let scratch = ScratchDir::resolved("far-grep-bsd").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    write(&root, ".hidden.txt", "needle\n");
    write(&root, "src/.cache/c.txt", "needle\n");
    let path = bin(
        scratch.path(),
        &[
            ("grep", fixture("fake-grep-bsd")),
            ("host-grep", host_program("grep")),
        ],
    );
    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "needle")
        .unwrap();
    let found = live.search(1);
    assert_eq!(found.failure, None);
    let expected =
        [("ignored.txt", 1), ("notes.txt", 3), ("src/main.rs", 2)].map(|(p, l)| (p.to_owned(), l));
    assert_eq!(sites(&found.items), expected);
}

/// An rg that fails with no match reports the failure, its code and what
/// it wrote to its error output, and never reads as an empty result.
#[test]
fn an_rg_that_fails_with_no_match_reports_its_error() {
    let scratch = ScratchDir::resolved("far-grep-rg-error").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let path = bin(scratch.path(), &[("rg", fixture("fake-rg-error"))]);
    let live = live();
    live.path_only(&path);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "needle")
        .unwrap();
    let found = live.search(1);
    assert_eq!(
        found.failure,
        Some(FarGrepFailure::Failed {
            program: "rg".to_owned(),
            code: 2,
            stderr: "rg: ./secret: Permission denied (os error 13)\n".to_owned(),
        })
    );
    assert!(found.items.is_empty());
}

/// A file whose name holds a newline splits its match across two lines,
/// and neither half is offered as a match in a file of the wrong name.
#[test]
fn a_name_holding_a_newline_gives_no_match_in_a_wrong_file() {
    let scratch = ScratchDir::resolved("far-grep-newline").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    write(&root, "odd\nnotes.txt", "needle\n");
    let live = live();
    for (generation, program, host) in each_program() {
        let dir = scratch.path().join(program);
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(host, dir.join(program)).unwrap();
        live.path_only(&dir);
        live.engine
            .handle
            .far_grep(generation, root_str(&root), "needle")
            .unwrap();
        let found = live.search(generation);
        let got = sites(&found.items);
        assert!(
            got.iter()
                .all(|(path, line)| path != "notes.txt" || *line == 3),
            "{program}: {got:?}"
        );
        assert!(
            got.contains(&("src/main.rs".to_owned(), 2)),
            "{program}: {got:?}"
        );
    }
}

/// The text reaches the program as an argument: quotes, a dollar, a
/// semicolon and a leading dash are searched for as written.
#[test]
fn the_text_is_searched_for_as_written() {
    let needle = "-e '$(touch pwned)\"; x";
    let scratch = ScratchDir::resolved("far-grep-literal").unwrap();
    let root = scratch.path().join("repo");
    write(&root, "a.txt", &format!("before\n{needle}\n"));
    git(&root, &["init", "-q"]);
    let live = live();
    for (generation, program, host) in each_program() {
        let dir = scratch.path().join(program);
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(host, dir.join(program)).unwrap();
        live.path_only(&dir);
        live.engine
            .handle
            .far_grep(generation, root_str(&root), needle)
            .unwrap();
        let found = live.search(generation);
        assert_eq!(sites(&found.items), [("a.txt".to_owned(), 2)], "{program}");
    }
    assert!(!root.join("pwned").exists());
}

/// However much one read of the program's output brings, a batch carries
/// at most a few hundred matches, and the matches no batch filled still
/// come while the program runs on.
#[test]
fn a_burst_of_matches_comes_in_small_batches_and_none_is_held() {
    let _watchdog = view_test_support::watchdog();
    let scratch = ScratchDir::resolved("far-grep-burst").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let dir = bin(
        scratch.path(),
        &[
            ("rg", fixture("fake-rg-burst")),
            ("sleep", host_program("sleep")),
        ],
    );
    let live = live();
    live.path_only(&dir);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "needle")
        .unwrap();
    let found = live.search(1);
    let pid = read_pid(&dir.join("rg.pid"));
    live.engine.handle.far_grep(2, root_str(&root), "").unwrap();
    let left = reap(pid);
    assert_eq!(
        found.items.len(),
        2000,
        "the lines no batch filled were held"
    );
    assert!(found.largest <= 256, "a batch carried {}", found.largest);
    assert!(left.is_none(), "the search outlived its close");
}

/// A program started as a search is ended when the far editor exits,
/// though it leads a process group of its own: one that writes nothing,
/// which the closed pipe alone would never end.
#[test]
fn a_search_ends_with_the_far_editor() {
    let _watchdog = view_test_support::watchdog();
    let scratch = ScratchDir::resolved("far-grep-exit").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let dir = bin(
        scratch.path(),
        &[
            ("git", fixture("fake-git-orphan")),
            ("sleep", host_program("sleep")),
        ],
    );
    let live = live();
    live.path_only(&dir);
    live.engine
        .handle
        .far_grep(1, root_str(&root), "needle")
        .unwrap();
    let pid = wait_pid(&root.join("grandchild.pid"));
    drop(live);
    let left = reap(pid);
    assert!(pid.is_some(), "the search never started");
    assert!(left.is_none(), "the search outlived the editor");
}

/// Two clients attached to one far editor each run a search of their own:
/// the second closing its picker leaves the first one's search running.
#[test]
fn a_second_client_leaves_the_first_ones_search_running() {
    let _watchdog = view_test_support::watchdog();
    let scratch = ScratchDir::resolved("far-grep-two").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let dir = bin(scratch.path(), &[("rg", fixture("fake-rg-endless"))]);
    let live = live();
    live.path_only(&dir);
    let socket = live.lua("return vim.v.servername", vec![]);
    let socket = PathBuf::from(socket.as_str().unwrap());
    let target = AttachTarget::new(EngineAddr::Socket(socket), true);
    let second = Engine::attach(&target, &EngineConfig::isolated()).unwrap();
    let channel = |engine: &Engine| {
        let info = engine.handle.request("nvim_get_api_info", vec![]).unwrap();
        info.as_array().unwrap()[0].as_u64().unwrap()
    };
    assert_ne!(channel(&second), channel(&live.engine));

    live.engine
        .handle
        .far_grep_with(
            1,
            root_str(&root),
            "needle",
            usize::MAX,
            Duration::from_secs(60),
        )
        .unwrap();
    assert!(!live.first_batch(1).items.is_empty());
    let pid = read_pid(&dir.join("rg.pid"));
    second.handle.far_grep(1, root_str(&root), "").unwrap();
    second
        .handle
        .request("nvim_eval", vec![Value::from("1")])
        .unwrap();
    let cut_short = pid.is_some_and(ended);
    drop(second);
    live.engine.handle.far_grep(2, root_str(&root), "").unwrap();
    let left = reap(pid);
    assert!(pid.is_some(), "the endless search never started");
    assert!(!cut_short, "the second client ended the first one's search");
    assert!(
        left.is_none(),
        "the first client's close left its search running"
    );
}

/// A search that would never end answers at its cap, and a new query ends
/// the one in flight: in both the program and everything it started are
/// gone.
#[test]
fn a_search_ends_at_its_cap_and_when_a_new_query_supersedes_it() {
    let _watchdog = view_test_support::watchdog();
    let scratch = ScratchDir::resolved("far-grep-endless").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let dir = bin(scratch.path(), &[("rg", fixture("fake-rg-endless"))]);
    let live = live();
    live.path_only(&dir);

    live.engine
        .handle
        .far_grep_with(1, root_str(&root), "needle", 50, Duration::from_secs(10))
        .unwrap();
    let found = live.search(1);
    let capped = reap(read_pid(&dir.join("rg.pid")));
    assert_eq!(found.items.len(), 50);
    assert!(capped.is_none(), "the endless search outlived its cap");

    std::fs::remove_file(dir.join("rg.pid")).unwrap();
    live.engine
        .handle
        .far_grep_with(
            2,
            root_str(&root),
            "needle",
            usize::MAX,
            Duration::from_secs(10),
        )
        .unwrap();
    let started = live.first_batch(2);
    assert!(!started.items.is_empty());
    let pid = read_pid(&dir.join("rg.pid"));
    live.engine.handle.far_grep(3, root_str(&root), "").unwrap();
    let left = reap(pid);
    assert!(pid.is_some(), "the endless search never started");
    assert!(left.is_none(), "the superseded search kept running");
}

#[test]
fn the_far_preview_reads_its_window_and_nothing_of_a_folder() {
    let scratch = ScratchDir::resolved("far-preview").unwrap();
    let file = scratch.path().join("a.txt");
    let long = "ü".repeat(4000);
    let text: String = (1..=50)
        .map(|i| {
            if i == 20 {
                format!("{long}\n")
            } else {
                format!("line {i}\n")
            }
        })
        .collect();
    std::fs::write(&file, text).unwrap();
    let live = live();
    live.engine
        .handle
        .far_preview_window(1, root_str(&file), 19, 3)
        .unwrap();
    let lines = live.preview(1).expect("lines");
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "line 19");
    assert_eq!(lines[2], "line 21");
    assert!(
        lines[1].len() <= 4096 && lines[1].len() >= 4094,
        "{}",
        lines[1].len()
    );
    assert!(lines[1].chars().all(|c| c == 'ü'));

    live.engine
        .handle
        .far_preview_window(2, root_str(&file), 49, 1000)
        .unwrap();
    assert_eq!(live.preview(2).expect("lines"), ["line 49", "line 50"]);

    live.engine
        .handle
        .far_preview_window(3, root_str(scratch.path()), 1, 10)
        .unwrap();
    assert_eq!(live.preview(3), None);
}

/// A search of a root that does not exist, in a folder that does not exist
/// either, says so. A relative root, one naming a file and one naming a
/// file not yet written are taken from the folder the far editor started
/// in, whatever `:cd` has run since, and search the folder holding it.
#[test]
fn a_search_root_resolves_as_the_listing_does_and_a_missing_one_says_so() {
    let Some(rg) = host_rg() else {
        return;
    };
    let scratch = ScratchDir::resolved("far-grep-roots").unwrap();
    let login = scratch.path().join("login");
    let root = login.join("repo");
    tree(&root);
    let elsewhere = scratch.path().join("elsewhere");
    write(&elsewhere.join("repo"), "wrong.txt", "needle\n");
    let path = bin(scratch.path(), &[("rg", rg)]);
    let live = live();
    live.path_only(&path);
    live.lua(
        "vim.g.view_login_dir = ...",
        vec![Value::from(root_str(&login))],
    );
    live.lua("vim.fn.chdir(...)", vec![Value::from(root_str(&elsewhere))]);
    for (generation, named) in [(1, "repo"), (2, "repo/notes.txt"), (4, "repo/new.txt")] {
        live.engine
            .handle
            .far_grep(generation, named, "needle")
            .unwrap();
        let found = live.search(generation);
        assert_eq!(found.failure, None, "{named}");
        assert_eq!(found.root, root_str(&root), "{named}");
        assert_eq!(
            sites(&found.items),
            [("notes.txt".to_owned(), 3), ("src/main.rs".to_owned(), 2)],
            "{named}"
        );
    }

    // the real-host shape: a file under a folder the start folder lacks
    let gone = login.join("gone").join("Cargo.toml");
    live.engine
        .handle
        .far_grep(3, "gone/Cargo.toml", "needle")
        .unwrap();
    let found = live.search(3);
    assert_eq!(found.failure, Some(FarGrepFailure::Missing));
    assert_eq!(found.root, root_str(&gone));
    assert!(found.items.is_empty(), "{:?}", found.items);
}

#[test]
fn the_far_listing_gives_the_picker_its_files() {
    let scratch = ScratchDir::resolved("far-picker-files").unwrap();
    let root = scratch.path().join("repo");
    tree(&root);
    let live = live();
    live.engine
        .handle
        .list_far_files(5, root_str(&root))
        .unwrap();
    let deadline = Instant::now() + view_test_support::host_deadline(WAIT);
    let (listed_root, mut labels, truncated) = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match live.rx.recv_timeout(left) {
            Ok(Msg::FarPickerFiles {
                generation: 5,
                root,
                items,
                truncated,
                missing: false,
            }) => {
                break (
                    root,
                    items.into_iter().map(|i| i.label).collect::<Vec<_>>(),
                    truncated,
                )
            }
            Ok(_) => {}
            Err(e) => panic!("no listing: {e}"),
        }
    };
    labels.sort();
    assert_eq!(listed_root, root_str(&root));
    assert!(!truncated);
    assert_eq!(labels, ["notes.txt", "src/main.rs"]);
}

/// Prints how long the far editor's loop is held while a search reaches
/// its cap of matches and sends them, read off a 1 ms timer in the
/// editor's own loop.
#[test]
#[ignore = "a measurement: run with --ignored --nocapture"]
fn the_far_editor_stall_for_a_search_at_its_cap() {
    let scratch = ScratchDir::resolved("far-grep-stall").unwrap();
    let root = scratch.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let dir = bin(scratch.path(), &[("rg", fixture("fake-rg-endless"))]);
    let live = live();
    live.path_only(&dir);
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
    std::thread::sleep(Duration::from_secs(1));
    let idle = live.lua(
        "local gap = _G.view_gap / 1e6
        _G.view_gap = 0
        return gap",
        vec![],
    );
    eprintln!("longest the idle editor's loop was held over 1 s: {idle} ms");
    live.engine
        .handle
        .far_grep(1, root_str(&root), "needle")
        .unwrap();
    let found = live.search(1);
    let gap = live.lua(
        "_G.view_beat:stop()
        _G.view_beat:close()
        return _G.view_gap / 1e6",
        vec![],
    );
    let _ = reap(read_pid(&dir.join("rg.pid")));
    eprintln!(
        "{} matches in {} batches; longest the editor's loop was held: {gap} ms",
        found.items.len(),
        found.batches
    );
}
