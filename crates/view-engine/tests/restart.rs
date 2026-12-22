//! `Engine::restart` and the swap file a crash leaves behind, against a real
//! nvim: a child killed out of band is replaced by a live one, an unsaved
//! edit comes back out of nvim's own swap file without anybody answering the
//! prompt that normally guards it, and neither teardown leaves a process
//! behind.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(unix)]
use view_engine::process::RemoteSpec;
use view_engine::process::{
    Engine, EngineConfig, ShutdownPath, SWAP_COPIES_CHUNK, SWAP_RECOVERY_PROBE,
};

mod common;

/// A config with no user configuration, no plugins, no shada and no swap
/// file, matching every other live test here. Built per call rather than
/// cloned: an `EngineConfig` is consumed by the spawn it describes, and a
/// restart is a second spawn.
fn cfg() -> EngineConfig {
    EngineConfig::isolated().with_shutdown_timeout(Duration::from_millis(500))
}

/// A scratch directory under the build tree -- never the system temp dir,
/// which is world-writable -- holding both the file a recovery test edits
/// and the state directory nvim writes that file's swap into.
fn scratch(name: &str) -> PathBuf {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root.pop();
    root.pop();
    let dir = root.join("target").join("view-engine-restart").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Where every session in this file writes its swap files, named by the test
/// rather than read back out of nvim's own state directory.
///
/// nvim resolves that state directory per platform: on unix
/// `$XDG_STATE_HOME/nvim/swap`, on Windows `$XDG_STATE_HOME/nvim-data/swap`
/// (measured on the pinned engine, which honours the variable on both and
/// differs only in the leaf it appends). A test that hard-codes one of those
/// shapes finds an empty directory on the other platform and fails on its own
/// precondition rather than on the behavior it means to measure.
fn swap_dir(dir: &Path) -> PathBuf {
    dir.join("swap")
}

/// The startup command pinning `'directory'` to [`swap_dir`].
///
/// A `--cmd`, because nvim runs those before it opens any file and so before
/// the first swap file is written; a `-c` would arrive after the buffer that
/// already made one. Written as Lua with a long-bracket string so a path
/// carrying Windows separators, spaces or commas needs no `:set` escaping.
/// The trailing `//` is nvim's own request for swap names built from the
/// file's whole path, so two same-named files never collide in one directory.
fn pin_swap_dir(dir: &Path) -> String {
    format!("lua vim.o.directory = [[{}//]]", swap_dir(dir).display())
}

/// A config with swap files enabled and every one of them written under
/// `dir`, so a recovery reads the swap this test made rather than anything
/// the host happens to hold.
fn session(dir: &Path) -> EngineConfig {
    std::fs::create_dir_all(swap_dir(dir)).unwrap();
    EngineConfig::default()
        .with_arg("--clean")
        .with_arg("--cmd")
        .with_arg(pin_swap_dir(dir))
        // a launch from view carries it in the late attach, which no test
        // here makes
        .with_arg("--cmd")
        .with_arg(format!("lua {SWAP_COPIES_CHUNK}"))
        .with_env("XDG_STATE_HOME", dir.join("state"))
        .with_shutdown_timeout(Duration::from_millis(500))
}

/// [`session`], plus the `file` it opens as an argument.
fn editing(dir: &Path, file: &Path) -> EngineConfig {
    session(dir).with_arg(file)
}

/// [`editing`], reached through `scripts/test-fixtures/fake-ssh` rather than
/// by starting a local editor.
///
/// The stand-in reproduces the one client behaviour this path turns on --
/// everything trailing the destination is joined into a single string and
/// handed to a shell to re-parse -- and runs the result on this host, so a
/// swap file the far side writes is one this test can also see. That is what
/// makes the two answers below observable at all: a real far side is a disk
/// no test host can arrange.
#[cfg(unix)]
fn editing_over_ssh(dir: &Path, file: &Path) -> EngineConfig {
    let ssh = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/test-fixtures/fake-ssh")
        .canonicalize()
        .expect("the stand-in client is committed alongside the crate");
    editing(dir, file).with_remote(RemoteSpec::new("view-test-host").with_ssh_bin(ssh))
}

/// The process id of the editor this engine is talking to, asked of that
/// editor rather than recognised off the process table.
///
/// A remote spawn's own [`Engine::pid`] is the client's, and the editor it
/// reaches sits behind however many processes that client made on the way.
/// Only the editor can say which pid is its own, and killing anything else
/// on this shared host is not this test's to do.
#[cfg(unix)]
fn engine_pid(engine: &Engine) -> u32 {
    u32::try_from(number(engine, "getpid()")).expect("a pid fits in u32")
}

/// The swap files nvim has written under `dir` so far.
fn swap_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(swap_dir(dir))
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

/// Replaces the current buffer's text with `text` and flushes nvim's swap
/// file, without ever writing the file to disk.
///
/// nvim flushes the swap on its own schedule ('updatetime'/'updatecount'),
/// which is exactly the pacing that bounds what a real crash recovers;
/// `:preserve` is nvim's own way to ask for that flush now, so a test built
/// on this measures the recovery rather than the flush timer.
fn write_unsaved_edit(engine: &Engine, text: &str) {
    engine
        .handle
        .request_timeout(
            "nvim_buf_set_lines",
            vec![
                0.into(),
                0.into(),
                (-1).into(),
                false.into(),
                rmpv::Value::Array(vec![text.into()]),
            ],
            common::rpc_deadline(),
        )
        .expect("a live engine answers nvim_buf_set_lines");
    engine
        .handle
        .request_timeout(
            "nvim_command",
            vec!["preserve".into()],
            common::rpc_deadline(),
        )
        .expect("a live engine answers :preserve");
}

/// The current buffer's first line, as nvim reports it.
fn first_line(engine: &Engine) -> String {
    let lines = engine
        .handle
        .request_timeout(
            "nvim_buf_get_lines",
            vec![0.into(), 0.into(), (-1).into(), false.into()],
            common::rpc_deadline(),
        )
        .expect("a live engine answers nvim_buf_get_lines");
    lines
        .as_array()
        .and_then(|lines| lines.first())
        .and_then(|line| line.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("nvim_buf_get_lines answered with {lines:?}"))
}

/// How much work this engine's startup brought back out of swap files, per
/// the counter the injected recovery window keeps. Read through `get()`, so
/// an engine that never met a swap file answers 0 rather than failing on a
/// variable nothing ever set.
fn swap_events(engine: &Engine) -> u64 {
    engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from("get(g:, 'view_swap_recovered', 0)")],
            common::rpc_deadline(),
        )
        .expect("a live engine answers nvim_eval")
        .as_u64()
        .expect("the swap-prompt counter is a number")
}

/// What this engine would tell its session went wrong with the recovery it
/// was started for: the failure field of the probe view itself reads.
///
/// Asked through the shipped expression rather than a hand-written copy of
/// it, so a test here measures what a session gets and not what this file
/// thinks it gets.
fn swap_failure(engine: &Engine) -> String {
    let reading = engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from(SWAP_RECOVERY_PROBE)],
            common::rpc_deadline(),
        )
        .expect("a live engine answers nvim_eval");
    reading
        .as_array()
        .and_then(|fields| fields.get(2))
        .and_then(rmpv::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("the swap probe answered with {reading:?}"))
}

/// What `expr` evaluates to in this engine, for the expressions a test here
/// reads as a count or a flag.
fn number(engine: &Engine, expr: &str) -> u64 {
    let value = engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from(expr)],
            common::rpc_deadline(),
        )
        .expect("a live engine answers nvim_eval");
    value
        .as_u64()
        .unwrap_or_else(|| panic!("{expr} answered with {value:?}"))
}

/// One of the globals the recovery window writes, or `<unset>` where it
/// never wrote at all -- the difference between a window that closed and one
/// still recording.
fn swap_global(engine: &Engine, name: &str) -> String {
    let value = engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from(format!(
                "string(get(g:, '{name}', '<unset>'))"
            ))],
            common::rpc_deadline(),
        )
        .expect("a live engine answers nvim_eval");
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("string() answered with {value:?}"))
}

/// Whether the engine's session carries view's own `SwapExists` guard.
///
/// What separates "met no swap prompt" from "had nothing installed to meet
/// one with": a count of zero answered prompts means the first only when the
/// guard that would have answered them is live.
///
/// Asked of view's group by name rather than of the event. nvim ships a
/// `SwapExists` autocommand of its own (`nvim.swapfile`), so a bare
/// `exists('#SwapExists')` answers 1 on a session that carries no view guard
/// at all and proves nothing about the counter beside it.
fn swap_guard_live(engine: &Engine) -> bool {
    engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from(
                "exists('#view_swap_recovery#SwapExists')",
            )],
            common::rpc_deadline(),
        )
        .expect("a live engine answers nvim_eval")
        .as_u64()
        == Some(1)
}

/// Leaves behind exactly what a crash leaves: `file` holding `text` in a
/// flushed swap file, on disk holding whatever it held before, and the
/// process that made the edit killed out of band so nothing cleaned up after
/// it.
fn crash_with_unsaved_edit(dir: &Path, file: &Path, text: &str) {
    let engine = Engine::spawn(editing(dir, file)).unwrap();
    // --embed holds startup until a UI attaches, so the file is not even
    // loaded (and has no swap file) before this
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    write_unsaved_edit(&engine, text);
    crash(engine);
}

/// Kills `engine`'s child out of band and reaps it, so the swap file it
/// leaves belongs to a process the next session will find gone.
///
/// The drop is what reaps: a killed child nothing waited on keeps its
/// process-table entry as a zombie, and nvim reads an owner that still has
/// one as a session that may still be editing the file.
fn crash(engine: Engine) {
    let pid = engine.pid();
    kill_out_of_band(pid);
    drop(engine);
    wait_until_gone(pid);
}

/// Kills `pid` without going through `Engine`, so the teardown a restart
/// performs meets a child that is already gone -- the shape a real crash
/// leaves behind, which the ordinary `Drop` path never produces.
///
/// Per platform for the same reason `common::pid_in_process_table` is: the
/// crash this simulates has to be a real one on the host actually running
/// the test, and neither platform's tool exists on the other.
#[cfg(unix)]
fn kill_out_of_band(pid: u32) {
    let killed = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .expect("kill must run for an out-of-band crash to be simulable");
    assert!(killed.success(), "kill -KILL {pid} failed: {killed:?}");
}

#[cfg(windows)]
fn kill_out_of_band(pid: u32) {
    let killed = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .status()
        .expect("taskkill must run for an out-of-band crash to be simulable");
    assert!(
        killed.success(),
        "taskkill /F /PID {pid} failed: {killed:?}"
    );
}

