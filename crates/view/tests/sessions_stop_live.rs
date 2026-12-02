//! `view --kill` against a detached session whose server takes its time to
//! quit: an unforced kill never signals it, and a forced one lets it finish
//! within the grace.
//!
//! Unix only, as `sessions_live.rs` is: a session's server answers on a
//! Unix socket.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::time::{Duration, Instant};

use view_test_support::host_deadline;

mod common;

use common::sessions::{
    assert_refused, dirs, eventually, init_lua, launch_with, running_process, Launch, ServerGuard,
    MARKER,
};

/// A detached session `notes` whose config runs the Lua `leave` makes of
/// its home directory at `VimLeavePre`, and the pid of its server.
fn detached_with_leave(
    label: &str,
    leave: impl FnOnce(&Path) -> String,
) -> (ServerGuard, Launch, u32) {
    let (home, runtime) = dirs(label);
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let leave = leave(home.path());
    let config = format!(
        "{}vim.api.nvim_create_autocmd('VimLeavePre', {{ callback = function() {leave} end }})\n",
        init_lua()
    );
    let mut view = launch_with(home, runtime, &["--detachable"], "notes", &config);
    view.assert_shows(MARKER);
    view.detach();
    let pid = guard.pid().unwrap();
    (guard, view, pid)
}

