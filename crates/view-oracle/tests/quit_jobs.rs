//! A quit gives the screen back at once and leaves none of the editor's
//! jobs running.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use view_oracle::PtySession;

mod common;

/// How long the session may take to start its job, and to exit once
/// asked.
const BUDGET: Duration = Duration::from_secs(20);

/// What view writes as it gives the terminal back: leaving the alternate
/// screen.
const RESTORE: &[u8] = b"\x1b[?1049l";

/// A job started by the session, slow to end after the SIGTERM nvim sends
/// its jobs on the way out: its trap marks the SIGTERM, ends a second later,
/// and its exit marks the end.
struct Job {
    dir: PathBuf,
    script: PathBuf,
    termed: PathBuf,
    done: PathBuf,
}

impl Job {
    fn new(home: &Path) -> Self {
        let dir = home.join("job");
        std::fs::create_dir_all(&dir).unwrap();
        let [ready, termed, done, shell, worker] =
            ["ready", "termed", "done", "shell", "worker"].map(|f| dir.join(f));
        let script = dir.join("job.sh");
        std::fs::write(
            &script,
            format!(
                "trap \": > '{}'\" EXIT\ntrap \": > '{}'; sleep 1; exit 0\" TERM\nsleep 5 &\n\
                 echo $! > '{}'\necho $$ > '{}'\n: > '{}'\nwait\n",
                done.display(),
                termed.display(),
                worker.display(),
                shell.display(),
                ready.display()
            ),
        )
        .unwrap();
        Self {
            dir,
            script,
            termed,
            done,
        }
    }

    /// The `-c` command that starts the job.
    fn start_command(&self) -> String {
        format!("call jobstart(['sh', '{}'])", self.script.display())
    }

    /// Waits for the job to start, and returns its shell's pid and its
    /// worker's.
    fn started(&self, session: &mut PtySession) -> [u32; 2] {
        wait_until(
            || self.dir.join("ready").exists(),
            "the job never started",
            session,
        );
        ["shell", "worker"].map(|f| read_pid(&self.dir.join(f)))
    }
}

fn read_pid(file: &Path) -> u32 {
    std::fs::read_to_string(file)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn wait_until(mut cond: impl FnMut() -> bool, what: &str, session: &mut PtySession) {
    let deadline = Instant::now() + view_test_support::host_deadline(BUDGET);
    while !cond() {
        assert!(
            Instant::now() < deadline,
            "{what}; screen:\n{}",
            session.screen()
        );
        std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(5)));
    }
}

/// Asserts the job's shell has gone, which nvim waits for before it exits,
/// and then that its worker has gone as well.
fn assert_job_ended(pids: [u32; 2]) {
    let [shell, _] = pids;
    assert!(
        !view_test_support::pid_running(shell),
        "view exited before the job had ended"
    );
    let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
    while pids.iter().any(|pid| view_test_support::pid_running(*pid)) {
        assert!(
            Instant::now() < deadline,
            "a process of the job's group is left: {pids:?}"
        );
        std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(5)));
    }
}

/// view gives the terminal back as soon as the editor has begun to leave,
/// while the job is still ending, and exits with the editor's own status
/// once the editor has ended it.
///
/// The restore is timed from the job's SIGTERM, which nvim sends as it
/// closes its connection to view. Both moments are read by this one
/// thread, so a stall before either moves both.
#[test]
fn a_quit_restores_the_terminal_at_once_and_then_waits_for_a_job_slow_to_end() {
    let paths = common::ScratchPaths::new("quit-jobs");
    let job = Job::new(&paths.isolated_home);
    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    cmd.arg("-c");
    cmd.arg(job.start_command());
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    let mut session = PtySession::spawn_configured(cmd, 80, 24).unwrap();
    let pids = job.started(&mut session);

    session.record_raw_output();
    session.send(b"\x1b:qa!\r").unwrap();
    let mut termed = None;
    let mut restored = None;
    let deadline = Instant::now() + view_test_support::host_deadline(BUDGET);
    while termed.is_none() || restored.is_none() {
        assert!(
            Instant::now() < deadline,
            "view never gave the terminal back (job signalled: {})",
            termed.is_some()
        );
        if termed.is_none() && job.termed.exists() {
            termed = Some(Instant::now());
        }
        if restored.is_none()
            && session
                .raw_output()
                .windows(RESTORE.len())
                .any(|w| w == RESTORE)
        {
            restored = Some(Instant::now());
            assert!(
                !job.done.exists(),
                "view gave the terminal back only once the job had ended"
            );
        }
        std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(1)));
    }
    let waited = restored.unwrap().saturating_duration_since(termed.unwrap());
    assert!(
        waited < view_test_support::host_deadline(Duration::from_millis(50)),
        "view gave the terminal back {waited:?} after the editor began to leave"
    );

    let status = session
        .wait_for_exit(view_test_support::host_deadline(BUDGET))
        .expect("view exits");
    assert_job_ended(pids);
    assert!(status.success(), "the editor's own status: {status:?}");
}

/// A paint that fails ends the session with an error, and view restores
/// the terminal and lets the editor end its jobs before it exits.
///
/// view's output is a pipe whose reader the test ends once the session is
/// showing the file it opened, so the next frame fails to write.
#[test]
fn a_session_ended_by_a_failed_paint_waits_for_a_job_slow_to_end() {
    const MARK: &str = "QUITJOBSMARK";
    let paths = common::ScratchPaths::new("quit-jobs-error");
    let job = Job::new(&paths.isolated_home);
    let [reader, output, opened, log] =
        ["reader", "output", "opened.txt", "view.log"].map(|f| job.dir.join(f));
    std::fs::write(&opened, format!("{MARK}\n")).unwrap();
    let runner = job.dir.join("run.sh");
    std::fs::write(
        &runner,
        format!(
            "\"$1\" -c \"$2\" \"$3\" | sh -c 'echo $$ > \"$0\"; exec cat > \"$1\"' '{}' '{}'\n",
            reader.display(),
            output.display()
        ),
    )
    .unwrap();
    let mut cmd = portable_pty::CommandBuilder::new("sh");
    cmd.arg(&runner);
    cmd.arg(common::view_bin_path());
    cmd.arg(job.start_command());
    cmd.arg(&opened);
    cmd.env("VIEW_LOG", &log);
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    let mut session = PtySession::spawn_configured(cmd, 80, 24).unwrap();
    let pids = job.started(&mut session);
    wait_until(
        || {
            std::fs::read(&output)
                .is_ok_and(|bytes| bytes.windows(MARK.len()).any(|w| w == MARK.as_bytes()))
        },
        "the session never showed the file it opened",
        &mut session,
    );

    let ended = std::process::Command::new("kill")
        .arg(read_pid(&reader).to_string())
        .status()
        .unwrap();
    assert!(ended.success(), "the output reader could not be ended");
    session.send(b"ix").unwrap();

    session
        .wait_for_exit(view_test_support::host_deadline(BUDGET))
        .expect("view exits");
    assert_job_ended(pids);
    let log = std::fs::read_to_string(&log).unwrap();
    let restored = log.find("terminal restored");
    let stopped = log.find("children stopped");
    assert!(
        matches!((restored, stopped), (Some(r), Some(s)) if r < s),
        "the failed session did not restore the terminal and then end the \
         editor; screen:\n{}\nlog tail:\n{}",
        session.screen(),
        &log[log.len().saturating_sub(2000)..]
    );
}