/// Waits until `pid` has left the process table, or fails: a `kill` that has
/// been sent is not yet a process that has died, and an assertion made
/// against a still-running child would prove nothing about the crash path.
///
/// The entry and not the running state, because what every caller of this
/// one is owed is the reap: a killed child nothing waited on keeps its
/// entry, and nvim reads an owner that still has one as a session that may
/// still be editing the file.
fn wait_until_gone(pid: u32) {
    let deadline = std::time::Instant::now() + common::rpc_deadline();
    while std::time::Instant::now() < deadline {
        if !common::pid_in_process_table(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !common::pid_in_process_table(pid),
        "pid {pid} still in the process table 5s after SIGKILL"
    );
}

/// Waits until `pid` has stopped running, for a caller whose killed child
/// is still owned by a live engine and so has nobody to reap it yet.
///
/// [`common::pid_running`] and not [`common::pid_in_process_table`], which
/// asks who did the reaping: the killed process is the test's own child
/// wherever the stand-in ssh client collapsed into the editor, and then its
/// entry stands until the restart below waits for it. On macOS that is
/// every remote crash here, because `/bin/sh` runs the client's single
/// remote command without forking; on Linux the same shell forks and the
/// editor is a grandchild whose own parent reaps it, which is why the two
/// remote tests failed on one platform and not the other.
#[cfg(unix)]
fn wait_until_not_running(pid: u32) {
    let deadline = std::time::Instant::now() + common::rpc_deadline();
    while std::time::Instant::now() < deadline {
        if !common::pid_running(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !common::pid_running(pid),
        "pid {pid} still running 5s after SIGKILL"
    );
}

/// The distinction [`wait_until_not_running`] rests on, taken against a real
/// zombie rather than argued from the platform's documentation: a child
/// that has exited and nobody has waited for holds its process-table entry
/// and is not running.
#[cfg(unix)]
#[test]
fn a_child_nobody_waited_for_holds_its_entry_and_is_not_running() {
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .expect("a shell must spawn for a zombie to be observable at all");
    let pid = child.id();
    let deadline = std::time::Instant::now() + common::rpc_deadline();
    while common::pid_running(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "the child never exited, so nothing below is about a zombie"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        common::pid_in_process_table(pid),
        "a child nobody has waited for keeps its entry: pid {pid}"
    );
    child.wait().unwrap();
}

/// Whether the engine is at a prompt nobody can answer. `nvim_get_mode` is
/// answered on receipt even then (that is the whole reason the liveness
/// probe rides it), so a live reply is not on its own proof of a usable
/// editor -- this is.
fn blocking(engine: &Engine) -> bool {
    let mode = engine
        .handle
        .request_timeout("nvim_get_mode", vec![], common::rpc_deadline())
        .expect("a live engine answers nvim_get_mode");
    mode.as_map()
        .and_then(|entries| {
            entries
                .iter()
                .find(|(key, _)| key.as_str() == Some("blocking"))
        })
        .and_then(|(_, value)| value.as_bool())
        .expect("nvim_get_mode always reports blocking")
}

#[test]
fn a_restart_after_a_crash_yields_a_live_engine() {
    let engine = Engine::spawn(cfg()).unwrap();
    let dead_pid = engine.pid();
    kill_out_of_band(dead_pid);

    let engine = engine
        .restart(cfg())
        .expect("a crashed engine must restart");

    assert_ne!(
        engine.pid(),
        dead_pid,
        "restart reused the dead child's pid"
    );
    let mode = engine.handle.request("nvim_get_mode", vec![]).unwrap();
    assert!(
        mode.as_map().is_some(),
        "the restarted engine answered nvim_get_mode with {mode:?}"
    );
}

/// The whole point of the recovery, end to end: an edit that was never
/// written to disk comes back from nvim's own swap file, and nothing else
/// does. This is the recovery guarantee the restart claims, stated as a test
/// -- no view-side copy of the text exists to produce it from, and no
/// recovery flag on the replacement's command line either.
#[test]
fn a_restart_recovers_the_unsaved_edit_its_predecessor_left_in_swap() {
    let dir = scratch("recovers-swap");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();

    let engine = Engine::spawn(editing(&dir, &file)).unwrap();
    // --embed holds startup until a UI attaches, so the file is not even
    // loaded (and has no swap file) before this
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    write_unsaved_edit(&engine, "never written to disk");
    assert_eq!(
        swap_files(&dir).len(),
        1,
        "the session must be holding a swap file before it is killed: {:?}",
        swap_files(&dir)
    );
    kill_out_of_band(engine.pid());

    let engine = engine
        .restart(editing(&dir, &file))
        .expect("a crashed engine must restart");
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    assert_eq!(
        first_line(&engine),
        "never written to disk",
        "the restart did not recover the swap file's contents"
    );
    assert!(
        !blocking(&engine),
        "the recovered engine is parked at a prompt nobody can answer"
    );

    assert!(
        !spawned_with(&engine, "-r"),
        "the recovery is the --cmd's SwapExists answer, not a flag view \
         decided from this host's disk: {:?}",
        engine.command_line()
    );
    assert_os_agrees(&engine);
}

/// The other side of the same recovery, and the shape the user's own
/// configuration takes: `swapfile = false` means there is no swap file for
/// a restart to replay, and a restart that passed `-r` anyway handed nvim a
/// recovery that produces no buffer. `create_windows` then leaves through
/// `getout(1)`, which parks at the hit-enter prompt the `E305` raised
/// because a UI is attached -- so the replacement looks alive, answers
/// nothing, and ends the session with exit code 1 at the user's first
/// keystroke, before `VimEnter` ever ran.
///
/// The keystroke is the assertion, not decoration: a replacement parked in
/// `wait_return` answers `nvim_get_mode` no differently from a live one
/// until something satisfies the prompt.
#[test]
fn a_restart_with_no_swap_to_recover_comes_up_editable() {
    let dir = scratch("no-swap");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();

    let engine = Engine::spawn(editing(&dir, &file).with_arg("-n")).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    assert_eq!(
        first_line(&engine),
        "what is on disk",
        "the session must be on the file before its swap is asked about"
    );
    assert!(
        swap_files(&dir).is_empty(),
        "a session with swap files off holds none: {:?}",
        swap_files(&dir)
    );
    kill_out_of_band(engine.pid());

    let engine = engine
        .restart(editing(&dir, &file).with_arg("-n"))
        .expect("a crashed engine must restart");
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    assert!(
        !spawned_with(&engine, "-r"),
        "there was no swap file to recover and the flag ends the child: {:?}",
        engine.command_line()
    );
    assert!(
        swap_files(&dir).is_empty(),
        "the replacement wrote a swap file its predecessor never had: {:?}",
        swap_files(&dir)
    );
    engine.handle.input("ihello-after-restart<Esc>").unwrap();
    assert_eq!(
        first_line(&engine),
        "hello-after-restartwhat is on disk",
        "the replacement took the user's keys instead of leaving on them"
    );
    assert!(
        !blocking(&engine),
        "the replacement is parked at a prompt nobody can answer"
    );
    assert_os_agrees(&engine);
}

/// The far side's own disk answers, on the spawn where this host's cannot.
///
/// A remote engine's swap file sits on the machine the editor runs on, and
/// nothing this host can stat says whether it is there. Both answers are
/// pinned here because only one of them used to be reachable: an earlier
/// build read "remote" as "assume the swap is there", so the absent case
/// handed the far replacement `-r` for a swap that was gone and parked it at
/// nvim's hit-enter prompt, where the user's first keystroke ends the
/// session with exit code 1 -- over ssh, where no capture harness reaches.
#[cfg(unix)]
#[test]
fn a_remote_restart_recovers_the_far_sides_swap_and_never_guesses_at_it() {
    let dir = scratch("remote-recovers-swap");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();

    let engine = Engine::spawn(editing_over_ssh(&dir, &file)).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    write_unsaved_edit(&engine, "never written to disk");
    assert_eq!(
        swap_files(&dir).len(),
        1,
        "the far session must be holding a swap file before it is killed: {:?}",
        swap_files(&dir)
    );
    let far = engine_pid(&engine);
    kill_out_of_band(far);
    wait_until_not_running(far);

    let engine = engine
        .restart(editing_over_ssh(&dir, &file))
        .expect("a crashed remote engine must restart");
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    assert!(
        !spawned_recovering(&engine),
        "the flag would be this host's guess about the far side's disk: {:?}",
        short_command_line(&engine)
    );
    assert_eq!(
        first_line(&engine),
        "never written to disk",
        "the far replacement did not recover the swap file its predecessor left"
    );
    assert_eq!(
        swap_events(&engine),
        1,
        "the recovery must be the one the injected window counted, not a \
         buffer that merely looks right"
    );
    assert_not_parked(&engine);
}

/// The answer the old reading could not give: a remote session whose swap is
/// gone -- `swapfile = false`, the user's own configuration, and what `-n`
/// leaves here -- comes up on the file and takes the user's keys.
///
/// The keystroke is the assertion. A replacement parked in `wait_return`
/// answers `nvim_get_mode` no differently from a live one until something
/// satisfies the prompt, and what satisfies it is the first key the user
/// sends.
#[cfg(unix)]
#[test]
fn a_remote_restart_with_no_swap_left_comes_up_on_the_file_and_takes_the_users_keys() {
    let dir = scratch("remote-no-swap");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();

    let engine = Engine::spawn(editing_over_ssh(&dir, &file).with_arg("-n")).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    assert_eq!(
        first_line(&engine),
        "what is on disk",
        "the far session must be on the file before its swap is asked about"
    );
    assert!(
        swap_files(&dir).is_empty(),
        "a session with swap files off holds none: {:?}",
        swap_files(&dir)
    );
    let far = engine_pid(&engine);
    kill_out_of_band(far);
    wait_until_not_running(far);

    let engine = engine
        .restart(editing_over_ssh(&dir, &file).with_arg("-n"))
        .expect("a crashed remote engine must restart");
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    assert!(
        !spawned_recovering(&engine),
        "there was no swap file on the far side and the flag ends the child: {:?}",
        short_command_line(&engine)
    );
    engine.handle.input("ihello-after-restart<Esc>").unwrap();
    assert_eq!(
        first_line(&engine),
        "hello-after-restartwhat is on disk",
        "the far replacement took the user's keys instead of leaving on them"
    );
    assert_not_parked(&engine);
}

/// The surfaces left attached by a `[native]` table that turns
/// `notifications` and `palette` off -- the shipped `minimal` fixture's own
/// config, and the set the supervision bench cell runs under. nvim keeps its
/// message area there, writes the recovery report into the grid, and parks on
/// a hit-enter prompt as soon as that report overflows the last row.
const NVIM_OWNS_MESSAGES: &[&str] = &["ext_linegrid", "ext_tabline"];

/// Fails when the session is parked at a prompt nobody typed at.
///
/// Both halves are asked because neither alone answers it. A hit-enter prompt
/// swallows every *deferred* request for as long as it stands, so a session
/// that answers `nvim_eval` at all is past it; `nvim_get_mode` is answered
/// from the prompt itself and says which prompt, so a bare timeout would
/// report only that nvim went quiet.
fn assert_not_parked(engine: &Engine) {
    let deferred = engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from("1")],
            common::rpc_deadline(),
        )
        .is_ok();
    assert!(
        deferred,
        "the session answered no deferred request: it is parked at a prompt \
         nobody can answer (blocking = {})",
        blocking(engine)
    );
    assert!(
        !blocking(engine),
        "the session is at a prompt nobody can answer"
    );
}

/// The startup that hands the replacement its predecessor's work, under the
/// ext set that leaves nvim its own message area: the report nvim writes
/// about the recovery must not be left standing as a hit-enter prompt, which
/// gates every deferred request the session owes -- view's own swap probe
/// among them, so the user would be told nothing about the recovery either.
#[test]
fn a_restart_recovers_without_parking_when_nvim_owns_the_message_area() {
    let dir = scratch("recovers-swap-grid-messages");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();

    let engine = Engine::spawn(editing(&dir, &file)).unwrap();
    engine.handle.ui_attach(80, 24, NVIM_OWNS_MESSAGES).unwrap();
    write_unsaved_edit(&engine, "never written to disk");
    kill_out_of_band(engine.pid());

    let engine = engine
        .restart(editing(&dir, &file))
        .expect("a crashed engine must restart");
    engine.handle.ui_attach(80, 24, NVIM_OWNS_MESSAGES).unwrap();

    assert_not_parked(&engine);
    assert_eq!(
        first_line(&engine),
        "never written to disk",
        "the restart did not recover the swap file's contents"
    );
}

/// The same guarantee for the other startup that replays a swap: a plain
/// spawn carries no `-r`, meets the prompt through `SwapExists` instead, and
/// writes the same report once the answer is given.
#[test]
fn an_answered_prompt_leaves_no_park_when_nvim_owns_the_message_area() {
    let dir = scratch("answered-prompt-grid-messages");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "never written to disk");

    let engine = Engine::spawn(editing(&dir, &file)).unwrap();
    engine.handle.ui_attach(80, 24, NVIM_OWNS_MESSAGES).unwrap();

    assert_not_parked(&engine);
    assert_eq!(
        first_line(&engine),
        "never written to disk",
        "the session came up on the file as it is on disk, discarding what \
         the swap held"
    );
}