/// Waits until `at` has passed.
fn wait_past(at: Instant) {
    while Instant::now() < at {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn kill_without_force_never_signals_a_server_slow_to_quit() {
    let (_guard, view, pid) =
        detached_with_leave("stop-slow-unforced", |_| "vim.cmd('sleep 3')".to_owned());
    let started = Instant::now();
    let ran = view.run_cli(&["--kill", "notes"]);
    wait_past(started + Duration::from_millis(2500));
    assert!(
        running_process(pid),
        "an unforced kill signalled a server slow to quit"
    );
    assert_eq!(ran.code, Some(1), "stderr: {}", ran.err);
    assert_eq!(
        ran.err,
        "view: session 'notes' is still running. Use --force to kill it.\n"
    );
    assert!(
        eventually(|| !running_process(pid)),
        "the server never finished its own quit"
    );
}

/// A forced kill writes `qa!` and waits: a `VimLeavePre` that takes a
/// fifth of the grace runs to its end, and the server exits on its own.
#[test]
fn a_forced_kill_lets_a_slow_server_finish_quitting() {
    let (guard, view, pid) = detached_with_leave("stop-slow-forced", |home| {
        format!(
            "vim.cmd('sleep 500m') vim.fn.writefile({{'done'}}, '{}')",
            home.join("left").display()
        )
    });
    let left = view.home.join("left");
    let ran = view.run_cli(&["--kill", "notes", "--force"]);
    assert_eq!(
        (ran.code, ran.out.as_str(), ran.err.as_str()),
        (Some(0), "", "")
    );
    assert_eq!(
        std::fs::read_to_string(&left).ok().as_deref(),
        Some("done\n"),
        "the forced kill cut the server's VimLeavePre short"
    );
    assert!(
        eventually(|| !running_process(pid)),
        "the server outlived --force"
    );
    assert!(!view.socket("notes").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

/// A server whose `VimLeavePre` never returns is killed once the grace
/// has passed, and its socket and pid file go with it.
#[test]
fn a_forced_kill_kills_a_server_that_outlasts_the_grace() {
    let (guard, view, pid) =
        detached_with_leave("stop-hung-forced", |_| "while true do end".to_owned());
    let started = Instant::now();
    let ran = view.run_cli(&["--kill", "notes", "--force"]);
    let took = started.elapsed();
    assert_eq!(
        (ran.code, ran.out.as_str(), ran.err.as_str()),
        (Some(0), "", "")
    );
    let grace = view_engine::process::JOB_KILL_GRACE;
    assert!(took >= grace, "the kill came {took:?} in, inside the grace");
    let deadline = started + host_deadline(grace + Duration::from_secs(5));
    while running_process(pid) {
        assert!(
            Instant::now() < deadline,
            "the hung server outlived --force"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!view.socket("notes").exists(), "the socket was left");
    assert!(!guard.pid_file.exists(), "the pid file was left");
}

#[test]
fn a_forced_kill_of_a_silent_server_with_no_pid_file_says_so() {
    let (guard, view, pid) = detached_with_leave("stop-silent-no-pid", |_| String::new());
    let _ = std::process::Command::new("kill")
        .args(["-STOP", &pid.to_string()])
        .status();
    std::fs::remove_file(&guard.pid_file).unwrap();
    let ran = view.run_cli(&["--kill", "notes", "--force"]);
    assert_refused(
        &ran,
        "session 'notes' does not answer and has no pid file to kill it by.",
    );
    assert!(running_process(pid), "a kill with no pid file signalled");
}

/// A detached session whose only changed buffers are a scratch, a
/// `nowrite` and a terminal buffer, which `:qa` does not ask about:
/// `--list` counts nothing unsaved and `--kill` stops it without
/// `--force`.
#[test]
fn modified_scratch_buffers_neither_count_as_unsaved_nor_stop_a_kill() {
    let (home, runtime) = dirs("stop-scratch");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let config = format!(
        "{}vim.api.nvim_create_autocmd('VimEnter', {{ once = true, callback = function()\n  \
         for _, kind in ipairs({{ 'nofile', 'nowrite' }}) do\n    \
         local buf = vim.api.nvim_create_buf(true, true)\n    \
         vim.bo[buf].buftype = kind\n    \
         vim.api.nvim_buf_set_lines(buf, 0, -1, false, {{ 'scratch' }})\n  \
         end\n  \
         local term = vim.api.nvim_create_buf(true, false)\n  \
         vim.api.nvim_buf_call(term, function() vim.fn.jobstart({{ 'cat' }}, {{ term = true }}) end)\n\
         end }})\n",
        init_lua()
    );
    let mut view = launch_with(home, runtime, &["--detachable"], "notes", &config);
    view.assert_shows(MARKER);
    view.detach();
    let pid = guard.pid().unwrap();
    let address = view.address("notes");
    assert_eq!(
        common::try_remote_expr(
            &address,
            "len(filter(getbufinfo({'bufmodified': 1}), \
             {_, b -> getbufvar(b.bufnr, '&buftype') !=# ''}))"
        )
        .as_deref(),
        Some("3"),
        "the fixture made no changed scratch, nowrite and terminal buffer"
    );
    let listed = view.run_cli(&["--list"]);
    assert!(
        listed.out.contains("0 unsaved"),
        "--list counted a scratch buffer: {}",
        listed.out
    );
    let ran = view.run_cli(&["--kill", "notes"]);
    assert_eq!(
        (ran.code, ran.err.as_str()),
        (Some(0), ""),
        "a scratch buffer stopped --kill: {}",
        ran.err
    );
    assert!(
        eventually(|| !running_process(pid)),
        "the server outlived --kill"
    );
}

/// A server whose `QuitPre` changes a buffer refuses the quit: `--kill`
/// says so in nvim's words, exits 1 and leaves the server running.
#[test]
fn a_refused_quit_is_reported_and_leaves_the_server() {
    let (home, runtime) = dirs("stop-refused");
    let mut guard = ServerGuard::new(runtime.path(), "notes");
    let config = format!(
        "{}vim.api.nvim_create_autocmd('QuitPre', {{ callback = function() \
         vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ 'changed at quit' }}) end }})\n",
        init_lua()
    );
    let mut view = launch_with(home, runtime, &["--detachable"], "notes", &config);
    view.assert_shows(MARKER);
    view.detach();
    let pid = guard.pid().unwrap();
    let ran = view.run_cli(&["--kill", "notes"]);
    assert_eq!(ran.code, Some(1), "stderr: {}", ran.err);
    assert!(
        ran.err
            .starts_with("view: session 'notes': its server refused to quit: ")
            && ran.err.contains("E37"),
        "{}",
        ran.err
    );
    assert!(running_process(pid), "a refused quit stopped the server");
}
