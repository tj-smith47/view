//! Live-nvim proofs of the bridge's branch read: quiet on a machine with no
//! git, bounded behind a git that never answers, ordered when answers come
//! back late, and naming a detached `HEAD` by its short hash.
//!
//! `vim.system` raises when the program it is asked for is not on `PATH`.
//! Raised from the bridge's autocommands, that is an error message at every
//! launch and every buffer change, and view puts a message of that kind
//! behind a prompt that takes the next key typed. Only a live nvim raises
//! it: the chunk's text reads the same with or without a git to find.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Instant;

use view_core::msg::Msg;
use view_engine::process::{Engine, EngineConfig};
use view_test_support::ScratchDir;

/// Where this host's nvim lives, read off the test's own `PATH`.
fn host_nvim() -> PathBuf {
    let name = format!("nvim{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
        .expect("nvim is on this host's PATH")
}

/// A live engine with the bridge registered, the branches it reports, and
/// a way to run Lua in it.
struct Bridge {
    engine: Engine,
    branches: mpsc::Receiver<Msg>,
    _pump: Box<dyn std::any::Any>,
}

impl Bridge {
    /// An engine whose child gets `env` on top of an isolated one.
    fn spawn(env: &[(&str, OsString)]) -> Self {
        let mut cfg = EngineConfig::isolated().with_nvim_bin(host_nvim());
        for (name, value) in env {
            cfg = cfg.with_env(name, value);
        }
        let mut engine = Engine::spawn(cfg).unwrap();
        let channel = engine.api_info.channel_id;
        let (tx, rx) = mpsc::sync_channel(256);
        let pump = engine.start_pump(tx);
        engine
            .handle
            .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
            .unwrap();
        engine.handle.register_bridge(channel).unwrap();
        Self {
            engine,
            branches: rx,
            _pump: Box::new(pump),
        }
    }

    fn lua(&self, chunk: &str) -> rmpv::Value {
        self.engine
            .handle
            .request(
                "nvim_exec_lua",
                vec![rmpv::Value::from(chunk), rmpv::Value::Array(Vec::new())],
            )
            .unwrap()
    }

    /// Fires one of the three events the branch read hangs on.
    fn focus(&self) {
        self.lua("vim.v.errmsg = '' vim.cmd('doautocmd <nomodeline> FocusGained')");
    }

    /// The next branch reported before `deadline`.
    fn next_branch(&self, deadline: Instant) -> Option<String> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.branches.recv_timeout(remaining) {
                Ok(Msg::GitBranchChanged { branch }) => return Some(branch),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }

    /// Why the last read gave no branch, as the bridge keeps it.
    fn refusal(&self) -> Option<String> {
        self.lua("return _G.view_branch and _G.view_branch.error")
            .as_str()
            .map(str::to_owned)
    }
}

/// A `PATH` whose `git` is the stand-in under `scripts/test-fixtures`, with
/// the system's own folders behind it for the tools the stand-in runs.
#[cfg(unix)]
fn stand_in_path() -> OsString {
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-fixtures/git-branch");
    std::env::join_paths([fixture, "/usr/bin".into(), "/bin".into()]).unwrap()
}

/// The stand-in git in `mode`, logging each run to a file in `scratch`.
#[cfg(unix)]
fn stand_in(scratch: &ScratchDir, mode: &str) -> (Bridge, PathBuf) {
    let log = scratch.join("runs.log");
    std::fs::write(&log, "").unwrap();
    let bridge = Bridge::spawn(&[
        ("PATH", stand_in_path()),
        ("VIEW_TEST_GIT_MODE", mode.into()),
        ("VIEW_TEST_GIT_LOG", log.clone().into_os_string()),
    ]);
    (bridge, log)
}

#[cfg(unix)]
fn runs(log: &std::path::Path) -> usize {
    std::fs::read_to_string(log).unwrap().lines().count()
}

#[test]
fn a_branch_read_with_no_git_on_path_reports_no_branch_and_raises_nothing() {
    // the whole of the child's PATH: a folder holding no program at all
    let empty = ScratchDir::new("git-absent-live").unwrap();
    let bridge = Bridge::spawn(&[("PATH", empty.path().as_os_str().to_owned())]);
    assert_eq!(
        bridge.lua("return vim.fn.executable('git')").as_i64(),
        Some(0),
        "the child still finds a git, so this run proves nothing"
    );

    bridge.focus();

    let branch = bridge.next_branch(Instant::now() + common::rpc_deadline());
    let raised = bridge.lua("return vim.v.errmsg");
    assert_eq!(
        branch.as_deref(),
        Some(""),
        "a read that could not start still answers, with no branch; nvim raised {raised:?}"
    );
    assert_eq!(
        raised.as_str(),
        Some(""),
        "the read raised an error message"
    );
    let refusal = bridge.refusal();
    assert!(
        refusal.as_deref().is_some_and(|why| why.contains("git")),
        "the reason the read gave no branch is not kept: {refusal:?}"
    );
}

/// A detached `HEAD` reads as its short hash, the way a statusline in nvim
/// shows it.
#[cfg(unix)]
#[test]
fn a_detached_head_reads_as_its_short_hash() {
    let scratch = ScratchDir::new("git-detached-live").unwrap();
    let (bridge, _log) = stand_in(&scratch, "detached");

    bridge.focus();

    let branch = bridge.next_branch(Instant::now() + common::rpc_deadline());
    assert_eq!(branch.as_deref(), Some("1a2b3c4"));
}

/// A git that never answers, and ignores the stop a timeout sends, holds
/// one read and at most one behind it however many triggers fire, and the
/// read gives up with no branch and says why.
#[cfg(unix)]
#[test]
fn a_git_that_never_answers_holds_one_read_and_gives_up_on_it() {
    let scratch = ScratchDir::new("git-deaf-live").unwrap();
    let (bridge, log) = stand_in(&scratch, "deaf");

    for _ in 0..5 {
        bridge.focus();
    }

    let bound = view_engine::nvim_api::BRANCH_READ_GIVE_UP * 2;
    let branch = bridge.next_branch(Instant::now() + view_test_support::host_deadline(bound));
    let started = runs(&log);
    let refusal = bridge.refusal();
    // the read behind it is as deaf, and is ended here so no stand-in
    // outlives this test
    bridge.lua("local p = _G.view_branch and _G.view_branch.proc if p then p:kill(9) end");
    assert_eq!(branch.as_deref(), Some(""), "{started} reads were started");
    assert!(
        started <= 2,
        "{started} reads were started for five triggers"
    );
    assert_eq!(
        refusal.as_deref(),
        Some("git did not exit after it was stopped")
    );
}

/// A trigger that fires while a slow read is running is answered by a read
/// started after it, and the slow read's answer, which it replaces, is
/// never reported.
#[cfg(unix)]
#[test]
fn a_read_that_answers_late_never_overwrites_a_later_one() {
    let scratch = ScratchDir::new("git-late-live").unwrap();
    let (bridge, log) = stand_in(&scratch, "slow-first");
    let deadline = || {
        Instant::now()
            + view_test_support::host_deadline(view_engine::nvim_api::BRANCH_READ_TIMEOUT * 2)
    };

    bridge.focus();
    let started = deadline();
    while runs(&log) == 0 && Instant::now() < started {
        std::thread::yield_now();
    }
    assert_eq!(runs(&log), 1, "the first read never started");
    bridge.focus();

    let settled = deadline();
    let pace = view_engine::nvim_api::BRANCH_READ_TIMEOUT / 100;
    let mut reported = Vec::new();
    loop {
        if let Ok(Msg::GitBranchChanged { branch }) = bridge.branches.recv_timeout(pace) {
            reported.push(branch);
            continue;
        }
        let idle = bridge
            .lua(
                "local b = _G.view_branch \
                 return b ~= nil and b.proc == nil and not b.again \
                 and b.seq >= 2",
            )
            .as_bool()
            == Some(true);
        if (idle && !reported.is_empty()) || Instant::now() >= settled {
            break;
        }
    }
    assert_eq!(reported, ["new"], "the reads reported, in order");
}