/// The bound on the redraw the two tests above ask for: only a recovery's own
/// report may be taken away. Everything else nvim's message area holds at the
/// end of a startup is the user's config talking, hit-enter prompt included,
/// and clearing that would silence a session's own output on every launch
/// under this ext set.
///
/// `-c` runs after the files are opened and before `VimEnter`, which is
/// exactly the window the guard governs, so a config printing more lines than
/// the message area holds leaves the prompt standing where the redraw would
/// be issued.
#[test]
fn a_startup_that_recovered_nothing_leaves_its_own_messages_standing() {
    let dir = scratch("noisy-config-grid-messages");
    let engine = Engine::spawn(
        session(&dir)
            .with_arg("-c")
            .with_arg("echo \"one\\ntwo\\nthree\""),
    )
    .unwrap();
    engine.handle.ui_attach(80, 24, NVIM_OWNS_MESSAGES).unwrap();

    // the attach returns while the startup that raises the prompt is still
    // running, and the prompt swallows every deferred request, so there is no
    // barrier to order this behind -- only the fast reading, taken until it
    // answers or the bound runs out
    let deadline = common::rpc_poll_deadline();
    while !blocking(&engine) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        blocking(&engine),
        "the session's own startup output was cleared away by a redraw no \
         recovery asked for"
    );
}

/// The other bound, at the crossing the code guard alone was answering for:
/// a swap whose owner is still editing, met by a session that gave nvim the
/// message area back. nvim decides that case itself (`e`, with a `W325`
/// warning), and both halves of the answer have to survive this ext set --
/// the work stays with its owner, and the warning stays where nvim put it,
/// which is the only account either session has that two editors are over one
/// file.
#[test]
fn a_live_owners_swap_is_left_alone_when_nvim_owns_the_message_area() {
    let dir = scratch("live-owner-grid-messages");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();

    let owner = Engine::spawn(editing(&dir, &file)).unwrap();
    owner.handle.ui_attach(80, 24, NVIM_OWNS_MESSAGES).unwrap();
    write_unsaved_edit(&owner, "the owner is still editing this");
    assert!(
        !swap_files(&dir).is_empty(),
        "the owner flushed no swap file, so the second session below would \
         meet no prompt at all"
    );

    let second = Engine::spawn(editing(&dir, &file)).unwrap();
    second.handle.ui_attach(80, 24, NVIM_OWNS_MESSAGES).unwrap();

    assert_not_parked(&second);
    assert_eq!(
        first_line(&second),
        "what is on disk",
        "the second session recovered a swap its owner is still editing"
    );
    assert!(
        swap_guard_live(&second),
        "the session carries no SwapExists guard, so a count of zero \
         answered prompts says nothing"
    );
    assert_eq!(
        swap_events(&second),
        0,
        "view answered a prompt nvim had already decided for a live owner"
    );
    assert_eq!(
        swap_global(&second, "view_swap_reported"),
        "'<unset>'",
        "the startup opened a recovery window over a swap it recovered \
         nothing from, and so redrew nvim's W325 away"
    );
    assert_eq!(
        first_line(&owner),
        "the owner is still editing this",
        "the owner lost the edit it never wrote"
    );
}

/// The prompt an embedded engine cannot ask: a session started over a
/// crashed one's swap file is not handed `-r` (only a restart is), so it
/// meets nvim's own `[O]pen/[E]dit/[R]ecover/[D]elete/[Q]uit` question the
/// way any other editor would -- except that this one has no terminal of its
/// own to ask through, and would park there until something answered.
#[test]
fn a_session_started_over_a_crashed_ones_swap_recovers_without_asking() {
    let dir = scratch("recovers-without-asking");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "never written to disk");

    let engine = Engine::spawn(editing(&dir, &file)).unwrap();
    assert!(
        !spawned_with(&engine, "-r"),
        "this is a plain spawn, not a restart: {:?}",
        engine.command_line()
    );
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    // read first, and through an ordinary request, because that is the
    // barrier the two assertions below need: `nvim_get_mode` is answered on
    // receipt even while nvim is still starting up, so a verdict taken
    // before an ordinary request has come back is a verdict about a session
    // that had not reached the file yet
    let recovered = first_line(&engine);
    assert_eq!(
        recovered, "never written to disk",
        "the session came up on the file as it is on disk, discarding what \
         the swap held"
    );
    assert!(
        !blocking(&engine),
        "the engine is parked at a swap prompt nobody can answer"
    );
    assert_eq!(
        swap_events(&engine),
        1,
        "the swap file this test left was not met as a SwapExists event"
    );
}

/// The bound on whose swap may be recovered: an owner that is still editing.
/// Recovering there would hand a second session the first one's unsaved work
/// while the first goes on editing it, and the two would part with divergent
/// copies of one file and nothing on screen to say either happened. nvim
/// decides that case itself (`W325`, edit the file as it is on disk), and a
/// guard that answered anyway would overrule it.
#[test]
fn a_session_started_over_a_live_engines_swap_leaves_the_owner_its_work() {
    let dir = scratch("live-owner-swap");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();

    let owner = Engine::spawn(editing(&dir, &file)).unwrap();
    // --embed holds startup until a UI attaches, so the file is not even
    // loaded (and has no swap file) before this
    owner
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    write_unsaved_edit(&owner, "the owner is still editing this");
    assert!(
        !swap_files(&dir).is_empty(),
        "the owner flushed no swap file, so the second session below would \
         meet no prompt at all"
    );

    let second = Engine::spawn(editing(&dir, &file)).unwrap();
    second
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    assert_eq!(
        first_line(&second),
        "what is on disk",
        "the second session recovered a swap its owner is still editing"
    );
    assert!(
        swap_guard_live(&second),
        "the session carries no SwapExists guard, so a count of zero \
         answered prompts says nothing"
    );
    assert_eq!(
        swap_events(&second),
        0,
        "view answered a prompt nvim had already decided for a live owner"
    );
    assert!(
        !blocking(&second),
        "the second engine is parked at a swap prompt nobody can answer"
    );
    assert_eq!(
        first_line(&owner),
        "the owner is still editing this",
        "the owner lost the edit it never wrote"
    );
}

/// The migrated vimrc nvim passes through verbatim, and the one line in it
/// that reaches this guard: a bare `autocmd!` claims the autocommands from
/// there on, and would delete an ungrouped guard along with everything else.
/// The group is what survives it, so a recovery that would have hung the
/// session still happens under a config that asked for no autocommands at
/// all.
#[test]
fn a_vimrc_clearing_every_autocommand_leaves_the_swap_guard_standing() {
    let dir = scratch("vimrc-clears-autocmds");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();
    let vimrc = dir.join("init.vim");
    // the second line is what proves `-u` was honoured at all: a vimrc nvim
    // never sourced would leave the guard standing for the wrong reason
    std::fs::write(&vimrc, "autocmd!\nlet g:vimrc_ran = 1\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "never written to disk");

    let engine = Engine::spawn(
        session(&dir)
            .with_arg("-u")
            .with_arg(&vimrc)
            .with_arg(&file),
    )
    .unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    let sourced = engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from("get(g:, 'vimrc_ran', 0)")],
            common::rpc_deadline(),
        )
        .expect("a live engine answers nvim_eval")
        .as_u64();
    assert_eq!(
        sourced,
        Some(1),
        "nvim never sourced the vimrc, so this test cleared no autocommands"
    );
    assert!(
        swap_guard_live(&engine),
        "the vimrc's autocmd! deleted the swap guard"
    );
    assert_eq!(
        first_line(&engine),
        "never written to disk",
        "the session came up on the file as it is on disk, discarding what \
         the swap held"
    );
    assert_eq!(
        swap_events(&engine),
        1,
        "the swap file this test left was not met as a SwapExists event"
    );
    assert!(
        !blocking(&engine),
        "the engine is parked at a swap prompt nobody can answer"
    );
}

/// The window a startup flag cannot reach: the swap file is met by an open
/// the user asks for long after the session came up, where `-r` (an argument
/// nvim reads once) has nothing left to say. The autocommand covers it
/// because it lives for the session, not for its startup.
#[test]
fn a_file_opened_mid_session_over_a_swap_recovers_without_parking_the_editor() {
    let dir = scratch("mid-session-swap");
    let file = dir.join("notes.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "typed after the last write");

    // no file argument at all, so this session meets nothing at startup
    let engine = Engine::spawn(session(&dir)).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    engine
        .handle
        .request_timeout(
            "nvim_command",
            vec![rmpv::Value::from(format!("edit {}", file.display()))],
            common::rpc_deadline(),
        )
        .expect("an open over a swap file must return, not park inside :edit");

    assert!(
        !blocking(&engine),
        "the engine is parked at a swap prompt nobody can answer"
    );
    assert_eq!(
        first_line(&engine),
        "typed after the last write",
        "the open discarded what the swap held"
    );

    // and it is answered without reopening the window a startup's reading
    // comes from. `VimEnter` is the only thing that closes that window and
    // it cannot fire twice, so a window reopened here would stay open for
    // the rest of the session -- attributing every later error to a
    // recovery and counting every modified buffer as work it brought back.
    // What the session says about its recovery is settled at startup; a
    // mid-session open leaves nvim's own report standing instead.
    for name in [
        "view_swap_recovered",
        "view_swap_reported",
        "view_swap_error",
    ] {
        assert_eq!(
            swap_global(&engine, name),
            "'<unset>'",
            "a swap met mid-session wrote g:{name}, so the startup's \
             recovery window is open again with nothing left to close it"
        );
    }
}

/// The file a parked config's planted `v:errmsg` names, which is the whole
/// of what separates a recovery's own failure from an error raised while the
/// recovery is still ahead of it.
enum ErrorNaming {
    /// The swap-creation failure standing for the file this spawn was told
    /// to recover: the recovery's own, and the one nvim paints nothing for.
    TheRecoveryTarget,
    /// The same code standing for a file the config went looking for on its
    /// own account, with the recovery not yet begun.
    AnotherFile,
    /// A swap-creation failure whose message quotes no path at all, spawned
    /// alongside a directory operand resolving to the working directory --
    /// which is what an empty match names once `fnamemodify(':p')` has
    /// answered for it.
    NothingAtAll,
}

/// Parks a `-r` startup inside its own config over an intact swap, with the
/// planted error standing for one of [`ErrorNaming`]'s shapes, and answers
/// what the probe's failure field reads there.
///
/// All three shapes are real. A recovery that cannot create the swap file
/// for the buffer it recovers into raises `E303` naming its own target and
/// gives up, leaving an empty buffer nvim says nothing about; a config that
/// cannot create one for a file of its own raises the same code naming that
/// file; and the rest of that family (`E300`, `E301`, `E302`, `E304`) names
/// nothing at all, which must not be read as naming whatever the working
/// directory happens to be. Nothing else about them differs where the
/// reading can see it, so the file the message names is the whole
/// discrimination and every direction is pinned from here.
///
/// The error is planted rather than provoked because the provoking needs a
/// directory the host will refuse to write into, which is a privilege
/// question rather than an engine one; the end-to-end leg for the genuine
/// shape lives in view-oracle's pty suite, which can arrange that.
fn failure_read_from_a_config_park(scratch_name: &str, planted: ErrorNaming) -> String {
    let dir = scratch(scratch_name);
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "never written to disk");
    let (error, operand) = match planted {
        ErrorNaming::TheRecoveryTarget => (
            format!(
                "E303: Unable to open swap file for \"{}\", recovery impossible",
                file.display()
            ),
            None,
        ),
        ErrorNaming::AnotherFile => (
            format!(
                "E303: Unable to open swap file for \"{}\", recovery impossible",
                dir.join("something-else.txt").display()
            ),
            None,
        ),
        ErrorNaming::NothingAtAll => (
            "E300: Swap file already exists (symlink attack?)".to_string(),
            Some("."),
        ),
    };
    let vimrc = dir.join("init.vim");
    // the swap is intact and the recovery has not begun: nvim opens the
    // files it was given after sourcing, so this parks in front of it. The
    // markers either side of the prompt are what makes the park measurable
    // -- `nvim_get_mode` reports a session waiting inside `input()` as an
    // ordinary cmdline mode, so it cannot tell one from a startup that
    // finished
    std::fs::write(
        &vimrc,
        format!(
            "let v:errmsg = '{error}'\n\
             let g:reached_the_park = 1\n\
             call input('parked> ')\n\
             let g:left_the_park = 1\n"
        ),
    )
    .unwrap();

    let mut config = session(&dir)
        .with_arg("-u")
        .with_arg(&vimrc)
        .with_arg("-r")
        .with_arg(&file);
    if let Some(operand) = operand {
        config = config.with_arg(operand);
    }
    let engine = Engine::spawn(config).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    // sourcing runs after the attach, so the park is something to wait for
    // rather than something to read once
    let deadline = std::time::Instant::now() + common::rpc_deadline_for(2);
    while std::time::Instant::now() < deadline
        && number(&engine, "get(g:, 'reached_the_park', 0)") == 0
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        number(&engine, "get(g:, 'reached_the_park', 0)"),
        1,
        "the config never ran, so this test never reached the reading a park \
         is the only way to take"
    );
    let failure = swap_failure(&engine);
    assert_eq!(
        number(&engine, "get(g:, 'left_the_park', 0)"),
        0,
        "the prompt returned on its own, so the reading above was taken of a \
         startup that was never parked"
    );
    assert_eq!(
        number(&engine, "v:vim_did_enter"),
        0,
        "the startup finished, so the reading above came from the window and \
         not from the park"
    );
    failure
}

/// The reading that has to survive a config: a startup told to recover, and
/// parked by something that is not the recovery.
///
/// nvim answers RPC while it waits at a prompt, which is the whole reason
/// the failure reading is taken before `VimEnter` -- a recovery that could
/// not open its swap file parks there, and a session that stayed silent
/// would leave the user an empty buffer with no account of it. But a config
/// that parks a `-r` startup meets every condition that reading tests: no
/// file has been read, the startup has not finished, and the spawn asked for
/// a recovery.
///
/// Read as the recovery's, it becomes the worst wording view has: the user
/// is told the recovery failed and the buffer they are looking at is empty.
#[test]
fn a_config_error_that_parks_a_recovering_startup_is_not_its_recoverys_failure() {
    assert_eq!(
        failure_read_from_a_config_park("park-on-config-error", ErrorNaming::AnotherFile),
        "",
        "an error a config raised for a file of its own was read as the \
         failure of a recovery that has not started"
    );
}

/// The reading that has to survive a message with no path in it. Only
/// `E303` of the swap-creation family quotes one, and the file the message
/// names is what admits the family at all, so the four that name nothing
/// have to be refused by that same test rather than answered for.
///
/// The working directory is what answers for them if the emptiness goes
/// untested, and a directory operand is an ordinary way to start the editor,
/// so the shape is reachable rather than contrived: a restart carries `-r`
/// for whatever it was given, including `.`.
#[test]
fn an_error_naming_no_file_at_all_is_not_read_as_naming_the_recovery_target() {
    assert_eq!(
        failure_read_from_a_config_park("park-naming-nothing", ErrorNaming::NothingAtAll),
        "",
        "an error that quotes no path at all was read as naming a file this \
         spawn was told to recover, which only the working directory could \
         have answered for"
    );
}

/// The other direction, and the one a family keyed on the code alone gets
/// wrong: the same code, standing for the file this spawn was told to
/// recover, is the recovery's own failure and has to be said.
///
/// The engine gives up on the recovery there and paints nothing, so a
/// reading that dropped this leaves an empty buffer, a swap banner naming a
/// recovery that did not happen, and no account of it anywhere on screen.
#[test]
fn an_error_naming_the_file_a_startup_was_told_to_recover_is_that_recoverys_failure() {
    assert!(
        failure_read_from_a_config_park("park-naming-the-target", ErrorNaming::TheRecoveryTarget)
            .starts_with("E303: Unable to open swap file"),
        "a recovery that could not make its own swap file went unsaid, which \
         is the one failure nvim itself says nothing about"
    );
}

/// The disconfirm, and the bound on what the autocommand is allowed to do: a
/// crash with nothing unsaved still leaves a swap file behind (nvim writes
/// one the moment a buffer loads, not when it is first modified), but it
/// holds nothing the file on disk does not. nvim answers that case itself --
/// no `SwapExists` event is raised at all -- so a session that meets one
/// must show no sign of a recovery it never performed.
#[test]
fn a_crash_with_nothing_unsaved_raises_no_swap_event_at_all() {
    let dir = scratch("clean-crash");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "what is on disk\n").unwrap();

    let engine = Engine::spawn(editing(&dir, &file)).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    // proves the buffer really loaded, so the swap file asserted below is
    // this session's rather than the trace of a startup that never got there
    assert_eq!(first_line(&engine), "what is on disk");
    crash(engine);
    assert!(
        !swap_files(&dir).is_empty(),
        "the crash left no swap file, so this test cannot tell a swap that \
         raises no event from one that was never there"
    );

    let engine = Engine::spawn(editing(&dir, &file)).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();

    assert!(
        swap_guard_live(&engine),
        "the session carries no SwapExists guard, so a count of zero \
         answered prompts says nothing"
    );
    assert_eq!(
        swap_events(&engine),
        0,
        "a swap file holding nothing unsaved was answered as a recovery"
    );
    assert_eq!(
        first_line(&engine),
        "what is on disk",
        "the session came up holding something other than the file on disk"
    );
    assert!(
        !blocking(&engine),
        "the engine is parked at a swap prompt nobody can answer"
    );
}

/// The falsifier for the flag's condition, and the reason it has one: `-r`
/// with no file to act on lists every swap file it can find, parks the
/// engine at the prompt that acknowledges the list, and exits. A restart
/// with nothing to recover must therefore carry no flag at all, and must
/// still be an editor once a UI attaches.
#[test]
fn a_restart_with_no_file_to_recover_carries_no_flag_and_stays_usable() {
    let engine = Engine::spawn(cfg()).unwrap();
    kill_out_of_band(engine.pid());
    let engine = engine
        .restart(cfg())
        .expect("a crashed engine must restart");

    assert!(
        !spawned_with(&engine, "-r"),
        "a restart with no file to recover must not ask nvim to list swap \
         files: {:?}",
        engine.command_line()
    );
    assert_os_agrees(&engine);

    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    assert!(
        !blocking(&engine),
        "the restarted engine is parked at a prompt nobody can answer"
    );
    let sum = engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from("6 * 7")],
            common::rpc_deadline(),
        )
        .unwrap();
    assert_eq!(
        sum.as_u64(),
        Some(42),
        "the restarted engine cannot evaluate"
    );
}

/// Two crashes in a row, the second arriving immediately after the recovery
/// from the first: every child this test starts is reaped, so no zombie
/// survives either teardown.
#[test]
fn a_second_crash_restarts_again_and_leaves_no_zombie() {
    let engine = Engine::spawn(cfg()).unwrap();
    let first = engine.pid();
    kill_out_of_band(first);
    let engine = engine.restart(cfg()).expect("the first restart must work");

    let second = engine.pid();
    kill_out_of_band(second);
    let engine = engine.restart(cfg()).expect("the second restart must work");

    let third = engine.pid();
    assert!(
        first != second && second != third && first != third,
        "three spawns must be three processes: {first}, {second}, {third}"
    );
    engine.handle.request("nvim_get_mode", vec![]).unwrap();
    drop(engine);

    for pid in [first, second, third] {
        wait_until_gone(pid);
    }
}

/// A restart whose replacement cannot start at all reports the failure
/// rather than handing back an engine that is not there. The old child is
/// already gone by then, which is why the caller owes the user a report
/// instead of a silent retry.
#[test]
fn a_restart_that_cannot_come_back_up_reports_it() {
    let engine = Engine::spawn(cfg()).unwrap();
    let dead_pid = engine.pid();
    kill_out_of_band(dead_pid);

    let failed = engine
        .restart(cfg().with_nvim_bin("view-no-such-nvim-binary"))
        .err();

    assert!(
        matches!(failed, Some(view_engine::EngineError::Io(_))),
        "a restart that cannot spawn must report it, got {failed:?}"
    );
    wait_until_gone(dead_pid);
}

/// A wedge is a fact about the engine that was there, never about the one
/// that replaced it. Carrying the old watch across the restart would carry
/// its unanswered probes and their accumulated silence with it, and the
/// replacement -- healthy, answering, seconds old -- would read as wedged on
/// the very first observation, re-raising the banner and the modal it just
/// recovered from.
#[test]
fn a_restart_never_inherits_the_dead_engines_wedge() {
    let (tx, _rx) = std::sync::mpsc::sync_channel(64);
    let mut engine = Engine::spawn(cfg()).unwrap();
    let _ = engine.start_pump(tx.clone());
    // a probe that is genuinely outstanding: the engine's reply reaches the
    // pump's sink, and nothing in this test folds it back through
    // `record_ack`, so the watch keeps waiting for it exactly as a loop
    // stalled past the threshold would
    engine.heartbeat.prober().tick(&engine.handle).unwrap();
    let wedged_at = std::time::Instant::now() + view_engine::HEARTBEAT_WEDGE_THRESHOLD;
    assert_eq!(
        engine.heartbeat.observe_at(false, wedged_at),
        view_engine::Liveness::Wedged,
        "the test never reached the wedge it means to restart out of"
    );

    kill_out_of_band(engine.pid());
    let mut engine = engine.restart(cfg()).expect("a wedged engine must restart");
    let _ = engine.start_pump(tx);

    assert_eq!(
        engine.heartbeat.observe_at(false, wedged_at),
        view_engine::Liveness::Alive,
        "the restarted engine inherited its predecessor's wedge"
    );
    // an armed watch always names a deadline, so the reading that separates
    // a fresh cadence from an inherited wedge is which one: nothing
    // outstanding arms the whole prospective window (one probe interval
    // before the next probe is even owed, plus the threshold it would then
    // have to go unanswered for), while a carried-over wedge would arm the
    // threshold's own look-again and nothing longer
    let armed = engine
        .heartbeat
        .poll_deadline()
        .expect("an armed watch owes the loop a wakeup");
    assert!(
        armed > view_engine::HEARTBEAT_WEDGE_THRESHOLD,
        "the restarted engine owes an answer to a probe it was never sent: {armed:?}"
    );
}

/// Whether the engine's child was handed `flag`, according to the command
/// line the spawn itself recorded.
///
/// The authority on every platform: `Engine::command_line` is read off the
/// `Command` that was spawned, so an assertion made against it is an
/// assertion about what the child actually received rather than about a
/// rule re-derived from the config a second time.
fn spawned_with(engine: &Engine, flag: &str) -> bool {
    engine.command_line().iter().any(|arg| arg == flag)
}

/// Whether nvim was handed its recovery flag, asked in the one shape that
/// answers for both kinds of spawn: a local child's argument vector carries
/// the flag as a token of its own, and a remote child's whole invocation is
/// one shell-quoted string joined with spaces.
///
/// The remote half splits rather than searching for the quoted flag, because
/// `SWAP_RECOVERY_CHUNK` carries `'-r'` in its own text -- it is the argv test
/// that opens the recovery window -- and a substring match reads every spawn
/// as recovering.
#[cfg(unix)]
fn spawned_recovering(engine: &Engine) -> bool {
    engine.command_line().iter().any(|arg| {
        let text = arg.to_string_lossy();
        text == "-r" || text.split(' ').any(|token| token == "'-r'")
    })
}

/// The command line with every `--cmd` chunk elided, so a failure names the
/// arguments it is about instead of republishing two kilobytes of Lua.
#[cfg(unix)]
fn short_command_line(engine: &Engine) -> Vec<String> {
    engine
        .command_line()
        .iter()
        .map(|arg| {
            let text = arg.to_string_lossy();
            match text.char_indices().nth(120) {
                Some((at, _)) => format!("{}...", &text[..at]),
                None => text.into_owned(),
            }
        })
        .collect()
}

/// Cross-checks the recorded command line against the one the OS reports for
/// the running child, so a recording that stopped matching reality is caught
/// rather than believed. Linux only: `/proc` is the one place a spawned
/// process's argv is readable without cooperation from the process.
#[cfg(target_os = "linux")]
fn assert_os_agrees(engine: &Engine) {
    let pid = engine.pid();
    let raw = std::fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap_or_else(|e| panic!("/proc/{pid}/cmdline unreadable: {e}"));
    assert!(
        !raw.is_empty(),
        "pid {pid} has an empty command line: it is a zombie, not a running engine"
    );
    let os: Vec<String> = raw
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    let recorded: Vec<String> = engine
        .command_line()
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        os, recorded,
        "the OS reports a command line the spawn did not record"
    );
}

/// The cross-check is a Linux-only extra, never the assertion itself: every
/// test above asserts through [`spawned_with`], which answers on every
/// platform.
#[cfg(not(target_os = "linux"))]
fn assert_os_agrees(_engine: &Engine) {}

/// The answer to `expr`, as nvim's `string()` writes it.
fn text(engine: &Engine, expr: &str) -> String {
    engine
        .handle
        .request_timeout(
            "nvim_eval",
            vec![rmpv::Value::from(format!("string({expr})"))],
            common::rpc_deadline(),
        )
        .unwrap_or_else(|error| panic!("{expr}: {error:?}"))
        .as_str()
        .expect("string() answers with a string")
        .to_owned()
}

fn command(engine: &Engine, line: &str) {
    engine
        .handle
        .request_timeout("nvim_command", vec![line.into()], common::rpc_deadline())
        .unwrap_or_else(|error| panic!("{line}: {error:?}"));
}

/// An engine started from `cfg` with a UI attached.
fn attached(cfg: EngineConfig) -> Engine {
    let engine = Engine::spawn(cfg).unwrap();
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    engine
}

/// `file` open in a running editor: from its start, or through an `:edit`
/// made later.
fn opened(dir: &Path, file: &Path, mid_session: bool) -> Engine {
    if !mid_session {
        return attached(editing(dir, file));
    }
    let engine = attached(session(dir));
    command(&engine, &format!("edit {}", file.display()));
    engine
}

/// [`editing`] with `lua` run ahead of it, which stands in for a disk or a
/// kill the editor meets while it works on its swap files.
fn editing_with(dir: &Path, file: &Path, lua: &str) -> EngineConfig {
    session(dir)
        .with_arg("--cmd")
        .with_arg(format!("lua {lua}"))
        .with_arg(file)
}

/// The endings of the swap files under `dir`, sorted.
fn swap_endings(dir: &Path) -> Vec<String> {
    let mut endings: Vec<String> = swap_files(dir)
        .iter()
        .filter_map(|path| Some(path.extension()?.to_string_lossy().into_owned()))
        .collect();
    endings.sort();
    endings
}

/// The swap file under `dir` that ends in `ending`.
fn swap_ending_in(dir: &Path, ending: &str) -> PathBuf {
    swap_files(dir)
        .into_iter()
        .find(|path| path.extension().is_some_and(|had| had == ending))
        .unwrap_or_else(|| panic!("no .{ending} among {:?}", swap_endings(dir)))
}

/// Ends the editor without saving, which removes its own swap files.
fn quit(engine: Engine) {
    let pid = engine.pid();
    let outcome = engine.shutdown().unwrap();
    assert_eq!(outcome.path, ShutdownPath::Graceful, "{outcome:?}");
    wait_until_gone(pid);
}

/// Whether view says unsaved text is still in a swap file, on whichever
/// of its two routes the open took.
fn told_of_copies(engine: &Engine, mid_session: bool) -> bool {
    if mid_session {
        text(engine, "execute('messages')").contains("is still in a swap file")
    } else {
        text(engine, "get(g:, 'view_swap_kept', [])") != "[]"
    }
}

/// Lines enough for several blocks of a swap file, each holding `word`.
const LINES: usize = 3000;

/// Replaces the whole buffer with [`LINES`] lines of `word` and leaves them
/// in the swap file alone.
fn type_lines(engine: &Engine, word: &str) {
    command(
        engine,
        &format!(
            "call setline(1, map(range({LINES}), '\"{word} \" .. v:val .. repeat(\"x\", 40)'))"
        ),
    );
    command(engine, "preserve");
}

/// How many lines of the buffer hold `word`, out of how many.
fn lines_of(engine: &Engine, word: &str) -> (u64, u64) {
    (
        number(
            engine,
            &format!("len(filter(getline(1, '$'), 'v:val =~# \"^{word} \"'))"),
        ),
        number(engine, "line('$')"),
    )
}

/// Every line of [`type_lines`], as [`lines_of`] counts them.
const WHOLE: (u64, u64) = (LINES as u64, LINES as u64);

/// A file of [`LINES`] lines, so text taken from it by mistake is told from
/// text that came out of a swap file.
fn many_lines(dir: &Path) -> PathBuf {
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk 0\n".repeat(LINES)).unwrap();
    file
}

/// A recovery the person saved is over: the file opens as it was saved, with
/// no swap file left to bring the older text back.
fn saved_work_stays_saved(dir: &Path, file: &Path, open: impl Fn() -> EngineConfig) {
    std::fs::write(file, "disk\n").unwrap();
    crash_with_unsaved_edit(dir, file, "lost");
    let engine = attached(open());
    assert_eq!(first_line(&engine), "lost");
    engine.handle.input("ggOnewer<Esc>").unwrap();
    assert_eq!(first_line(&engine), "newer");
    command(&engine, "write");
    assert_eq!(swap_endings(dir), ["swp"]);
    quit(engine);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "newer\nlost\n");

    let engine = attached(open());
    assert_eq!(
        first_line(&engine),
        "newer",
        "the open brought back the text from before the save"
    );
    assert_eq!(number(&engine, "&modified"), 0);
    assert_eq!(swap_events(&engine), 0);
    assert_eq!(swap_failure(&engine), "");
    quit(engine);
    assert_eq!(swap_files(dir), Vec::<PathBuf>::new());
}

#[test]
fn work_saved_after_a_recovery_is_what_the_next_open_shows() {
    let dir = scratch("saved-after-recovery");
    let file = dir.join("doc.txt");
    saved_work_stays_saved(&dir, &file, || editing(&dir, &file));
}

#[cfg(unix)]
#[test]
fn work_saved_after_a_far_recovery_is_what_the_next_open_shows() {
    let dir = scratch("far-saved-after-recovery");
    let file = dir.join("doc.txt");
    saved_work_stays_saved(&dir, &file, || editing_over_ssh(&dir, &file));
}

/// Two crashes before any save. The second open meets both copies, asks
/// nothing, and shows the text of the later one with no line taken from the
/// disk. The save then ends it: the older copy stays readable and never comes
/// back over the saved file.
#[test]
fn a_second_crash_before_a_save_brings_back_the_newest_text_and_asks_nothing() {
    for mid_session in [false, true] {
        let dir = scratch(&format!("crash-twice-{mid_session}"));
        let file = many_lines(&dir);
        let engine = opened(&dir, &file, mid_session);
        type_lines(&engine, "first");
        crash(engine);

        let engine = opened(&dir, &file, mid_session);
        assert_eq!(lines_of(&engine, "first"), WHOLE, "{mid_session}");
        // one typed key writes the swap file as it stands, with none of the
        // renumbering a `:preserve` does
        command(&engine, "set updatecount=1");
        engine.handle.input("ggOsecond 0<Esc>").unwrap();
        assert_eq!(first_line(&engine), "second 0", "{mid_session}");
        crash(engine);
        assert_eq!(swap_endings(&dir), ["swo", "swp"], "{mid_session}");

        let engine = opened(&dir, &file, mid_session);
        assert_not_parked(&engine);
        assert_eq!(first_line(&engine), "second 0", "{mid_session}");
        assert_eq!(
            lines_of(&engine, "first"),
            (WHOLE.0, WHOLE.1 + 1),
            "{mid_session}: some lines came from the disk"
        );
        assert!(told_of_copies(&engine, mid_session), "{mid_session}");
        command(&engine, "write");
        quit(engine);
        assert_eq!(swap_endings(&dir), ["swo"], "{mid_session}");

        let engine = opened(&dir, &file, mid_session);
        assert_eq!(first_line(&engine), "second 0", "{mid_session}");
        assert_eq!(number(&engine, "&modified"), 0, "{mid_session}");
        quit(engine);
    }
}

/// Text typed after the save is recovered too: the buffer is back on the one
/// swap file name nvim looks at.
#[test]
fn a_crash_after_the_save_brings_back_what_was_typed_since() {
    let dir = scratch("crash-after-save");
    let file = many_lines(&dir);
    let engine = opened(&dir, &file, false);
    type_lines(&engine, "first");
    crash(engine);
    let engine = opened(&dir, &file, false);
    command(&engine, "write");
    type_lines(&engine, "later");
    crash(engine);
    let engine = opened(&dir, &file, false);
    assert_eq!(lines_of(&engine, "later"), WHOLE);
    assert_eq!(number(&engine, "&modified"), 1);
}

/// Writes `host` over the host name in the header of the swap file at
/// `swap`, as an editor in a container or on another machine leaves it.
fn from_host(swap: &Path, host: &str) {
    let mut bytes = std::fs::read(swap).unwrap();
    // `struct block0`: two bytes of id, ten of version, sixteen of numbers
    // and forty of user name come before forty of host name
    let at = 68;
    bytes[at..at + 40].fill(0);
    bytes[at..at + host.len()].copy_from_slice(host.as_bytes());
    std::fs::write(swap, bytes).unwrap();
}

/// nvim reads the owner of another host's swap file as gone. It is brought
/// back as before, the person is told, and no save removes or moves it.
#[test]
fn a_swap_file_from_another_host_is_kept_and_named() {
    for mid_session in [false, true] {
        let dir = scratch(&format!("other-host-{mid_session}"));
        let file = dir.join("doc.txt");
        std::fs::write(&file, "disk\n").unwrap();
        crash_with_unsaved_edit(&dir, &file, "theirs");
        let swap = swap_ending_in(&dir, "swp");
        from_host(&swap, "elsewhere");
        let before = std::fs::read(&swap).unwrap();

        let engine = opened(&dir, &file, mid_session);
        assert_eq!(first_line(&engine), "theirs", "{mid_session}");
        assert!(told_of_copies(&engine, mid_session), "{mid_session}");
        command(&engine, "write");
        quit(engine);
        assert_eq!(std::fs::read(&swap).unwrap(), before, "{mid_session}");
    }
}

/// A copy a running editor holds is neither read nor touched, whichever name
/// it has.
#[test]
fn a_swap_file_a_running_editor_holds_is_left_alone() {
    for beside_a_crash in [false, true] {
        let dir = scratch(&format!("live-{beside_a_crash}"));
        let file = dir.join("doc.txt");
        std::fs::write(&file, "disk\n").unwrap();
        if beside_a_crash {
            crash_with_unsaved_edit(&dir, &file, "crashed");
        }
        let answer = "vim.api.nvim_create_autocmd('SwapExists', { \
                      callback = function() vim.v.swapchoice = 'e' end })";
        let running = attached(editing_with(&dir, &file, answer));
        write_unsaved_edit(&running, "running");
        let held = swap_ending_in(&dir, if beside_a_crash { "swo" } else { "swp" });

        let engine = opened(&dir, &file, false);
        assert_not_parked(&engine);
        assert_eq!(first_line(&engine), "disk", "{beside_a_crash}");
        assert_eq!(told_of_copies(&engine, false), beside_a_crash);
        command(&engine, "write");
        quit(engine);
        assert!(held.exists(), "{beside_a_crash}");
        assert_eq!(first_line(&running), "running", "{beside_a_crash}");
        quit(running);
    }
}

/// A swap file that names another file: a folder copied with the swap files
/// in it. The save goes to the file that was opened, and nothing is deleted.
#[test]
fn a_save_after_a_recovery_never_lands_in_another_file() {
    for crashes in [1, 2] {
        let dir = scratch(&format!("copied-folder-{crashes}"));
        let (one, two) = (dir.join("one"), dir.join("two"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        let file = one.join("doc.txt");
        std::fs::write(&file, "disk\n").unwrap();
        let beside = |file: &Path| {
            session(&dir)
                .with_arg("--cmd")
                .with_arg("set directory=.")
                .with_arg(file)
        };
        for _ in 0..crashes {
            let engine = attached(beside(&file));
            write_unsaved_edit(&engine, "unsaved");
            crash(engine);
        }
        let mut copied = 0;
        for entry in std::fs::read_dir(&one).unwrap().flatten() {
            std::fs::copy(entry.path(), two.join(entry.file_name())).unwrap();
            copied += 1;
        }
        assert_eq!(copied, 1 + crashes);

        let moved = two.join("doc.txt");
        let engine = attached(beside(&moved));
        assert_not_parked(&engine);
        assert!(told_of_copies(&engine, false), "{crashes}");
        assert_eq!(
            text(&engine, "expand('%:p')"),
            format!("'{}'", moved.display())
        );
        write_unsaved_edit(&engine, "saved here");
        command(&engine, "write");
        quit(engine);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "disk\n");
        assert_eq!(std::fs::read_to_string(&moved).unwrap(), "saved here\n");
        assert_eq!(std::fs::read_dir(&two).unwrap().count(), copied);
    }
}

/// nvim expands a `$` in the name it takes from a header, and reads `[id]` in
/// a file name as a pattern. The first opens as it is on disk with a notice,
/// the second is recovered, and the buffer keeps its name either way.
#[cfg(unix)]
#[test]
fn a_name_nvim_would_expand_keeps_the_buffer_on_its_own_file() {
    for (name, shown) in [("cost$HOME.txt", "disk"), ("[id].txt", "unsaved")] {
        for crashes in [1, 2] {
            let dir = scratch(&format!("odd-name-{shown}-{crashes}"));
            let file = dir.join(name);
            std::fs::write(&file, "disk\n").unwrap();
            for _ in 0..crashes {
                crash_with_unsaved_edit(&dir, &file, "unsaved");
            }
            let engine = attached(editing(&dir, &file));
            assert_not_parked(&engine);
            assert_eq!(first_line(&engine), shown, "{name} {crashes}");
            assert_eq!(
                text(&engine, "bufname()"),
                format!("'{}'", file.display()),
                "{name} {crashes}"
            );
            assert_eq!(
                told_of_copies(&engine, false),
                shown == "disk" || crashes == 2,
                "{name} {crashes}"
            );
            quit(engine);
        }
    }
}

/// A swap file that cannot be read whole stays where it is after a save,
/// byte for byte.
#[test]
fn a_recovery_that_raised_an_error_deletes_nothing() {
    for (code, bytes) in [("", 0), ("E309", 4096), ("E312", 8192)] {
        for mid_session in [false, true] {
            let case = format!("fault-{bytes}-{mid_session}");
            let dir = scratch(&case);
            let file = many_lines(&dir);
            let engine = opened(&dir, &file, false);
            type_lines(&engine, "first");
            crash(engine);
            let swap = swap_ending_in(&dir, "swp");
            let whole = std::fs::read(&swap).unwrap();
            std::fs::write(&swap, &whole[..bytes]).unwrap();

            let (engine, said) = if mid_session {
                let engine = attached(session(&dir));
                // nvim hands the error of a read to whoever asked for it
                let answer = engine.handle.request_timeout(
                    "nvim_command",
                    vec![format!("edit {}", file.display()).into()],
                    common::rpc_deadline(),
                );
                assert_not_parked(&engine);
                let shown = text(&engine, "execute('messages')");
                (engine, format!("{answer:?} {shown}"))
            } else {
                let engine = attached(editing(&dir, &file));
                assert_not_parked(&engine);
                let shown = swap_failure(&engine);
                (engine, shown)
            };
            assert!(said.contains(code), "{case}: {said}");
            command(&engine, "write!");
            quit(engine);
            assert_eq!(std::fs::read(&swap).unwrap(), whole[..bytes], "{case}");
        }
    }
}

/// The newest copy is half written, or a buffer already has its name so that
/// nvim refuses to read it (`E95`). The next older one comes back whole, and
/// the one that was not read survives the save.
#[test]
fn a_copy_that_was_not_read_is_never_deleted() {
    for refused in [false, true] {
        let dir = scratch(&format!("not-read-{refused}"));
        let file = many_lines(&dir);
        for word in ["first", "second"] {
            let engine = attached(editing(&dir, &file));
            type_lines(&engine, word);
            crash(engine);
        }
        let newest = swap_ending_in(&dir, "swo");
        let engine = if refused {
            let engine = attached(session(&dir));
            let add = format!(
                "call bufload(bufadd('{}'))",
                newest.display().to_string().replace('\'', "''")
            );
            command(&engine, &add);
            command(&engine, &format!("edit {}", file.display()));
            engine
        } else {
            let whole = std::fs::read(&newest).unwrap();
            std::fs::write(&newest, &whole[..4096]).unwrap();
            attached(editing(&dir, &file))
        };
        let before = std::fs::read(&newest).unwrap();
        assert_not_parked(&engine);
        assert_eq!(lines_of(&engine, "first"), WHOLE, "{refused}");
        assert_eq!(swap_failure(&engine), "", "{refused}");
        assert!(told_of_copies(&engine, refused), "{refused}");
        command(&engine, "write");
        quit(engine);
        assert_eq!(std::fs::read(&newest).unwrap(), before, "{refused}");
    }
}

/// Only a write of the whole buffer to its own file is a save.
#[test]
fn a_write_that_is_no_save_deletes_nothing() {
    let dir = scratch("no-save");
    let file = many_lines(&dir);
    let engine = attached(editing(&dir, &file));
    type_lines(&engine, "first");
    crash(engine);

    let engine = attached(editing(&dir, &file));
    let old = swap_ending_in(&dir, "swp");
    let other = dir.join("other.txt");
    for line in [
        format!("write {}", other.display()),
        "1,2write!".to_owned(),
        "set nomodified".to_owned(),
        "1,2write!".to_owned(),
        "set cpoptions+=+".to_owned(),
        format!("write! {}", other.display()),
    ] {
        command(&engine, &line);
        assert!(old.exists(), "{line}");
        assert_eq!(swap_endings(&dir), ["swo", "swp"], "{line}");
    }
    command(&engine, "write!");
    assert_eq!(swap_endings(&dir), ["swp"]);
    quit(engine);
    assert_eq!(swap_files(&dir), Vec::<PathBuf>::new());
}

#[test]
fn a_swap_file_that_cannot_be_deleted_is_reported_once() {
    let dir = scratch("delete-refused");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "lost");
    let refuse = "vim.uv.fs_unlink = function() return nil, 'EPERM' end";
    let engine = attached(editing_with(&dir, &file, refuse));
    let said = |engine: &Engine| {
        text(engine, "execute('messages')")
            .matches("The old swap file of doc.txt could not be removed.")
            .count()
    };
    command(&engine, "write");
    assert_eq!(said(&engine), 1);
    command(&engine, "write");
    assert_eq!(said(&engine), 1);
    assert_eq!(swap_endings(&dir), ["swo", "swp"]);
}

/// The editor ends itself at each moment view's own Lua works on the swap
/// files. The next open asks nothing and shows the text every time, from the
/// swap file before the save and from the saved file after it.
#[cfg(unix)]
#[test]
fn a_kill_while_the_swap_files_change_loses_nothing() {
    let kill = "vim.uv.kill(vim.uv.os_getpid(), 'sigkill')";
    let at = |line: &str, turn: u8, after: bool| {
        let (before, after) = if after { ("", kill) } else { (kill, "") };
        format!(
            "local cmd, seen = vim.cmd, 0 \
             vim.cmd = setmetatable({{}}, {{ __index = cmd, \
             __call = function(_, line, ...) \
             local hit = type(line) == 'string' \
             and line:find('{line}', 1, true) \
             seen = seen + (hit and 1 or 0) \
             hit = hit and seen == {turn} \
             if hit then {before} end \
             local got = cmd(line, ...) \
             if hit then {after} end \
             return got end }})"
        )
    };
    let unlink = |body: &str| {
        format!("local call = vim.uv.fs_unlink vim.uv.fs_unlink = function(...) {body} end")
    };
    let moments = [
        ("recovered", at("silent preserve", 1, false), false),
        ("blocks-written", at("silent preserve", 1, true), false),
        ("pointers-written", at("silent preserve", 2, true), false),
        ("marked", at("setlocal modified", 1, true), false),
        ("saved", unlink(kill), true),
        ("deleted", unlink(&format!("call(...) {kill}")), true),
        ("closed", at("setlocal noswapfile", 1, true), true),
        ("reopened", at("setlocal swapfile", 1, true), true),
    ];
    let cases = moments
        .iter()
        .flat_map(|moment| [(moment, false), (moment, true)]);
    for ((moment, lua, saved), mid_session) in cases {
        let saved = *saved;
        let dir = scratch(&format!("kill-{moment}-{mid_session}"));
        let file = many_lines(&dir);
        let engine = attached(editing(&dir, &file));
        type_lines(&engine, "first");
        crash(engine);

        let engine = Engine::spawn(editing_with(&dir, &file, lua)).unwrap();
        let pid = engine.pid();
        // the editor dies inside one of these requests
        let _ = engine.handle.ui_attach(80, 24, view_engine::UI_EXT_OPTIONS);
        if saved {
            let _ = engine.handle.request_timeout(
                "nvim_command",
                vec!["write".into()],
                common::rpc_deadline(),
            );
        }
        wait_until_not_running(pid);
        drop(engine);
        wait_until_gone(pid);

        let engine = opened(&dir, &file, mid_session);
        assert_not_parked(&engine);
        assert_eq!(lines_of(&engine, "first"), WHOLE, "{moment}");
        assert_eq!(
            number(&engine, "&modified"),
            u64::from(!saved),
            "{moment}: {:?}",
            swap_endings(&dir)
        );
        command(&engine, "call setline(1, 'edited since')");
        command(&engine, "write");
        quit(engine);
        let engine = opened(&dir, &file, mid_session);
        assert_eq!(first_line(&engine), "edited since", "{moment}");
        assert_eq!(number(&engine, "&modified"), 0, "{moment}");
        quit(engine);
    }
}

/// A `SwapExists` handler in the person's own config runs after view's and
/// its answer is the one that counts, with one copy and with two.
#[test]
fn the_answer_of_a_handler_in_the_config_is_kept() {
    for (answer, endings) in [("o", 1), ("e", 1), ("d", 0)] {
        for crashes in [1, 2] {
            let case = format!("own-answer-{answer}-{crashes}");
            let dir = scratch(&case);
            let file = dir.join("doc.txt");
            std::fs::write(&file, "disk\n").unwrap();
            for _ in 0..crashes {
                crash_with_unsaved_edit(&dir, &file, "unsaved");
            }
            let own = format!(
                "vim.api.nvim_create_autocmd('SwapExists', {{ \
                 callback = function() vim.v.swapchoice = '{answer}' end }})"
            );
            let engine = attached(editing_with(&dir, &file, &own));
            assert_not_parked(&engine);
            assert_eq!(first_line(&engine), "disk", "{case}");
            assert_eq!(swap_endings(&dir).len(), crashes + endings, "{case}");
            // nothing was recovered, so a save has nothing to clear
            let before = swap_files(&dir).len();
            if answer != "o" {
                command(&engine, "write");
            }
            assert_eq!(swap_files(&dir).len(), before, "{case}");
        }
    }
}

/// An `.svg` is read by view's own hand-off, which carries the answer to the
/// read it makes and fires fewer read events than nvim does.
#[test]
fn an_edited_image_source_is_recovered_and_its_swap_file_goes_with_the_save() {
    for crashes in [1, 2] {
        let dir = scratch(&format!("handoff-{crashes}"));
        let file = dir.join("drawing.svg");
        std::fs::write(&file, "<svg/>\n").unwrap();
        for turn in 1..=crashes {
            crash_with_unsaved_edit(&dir, &file, &format!("<svg>{turn}</svg>"));
        }
        let engine = attached(session(&dir));
        engine.handle.register_open_handoff(true, true).unwrap();
        command(&engine, &format!("edit {}", file.display()));
        assert_not_parked(&engine);
        assert_eq!(first_line(&engine), format!("<svg>{crashes}</svg>"));
        assert_eq!(number(&engine, "line('$')"), 1);
        command(&engine, "write");
        quit(engine);
        assert_eq!(swap_endings(&dir).len(), crashes - 1);
    }
}

/// An open that meets no swap file reads none of the recovery's Lua.
#[test]
fn an_open_with_nothing_to_recover_starts_no_recovery() {
    let dir = scratch("nothing-to-recover");
    let file = many_lines(&dir);
    let engine = attached(editing(&dir, &file));
    command(&engine, "write");
    assert_eq!(number(&engine, "exists('#view_swap_copies')"), 0);
    assert!(!told_of_copies(&engine, false));
    quit(engine);

    crash_with_unsaved_edit(&dir, &file, "lost");
    let engine = attached(editing(&dir, &file));
    assert_eq!(number(&engine, "exists('#view_swap_copies')"), 1);
}

/// Two folders in `'directory'`, each with a copy of the file. nvim would ask
/// which one to read.
fn two_folders(dir: &Path, file: &Path) -> EngineConfig {
    std::fs::create_dir_all(dir.join("other")).unwrap();
    session(dir)
        .with_arg("--cmd")
        .with_arg(format!(
            "lua vim.o.directory = [[{}//,{}//]]",
            swap_dir(dir).display(),
            dir.join("other").display()
        ))
        .with_arg(file)
}

/// The copy in the first folder is read and goes with the save. The other one
/// is neither read nor removed, and nothing is asked, whatever the first copy
/// is like.
#[test]
fn a_copy_in_a_second_swap_folder_is_never_asked_about_or_deleted() {
    let cases = [
        ("mine", "doc.txt", "mine", 0),
        ("another-host", "doc.txt", "mine", 1),
        ("not-a-swap-file", "doc.txt", "disk", 1),
        ("odd-name", "doc ~x.txt", "disk", 1),
    ];
    for (case, name, shown, left) in cases {
        let dir = scratch(&format!("two-folders-{case}"));
        let file = dir.join(name);
        std::fs::write(&file, "disk\n").unwrap();
        crash_with_unsaved_edit(&dir, &file, "other");
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let swap = swap_ending_in(&dir, "swp");
        let other = other.join(swap.file_name().unwrap());
        std::fs::rename(&swap, &other).unwrap();
        crash_with_unsaved_edit(&dir, &file, "mine");
        match case {
            "another-host" => from_host(&swap, "elsewhere"),
            "not-a-swap-file" => std::fs::write(&swap, "nothing").unwrap(),
            _ => {}
        }
        let before = std::fs::read(&other).unwrap();

        let engine = attached(two_folders(&dir, &file));
        assert_not_parked(&engine);
        assert_eq!(first_line(&engine), shown, "{case}");
        assert_eq!(told_of_copies(&engine, false), left == 1, "{case}");
        engine.handle.input("Gotyped<Esc>").unwrap();
        assert_eq!(number(&engine, "line('$')"), 2, "{case}");
        command(&engine, "write");
        quit(engine);
        assert_eq!(swap_files(&dir).len(), left, "{case}");
        assert_eq!(std::fs::read(&other).unwrap(), before, "{case}");
    }
}

/// Two editors open one crashed file at the same moment, and one of them
/// saves. The unsaved text is in the file or in a swap file afterwards.
#[test]
fn two_editors_that_open_a_crashed_file_together_lose_nothing() {
    let dir = scratch("opened-together");
    let file = dir.join("doc.txt");
    for round in 0..10 {
        for swap in swap_files(&dir) {
            std::fs::remove_file(swap).unwrap();
        }
        std::fs::write(&file, "disk\n").unwrap();
        crash_with_unsaved_edit(&dir, &file, "unsaved");
        let start = std::sync::Barrier::new(2);
        let open = || {
            let engine = Engine::spawn(editing(&dir, &file)).unwrap();
            start.wait();
            engine
                .handle
                .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
                .unwrap();
            engine
        };
        let (one, two) = std::thread::scope(|scope| {
            let two = scope.spawn(open);
            (open(), two.join().unwrap())
        });
        assert_not_parked(&one);
        assert_not_parked(&two);
        one.handle.input("Gotyped<Esc>").unwrap();
        assert_eq!(number(&one, "line('$')"), 2, "{round}");
        command(&one, "write!");
        crash(one);
        crash(two);
        let holds = |path: &Path| {
            let bytes = std::fs::read(path).unwrap();
            bytes.windows(7).any(|at| at == b"unsaved")
        };
        assert!(
            holds(&file) || swap_files(&dir).iter().any(|swap| holds(swap)),
            "round {round}: the unsaved text is in no file"
        );
    }
}

/// The buffer is read again before the save: from an older copy, from the
/// disk after another program changed the file, or by an `:edit!` no
/// autocommand sees. The save then writes other text, and the copy stays.
#[test]
fn a_buffer_read_again_before_the_save_keeps_the_swap_file() {
    for case in ["recover", "changed", "unseen"] {
        let dir = scratch(&format!("read-again-{case}"));
        let file = dir.join("doc.txt");
        std::fs::write(&file, "disk\n").unwrap();
        crash_with_unsaved_edit(&dir, &file, "older");
        crash_with_unsaved_edit(&dir, &file, "newer");
        let newest = swap_ending_in(&dir, "swo");
        let before = std::fs::read(&newest).unwrap();

        let engine = attached(editing(&dir, &file));
        assert_eq!(first_line(&engine), "newer", "{case}");
        let shown = match case {
            "recover" => {
                let older = swap_ending_in(&dir, "swp").display().to_string();
                command(&engine, &format!("recover! {}", older.replace('%', "\\%")));
                "older"
            }
            "changed" => {
                std::fs::write(&file, "another program\n").unwrap();
                command(
                    &engine,
                    "autocmd FileChangedShell * let v:fcs_choice = 'reload'",
                );
                command(&engine, "checktime");
                "another program"
            }
            _ => {
                command(&engine, "set shortmess+=A");
                command(&engine, "noautocmd edit!");
                "disk"
            }
        };
        assert_eq!(first_line(&engine), shown, "{case}");
        command(&engine, "call append(0, 'typed')");
        command(&engine, "write!");
        quit(engine);
        assert!(
            std::fs::read(&newest).unwrap() == before,
            "{case}: the copy nothing was saved from is gone"
        );
    }
}

/// A bare `autocmd!` in the person's config leaves the recovery in place.
#[test]
fn a_config_that_clears_every_autocommand_keeps_the_recovery() {
    let dir = scratch("cleared-autocommands");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "older");
    crash_with_unsaved_edit(&dir, &file, "newer");
    let engine = attached(editing_with(&dir, &file, "vim.cmd('autocmd!')"));
    assert_not_parked(&engine);
    assert_eq!(first_line(&engine), "newer");
    command(&engine, "write");
    quit(engine);
    assert_eq!(swap_endings(&dir), ["swo"]);
}

/// A handler that writes nowhere and announces a write is no save.
#[test]
fn an_announced_write_that_wrote_nothing_deletes_nothing() {
    let dir = scratch("announced-write");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "unsaved");
    let engine = attached(editing(&dir, &file));
    command(
        &engine,
        "autocmd BufWriteCmd <buffer> setlocal nomodified \
         | doautocmd <nomodeline> BufWritePost",
    );
    command(&engine, "write");
    assert_eq!(swap_endings(&dir), ["swo", "swp"]);
    command(&engine, "autocmd! BufWriteCmd");
    command(&engine, "write");
    assert_eq!(swap_endings(&dir), ["swp"]);
    quit(engine);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "unsaved\n");
    assert_eq!(swap_files(&dir), Vec::<PathBuf>::new());
}

/// Another editor crashed under the same swap file name since the recovery,
/// so the file there holds text nobody has read. A coarse clock gives both
/// writings one time, and the size or the inode tells them apart.
#[test]
fn a_copy_written_again_since_the_recovery_is_kept() {
    for differs in ["time", "size", "inode"] {
        let dir = scratch(&format!("written-again-{differs}"));
        let file = dir.join("doc.txt");
        std::fs::write(&file, "disk\n").unwrap();
        crash_with_unsaved_edit(&dir, &file, "unsaved");
        let copy = swap_ending_in(&dir, "swp");
        let time = std::fs::metadata(&copy).unwrap().modified().unwrap();
        let engine = attached(editing(&dir, &file));
        assert_eq!(first_line(&engine), "unsaved");
        let mut bytes = std::fs::read(&copy).unwrap();
        if differs == "size" {
            bytes.extend([0; 4096]);
        }
        let written = dir.join("written");
        let target = if differs == "inode" { &written } else { &copy };
        std::fs::write(target, &bytes).unwrap();
        if differs != "time" {
            let again = std::fs::File::options().write(true).open(target).unwrap();
            again.set_modified(time).unwrap();
        }
        if differs == "inode" {
            std::fs::rename(&written, &copy).unwrap();
        }
        command(&engine, "write");
        quit(engine);
        assert_eq!(swap_endings(&dir), ["swp"], "{differs}");
        assert!(std::fs::read(&copy).unwrap() == bytes, "{differs}");
    }
}

/// Two views recovered one crash. The first saved, typed on and crashed, which
/// left a newer copy under the first name. A save in the second view leaves it
/// there, and the next open offers it.
#[test]
fn a_newer_crash_of_another_view_is_offered_after_a_save_in_this_one() {
    let dir = scratch("newer-crash");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "unsaved");
    let first = swap_ending_in(&dir, "swp");
    let here = attached(editing(&dir, &file));
    assert_eq!(first_line(&here), "unsaved");

    // the other view ends with its swap file under the first name, which a
    // folder of its own gives it at once
    let elsewhere = dir.join("elsewhere");
    let other = attached(editing(&elsewhere, &file));
    write_unsaved_edit(&other, "unsaved");
    command(&other, "write");
    write_unsaved_edit(&other, "typed later");
    crash(other);
    std::fs::rename(swap_ending_in(&elsewhere, "swp"), &first).unwrap();

    write_unsaved_edit(&here, "saved here");
    command(&here, "write!");
    quit(here);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved here\n");

    let engine = attached(editing(&dir, &file));
    assert_not_parked(&engine);
    assert_eq!(first_line(&engine), "typed later");
    assert_eq!(number(&engine, "&modified"), 1);
    quit(engine);
}

/// A kill between taking a later name and the rename leaves an empty file. One
/// copy from another host beside it is still the only copy.
#[test]
fn an_empty_file_beside_a_copy_from_another_host_does_not_hide_it() {
    let dir = scratch("empty-beside-foreign");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "theirs");
    let swap = swap_ending_in(&dir, "swp");
    from_host(&swap, "elsewhere");
    let before = std::fs::read(&swap).unwrap();
    std::fs::write(swap.with_extension("swo"), "").unwrap();
    let engine = attached(editing(&dir, &file));
    assert_not_parked(&engine);
    assert_eq!(first_line(&engine), "theirs");
    assert!(told_of_copies(&engine, false));
    command(&engine, "write");
    quit(engine);
    assert_eq!(std::fs::read(&swap).unwrap(), before);
}

/// With nvim drawing its own messages, a notice wider than the window takes
/// one line of it and stops at no prompt.
#[test]
fn a_kept_copy_is_named_without_a_prompt_when_nvim_owns_the_message_area() {
    for name in [
        "doc.txt",
        "文書文書文書文書文書文書文書文書文書文書文書文書.txt",
    ] {
        let dir = scratch(&format!("kept-grid-messages-{}", name.len()));
        let file = dir.join(name);
        std::fs::write(&file, "disk\n").unwrap();
        crash_with_unsaved_edit(&dir, &file, "older");
        crash_with_unsaved_edit(&dir, &file, "newer");
        let engine = Engine::spawn(session(&dir)).unwrap();
        engine.handle.ui_attach(80, 24, NVIM_OWNS_MESSAGES).unwrap();
        command(&engine, &format!("edit {}", file.display()));
        assert_not_parked(&engine);
        assert_eq!(first_line(&engine), "newer");
        let said = text(&engine, "execute('messages')");
        assert!(said.contains("Unsaved text of "), "{said}");
        assert!(said.contains('…'), "{said}");
    }
}

/// A config that deletes the group of the recovery's autocommands gets no
/// error from a later read of the buffer.
#[test]
fn a_reload_after_the_recovery_group_is_deleted_raises_nothing() {
    let dir = scratch("deleted-group");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "unsaved");
    let engine = attached(editing(&dir, &file));
    assert_eq!(first_line(&engine), "unsaved");
    command(
        &engine,
        "lua vim.api.nvim_del_augroup_by_name('view_swap_copies')",
    );
    command(&engine, "let v:errmsg = ''");
    command(&engine, "set shortmess+=A");
    command(&engine, "noautocmd edit!");
    assert_eq!(first_line(&engine), "disk");
    assert_eq!(text(&engine, "v:errmsg"), "''");
}

/// nvim raises `E297` once for a swap file it cannot write, so the person is
/// told by whoever took that turn. The error is a stand-in for a full disk.
#[test]
fn a_recovered_text_with_no_room_for_its_swap_file_is_reported_once() {
    let dir = scratch("no-room");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "unsaved");
    let full = "local cmd = vim.cmd \
         vim.cmd = setmetatable({}, { __index = cmd, \
         __call = function(_, line, ...) \
         if line == 'silent preserve' and not told then told = true \
         error('Vim(preserve):E297: Write error in swap file', 0) end \
         return cmd(line, ...) end })";
    let engine = attached(editing_with(&dir, &file, full));
    assert_not_parked(&engine);
    assert_eq!(first_line(&engine), "unsaved");
    let said = text(&engine, "execute('messages')");
    assert_eq!(said.matches("E297: Write error").count(), 1, "{said}");
}

/// Another machine's editor left the first swap file name with nothing
/// unsaved, after the work was saved there. An older copy does not come back
/// over the file.
#[test]
fn a_save_on_another_host_outlives_an_older_copy_of_this_one() {
    let dir = scratch("saved-elsewhere");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "older");
    let older = swap_ending_in(&dir, "swp");
    let first = older.clone();
    std::fs::rename(&older, older.with_extension("swo")).unwrap();
    let engine = attached(editing(&dir, &file));
    command(&engine, "call setline(1, 'saved work')");
    command(&engine, "write");
    crash(engine);
    from_host(&first, "elsewhere");

    let engine = attached(editing(&dir, &file));
    assert_not_parked(&engine);
    assert_eq!(first_line(&engine), "saved work");
    assert_eq!(number(&engine, "&modified"), 0);
    assert!(told_of_copies(&engine, false));
    quit(engine);
}

/// Text recovered from a damaged copy has nvim's marks in it. A second crash
/// leaves a whole copy of that text, and its recovery says so again.
#[test]
fn a_damaged_recovery_is_named_again_after_a_second_crash() {
    for mid_session in [false, true] {
        let dir = scratch(&format!("damaged-twice-{mid_session}"));
        let file = many_lines(&dir);
        let engine = attached(editing(&dir, &file));
        type_lines(&engine, "first");
        crash(engine);
        let swap = swap_ending_in(&dir, "swp");
        let whole = std::fs::read(&swap).unwrap();
        std::fs::write(&swap, &whole[..whole.len() / 2]).unwrap();
        let engine = attached(editing(&dir, &file));
        assert!(swap_failure(&engine).contains("E312"));
        assert_ne!(number(&engine, "search('^???', 'nw')"), 0);
        crash(engine);

        let (engine, said) = if mid_session {
            let engine = attached(session(&dir));
            // nvim hands the error of a read to whoever asked for it
            let answer = engine.handle.request_timeout(
                "nvim_command",
                vec![format!("edit {}", file.display()).into()],
                common::rpc_deadline(),
            );
            (engine, format!("{answer:?}"))
        } else {
            let engine = attached(editing(&dir, &file));
            let said = swap_failure(&engine);
            (engine, said)
        };
        assert_not_parked(&engine);
        assert!(said.contains("E312"), "{mid_session}: {said}");
        command(&engine, "write!");
        quit(engine);
        let kept = swap_files(&dir);
        assert_eq!(kept.len(), 1, "{mid_session}: {kept:?}");
        assert_eq!(std::fs::read(&kept[0]).unwrap(), whole[..whole.len() / 2]);
    }
}

/// A file opened through a link its swap file does not name. The text comes
/// back, a plain `:write` saves it, and the copy goes with the save.
#[cfg(unix)]
#[test]
fn a_file_opened_through_a_link_is_recovered_and_saved() {
    for crashes in [1, 2] {
        let dir = scratch(&format!("through-a-link-{crashes}"));
        let (file, link) = (dir.join("doc.txt"), dir.join("link.txt"));
        std::fs::write(&file, "disk\n").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        for turn in 1..=crashes {
            crash_with_unsaved_edit(&dir, &file, &format!("unsaved {turn}"));
        }
        let engine = attached(editing(&dir, &link));
        assert_not_parked(&engine);
        assert_eq!(first_line(&engine), format!("unsaved {crashes}"));
        command(&engine, "write");
        quit(engine);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("unsaved {crashes}\n")
        );
        assert!(link.is_symlink());
        assert_eq!(swap_files(&dir).len(), crashes - 1);
    }
}

/// nvim expands a `~` only at the start of a word, so a short Windows name
/// is recovered as any other is. A file whose own name has the shape of a
/// short one is lost by any `:write` of nvim's on Windows, so this name has
/// another shape.
#[test]
fn a_tilde_inside_a_name_is_recovered_with_two_copies() {
    let dir = scratch("inner-tilde");
    let file = dir.join("x~y.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "older");
    crash_with_unsaved_edit(&dir, &file, "newer");
    let engine = attached(editing(&dir, &file));
    assert_not_parked(&engine);
    assert_eq!(first_line(&engine), "newer");
    command(&engine, "write");
    quit(engine);
    assert_eq!(swap_endings(&dir), ["swo"]);
}

/// The file was never on disk, so its name is all there is to compare.
#[test]
fn a_new_file_never_written_is_recovered_with_two_copies() {
    let dir = scratch("never-written");
    let file = dir.join("doc.txt");
    crash_with_unsaved_edit(&dir, &file, "older");
    crash_with_unsaved_edit(&dir, &file, "newer");
    let engine = attached(editing(&dir, &file));
    assert_not_parked(&engine);
    assert_eq!(first_line(&engine), "newer");
    command(&engine, "write");
    quit(engine);
    assert_eq!(std::fs::read_to_string(&file).unwrap().trim_end(), "newer");
    assert_eq!(swap_endings(&dir), ["swo"]);
}

/// Two crashes with nothing typed after the recovery between them. No line
/// of the second recovery comes from the disk, for files of one block and of
/// many.
#[test]
fn a_crash_straight_after_a_recovery_mixes_in_no_line_of_the_disk() {
    for lines in [160_u64, 500, 3000] {
        let dir = scratch(&format!("crash-at-once-{lines}"));
        let file = dir.join("doc.txt");
        std::fs::write(&file, "disk 0\n".repeat(lines as usize)).unwrap();
        let engine = attached(editing(&dir, &file));
        command(
            &engine,
            &format!(
                "call setline(1, map(range({lines}), \
                 '\"first \" .. v:val .. repeat(\"x\", 40)'))"
            ),
        );
        command(&engine, "preserve");
        crash(engine);
        let engine = attached(editing(&dir, &file));
        assert_eq!(lines_of(&engine, "first"), (lines, lines));
        crash(engine);
        assert_eq!(swap_endings(&dir), ["swo", "swp"]);
        let engine = attached(editing(&dir, &file));
        assert_eq!(lines_of(&engine, "first"), (lines, lines));
        assert_eq!(number(&engine, "&modified"), 1);
        quit(engine);
    }
}

/// Two files of one name share a swap folder that keeps no paths. Each opens
/// as itself, and a save of one leaves the other's copy as it is.
#[test]
fn files_of_one_name_in_a_shared_swap_folder_stay_apart() {
    let dir = scratch("shared-folder");
    let shared = |file: &Path| {
        session(&dir)
            .with_arg("--cmd")
            .with_arg(format!(
                "lua vim.o.directory = [[{}]]",
                swap_dir(&dir).display()
            ))
            .with_arg(file)
    };
    let files = ["a", "b"].map(|name| {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        let file = dir.join(name).join("i.js");
        std::fs::write(&file, format!("disk {name}\n")).unwrap();
        file
    });
    for (file, text) in files.iter().zip(["unsaved a", "unsaved b"]) {
        let engine = attached(shared(file));
        write_unsaved_edit(&engine, text);
        crash(engine);
    }
    let [a, b] = &files;
    let of_a = swap_ending_in(&dir, "swp");
    let before = std::fs::read(&of_a).unwrap();

    let engine = attached(shared(b));
    assert_not_parked(&engine);
    assert_ne!(first_line(&engine), "unsaved a");
    assert_eq!(text(&engine, "expand('%:p')"), format!("'{}'", b.display()));
    write_unsaved_edit(&engine, "saved b");
    command(&engine, "write");
    quit(engine);
    assert_eq!(std::fs::read(&of_a).unwrap(), before);
    assert_eq!(std::fs::read_to_string(a).unwrap(), "disk a\n");
    assert_eq!(std::fs::read_to_string(b).unwrap(), "saved b\n");

    let engine = attached(shared(a));
    assert_eq!(first_line(&engine), "unsaved a");
    quit(engine);
}

/// An older copy that cannot be renamed stays as it is, and the name taken
/// for it is given back.
#[test]
fn an_older_copy_that_cannot_be_renamed_leaves_no_empty_file() {
    let dir = scratch("rename-refused");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "older");
    crash_with_unsaved_edit(&dir, &file, "newer");
    let refuse = "vim.uv.fs_rename = function() return nil, 'EPERM' end";
    let engine = attached(editing_with(&dir, &file, refuse));
    command(&engine, "write");
    quit(engine);
    assert_eq!(swap_endings(&dir), ["swp"]);
}

/// A network folder can report an error for a rename it made. The older copy
/// is then under its new name, and stays there.
#[test]
fn an_older_copy_renamed_with_an_error_reported_is_kept() {
    let dir = scratch("rename-misreported");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "older");
    let older = std::fs::read(swap_ending_in(&dir, "swp")).unwrap();
    crash_with_unsaved_edit(&dir, &file, "newer");
    let misreport = "local rename = vim.uv.fs_rename \
         vim.uv.fs_rename = function(...) rename(...) return nil, 'EIO' end";
    let engine = attached(editing_with(&dir, &file, misreport));
    command(&engine, "write");
    quit(engine);
    assert_eq!(swap_endings(&dir), ["swo"]);
    assert_eq!(std::fs::read(swap_ending_in(&dir, "swo")).unwrap(), older);
}

/// The editor dies between the save and the delete, with an older copy whose
/// text the save wrote. The next open says there is a copy left, and the ones
/// after it say nothing.
#[cfg(unix)]
#[test]
fn a_copy_that_outlived_its_save_is_named_once() {
    let dir = scratch("named-once");
    let file = dir.join("doc.txt");
    std::fs::write(&file, "disk\n").unwrap();
    crash_with_unsaved_edit(&dir, &file, "unsaved");
    let kill = "vim.uv.fs_unlink = function() \
         vim.uv.kill(vim.uv.os_getpid(), 'sigkill') end";
    let engine = attached(editing_with(&dir, &file, kill));
    let pid = engine.pid();
    let _ =
        engine
            .handle
            .request_timeout("nvim_command", vec!["write".into()], common::rpc_deadline());
    wait_until_not_running(pid);
    drop(engine);
    wait_until_gone(pid);

    for told in [true, false] {
        let engine = attached(editing(&dir, &file));
        assert_not_parked(&engine);
        assert_eq!(first_line(&engine), "unsaved");
        assert_eq!(number(&engine, "&modified"), 0);
        assert_eq!(told_of_copies(&engine, false), told);
        quit(engine);
    }
    let engine = attached(editing(&dir, &file));
    write_unsaved_edit(&engine, "typed since");
    crash(engine);
    let engine = attached(editing(&dir, &file));
    assert_eq!(first_line(&engine), "typed since");
}
