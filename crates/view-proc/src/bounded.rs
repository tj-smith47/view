//! A short command run to completion within a deadline, ended whole when it
//! outlives it.

use std::io::Read;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// Runs `cmd` to completion with its standard output piped, as the leader
/// of a process group of its own (a job object on Windows) tied to this
/// process, and returns how it exited and what it wrote there. `None` when
/// it is still running at `timeout`, or a process it started still holds
/// its output open, and it was ended with every process it started.
///
/// Standard input, standard error, the working directory and the
/// environment are the caller's to set on `cmd`. Standard error is not
/// read: a caller that leaves it piped gets an empty `stderr` back.
///
/// # Errors
///
/// A spawn that fails, or a wait on the child that fails.
pub fn output_within(
    cmd: Command,
    timeout: Duration,
) -> std::io::Result<Option<std::process::Output>> {
    output_within_capped(cmd, timeout, usize::MAX)
}

/// [`output_within`], keeping no more than the first `cap` bytes the child
/// writes. The rest is read and dropped, so a child that writes more still
/// runs to its exit.
///
/// # Errors
///
/// A spawn that fails, or a wait on the child that fails.
pub fn output_within_capped(
    mut cmd: Command,
    timeout: Duration,
    cap: usize,
) -> std::io::Result<Option<std::process::Output>> {
    cmd.stdout(std::process::Stdio::piped());
    let (child, group) = spawn_in_own_group(cmd)?;
    wait_with_timeout(child, timeout, cap, |child| end_group(child, &group))
}

/// [`output_within`], with `input` written to the child's standard input,
/// which is then closed. The write runs on a thread of its own, so a child
/// that reads none of it is still ended at `timeout`.
///
/// Standard error is piped and its first 4096 bytes come back in
/// `stderr`. The group is ended once the child has exited, on every path, so
/// a process it started that holds the input open without reading it ends
/// with it, and the write ends with that process.
///
/// # Errors
///
/// A spawn that fails, a thread for the write the host refused, or a wait
/// on the child that fails.
pub fn output_within_feeding(
    mut cmd: Command,
    input: Vec<u8>,
    timeout: Duration,
) -> std::io::Result<Option<std::process::Output>> {
    cmd.stdin(std::process::Stdio::piped());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    let (mut child, group) = spawn_in_own_group(cmd)?;
    if let Some(mut stdin) = child.stdin.take() {
        let fed = crate::spawn_thread("view-input-feed", move || {
            let _ = std::io::Write::write_all(&mut stdin, &input);
        });
        if let Err(err) = fed {
            // the input went with the refused closure, so the child would
            // read an empty one and act on it
            end_group(&child, &group);
            let _ = child.kill();
            let _ = crate::wait(&mut child);
            return Err(err);
        }
    }
    let errors = child
        .stderr
        .take()
        .and_then(|pipe| spawn_pipe_drain(pipe, STDERR_CAP));
    wait_until_done(child, timeout, usize::MAX, Fed(errors), |child| {
        end_group(child, &group);
    })
}

/// How long the read of a child that exited on its own may run past the
/// deadline, so one that exits just before it keeps the output it wrote.
const READ_AFTER_EXIT: Duration = Duration::from_millis(100);

/// How much of a fed child's standard error [`output_within_feeding`] keeps.
const STDERR_CAP: usize = 4096;

/// Every process a child started, as one unit [`end_group`] ends: the
/// child's own process group on unix, a job object on Windows.
#[derive(Default)]
struct Group(#[cfg(windows)] Option<crate::ChildJob>);

/// Spawns `cmd` as the leader of a process group of its own, tied to this
/// process so it ends when this process does.
///
/// The tie reaches the child itself. A process the child started loses the
/// reader of the pipe it writes and the parent that waits on it when the
/// tie fires.
#[cfg(not(windows))]
fn spawn_in_own_group(mut cmd: Command) -> std::io::Result<(Child, Group)> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    Ok((crate::spawn_tied_to_this_process(cmd)?, Group::default()))
}

/// Spawns `cmd` in a job object of its own, assigned before it runs and
/// nested in the job that ends with this process, so every process it
/// starts ends with this one.
#[cfg(windows)]
fn spawn_in_own_group(cmd: Command) -> std::io::Result<(Child, Group)> {
    let (child, job) = crate::spawn_tied_in_own_job(cmd)?;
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

/// Runs `child` to completion, looking for its exit at a short interval,
/// and ends it with `end`, which ends every process in its group, if `timeout`
/// elapses first. `stdout` is drained on a background thread from the moment
/// `child` is handed in, so a child that fills the pipe is never stalled
/// behind a read that waits for its exit.
///
/// The deadline also bounds the read after a normal exit, extended by
/// [`READ_AFTER_EXIT`]: a process the child started can hold the pipe open
/// after the child itself has exited, and its output is then reported as
/// `None`, like a kill at the deadline, with the group ended. Ending the
/// group closes the pipe, so neither path leaves a process or a drain
/// thread behind.
///
/// `child` is reaped only after `end` has run, on both paths.
///
/// # Errors
///
/// A wait on `child` that fails. A failed look for its exit means its pid
/// may already be free for another process to take, so neither `end` nor a
/// kill is sent to it.
fn wait_with_timeout(
    child: Child,
    timeout: Duration,
    cap: usize,
    end: impl Fn(&Child),
) -> std::io::Result<Option<std::process::Output>> {
    wait_until_done(child, timeout, cap, Unfed, end)
}

/// Whether a child [`wait_until_done`] waits on was fed its input, with the
/// drain of its standard error when it was.
enum Feeding {
    Unfed,
    Fed(Option<std::sync::mpsc::Receiver<Vec<u8>>>),
}
use Feeding::{Fed, Unfed};

/// [`wait_with_timeout`]'s body. A `Fed` child has its group ended after
/// its exit as well, and its standard error read from the drain it names.
fn wait_until_done(
    mut child: Child,
    timeout: Duration,
    cap: usize,
    feeding: Feeding,
    end: impl Fn(&Child),
) -> std::io::Result<Option<std::process::Output>> {
    let stdout_reader = child
        .stdout
        .take()
        .and_then(|pipe| spawn_pipe_drain(pipe, cap));

    let deadline = Instant::now() + timeout;
    while !crate::exited_unreaped(&mut child)? {
        if Instant::now() >= deadline {
            end(&child);
            let _ = child.kill();
            let _ = crate::wait(&mut child);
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
        let _ = crate::wait(&mut child);
        return Ok(None);
    };
    let stderr = match feeding {
        Unfed => Vec::new(),
        Fed(errors) => {
            // a member still holding the input open leaves the feeding
            // thread blocked on a write nobody reads
            end(&child);
            errors
                .and_then(|chunks| drained(&chunks, read_until))
                .unwrap_or_default()
        }
    };
    let status = crate::wait(&mut child)?;
    Ok(Some(std::process::Output {
        status,
        stdout,
        stderr,
    }))
}

/// Spawns a background thread that reads `pipe` and sends each chunk it
/// reads, up to `cap` bytes in all, then an empty chunk at end of file. The
/// thread ends at the end of file, or at the first send its receiver is no
/// longer there for.
fn spawn_pipe_drain(
    mut pipe: impl Read + Send + 'static,
    cap: usize,
) -> Option<std::sync::mpsc::Receiver<Vec<u8>>> {
    let (chunks, receiver) = std::sync::mpsc::channel();
    crate::spawn_thread("view-output-drain", move || {
        let mut buf = vec![0; 64 * 1024];
        let mut room = cap;
        loop {
            let read = match pipe.read(&mut buf) {
                Ok(read) => read,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => 0,
            };
            let kept = read.min(room);
            room -= kept;
            // past the cap a chunk is dropped and the read goes on, so the
            // child is never stalled on a full pipe
            if (kept > 0 || read == 0) && chunks.send(buf[..kept].to_vec()).is_err() {
                break;
            }
            if read == 0 {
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

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// Whether `pid` names no running process: none at all, or one that
    /// exited and waits to be reaped. `crate::pid_running` answers `true`
    /// for the second, since a signal still reaches it.
    fn gone(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
                stat.rsplit(") ")
                    .next()
                    .is_some_and(|state| state.starts_with(['Z', 'X']))
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            !crate::pid_running(pid)
        }
    }

    /// Whether `done` holds within ten seconds.
    pub(crate) fn within_the_deadline(mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// A child whose exit is seen only once its deadline has passed keeps
    /// the output it wrote: the call is handed a child that has already
    /// exited and a deadline that ends as it is entered, so the drain has
    /// read nothing when the exit is seen.
    #[cfg(unix)]
    #[test]
    fn a_child_exiting_at_its_deadline_keeps_its_output() {
        let mut child = Command::new("sh")
            .args(["-c", "printf kept"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh must run");
        assert!(
            within_the_deadline(
                || crate::exited_unreaped(&mut child).expect("the look for its exit must succeed")
            ),
            "the child never exited"
        );

        let output = wait_with_timeout(child, Duration::ZERO, usize::MAX, |_| ())
            .expect("the wait must succeed")
            .expect("an exit seen at the deadline keeps its output");

        assert_eq!(output.stdout, b"kept");
    }

    /// A capped read keeps the first bytes and goes on reading the rest,
    /// so a child that writes more than a pipe holds still exits and is
    /// reported with its status.
    #[cfg(unix)]
    #[test]
    fn a_capped_read_keeps_the_first_bytes_of_a_child_that_writes_more() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf head && head -c 300000 /dev/zero"])
            .stdin(std::process::Stdio::null());
        let output = output_within_capped(cmd, Duration::from_secs(10), 1000)
            .expect("the wait must succeed")
            .expect("the child exits well inside its deadline");
        assert!(output.status.success(), "{:?}", output.status);
        assert_eq!(output.stdout.len(), 1000);
        assert!(output.stdout.starts_with(b"head\0"));
    }

    /// The input reaches the child's standard input whole, which is then
    /// closed, so a child reading to the end of it exits.
    #[cfg(unix)]
    #[test]
    fn a_fed_child_reads_its_input_to_the_end() {
        let input = b"line one\n".repeat(40_000);
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "cat"]);
        let output = output_within_feeding(cmd, input.clone(), Duration::from_secs(10))
            .expect("the wait must succeed")
            .expect("the child exits well inside its deadline");
        assert!(output.status.success(), "{:?}", output.status);
        assert_eq!(output.stdout, input);
    }

    /// A child that reads none of its input and never exits is ended at
    /// the deadline, with more input than a pipe holds still unwritten, and
    /// the call returns.
    #[cfg(unix)]
    #[test]
    fn a_fed_child_that_reads_nothing_is_ended_at_its_deadline() {
        let mut cmd = Command::new("tail");
        cmd.args(["-f", "/dev/null"]);
        let output = output_within_feeding(cmd, vec![b'a'; 1 << 20], Duration::from_millis(300))
            .expect("the wait must succeed");
        assert!(output.is_none(), "{output:?}");
    }

    /// A child that exits at once, leaving a member of its group holding
    /// its standard input open without reading it, returns with its output,
    /// and the member is ended with the group, which ends the write of
    /// input no reader takes.
    #[cfg(unix)]
    #[test]
    fn a_fed_child_whose_group_still_holds_its_input_is_ended_on_exit() {
        let mut cmd = Command::new("sh");
        // fd 3 carries the pipe past the /dev/null an asynchronous list
        // gets on its standard input when job control is off
        cmd.args([
            "-c",
            "exec 3<&0; tail -f /dev/null <&3 >/dev/null 2>&1 & echo $!",
        ]);
        let output = output_within_feeding(cmd, vec![b'a'; 1 << 20], Duration::from_secs(10))
            .expect("the wait must succeed")
            .expect("the leader exits well inside its deadline");
        let member: u32 = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .expect("the leader reports the member's pid");
        let ended = within_the_deadline(|| gone(member));
        if !ended {
            let _ = crate::kill_pid(member, || true);
        }
        assert!(ended, "the member holding the input outlived the call");
    }

    /// What the child writes on its standard error comes back beside its
    /// output, up to [`STDERR_CAP`] bytes.
    #[cfg(unix)]
    #[test]
    fn a_fed_child_hands_back_what_it_wrote_on_standard_error() {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "cat >/dev/null; echo refused >&2; head -c 9000 /dev/zero >&2; exit 1",
        ]);
        let output = output_within_feeding(cmd, b"in".to_vec(), Duration::from_secs(10))
            .expect("the wait must succeed")
            .expect("the child exits well inside its deadline");
        assert!(!output.status.success());
        assert!(
            output.stderr.starts_with(b"refused\n"),
            "{:?}",
            output.stderr
        );
        assert_eq!(output.stderr.len(), STDERR_CAP);
    }

    /// The group is ended while the child that exited still holds its pid:
    /// once reaped, the pid and the group id it named can belong to another
    /// process. The leader exits at once and a member of its group holds
    /// stdout, so the read gives up and the group is ended.
    #[cfg(unix)]
    #[test]
    fn a_child_that_exited_is_reaped_only_after_its_group_is_ended() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 &"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped());
        let (child, group) = spawn_in_own_group(cmd).expect("sh must run");
        let held = std::cell::Cell::new(None);

        let output = wait_with_timeout(child, Duration::from_millis(200), usize::MAX, |child| {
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
            "the group was ended after the child was reaped (None: it was \
             never ended), when its pid was free for another process to take"
        );
    }

    /// A child whose exit cannot be looked for is reported as a failed wait
    /// and sent nothing: something else has reaped it, so its pid can name
    /// another process. Reaped here behind the `Child`'s back, which is what
    /// an inherited `SIG_IGN` for `SIGCHLD` has the kernel do.
    #[cfg(unix)]
    #[test]
    fn a_child_reaped_elsewhere_is_never_signalled() {
        use rustix::process::{waitpid, Pid, WaitOptions};

        let child = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh must run");
        waitpid(Some(Pid::from_child(&child)), WaitOptions::empty())
            .expect("the reap must succeed");
        let ended = std::cell::Cell::new(false);

        let result = wait_with_timeout(child, Duration::from_millis(200), usize::MAX, |_| {
            ended.set(true)
        });

        assert!(
            result.is_err(),
            "a failed look reads as an error: {result:?}"
        );
        assert!(!ended.get(), "the group of a reaped pid was signalled");
    }

    /// Set on the re-executed copy of this binary that plays the parent
    /// being killed. Absent in an ordinary run, where
    /// [`the_intermediate_parent`] is a no-op.
    const INTERMEDIATE: &str = "VIEW_PROC_BOUNDED_INTERMEDIATE";

    /// The line the intermediate writes to stderr once its child runs.
    const PID_MARKER: &str = "bounded child pid ";

    /// The parent half of [`a_child_ends_when_its_parent_is_killed`]:
    /// spawns a long child the way [`output_within`] spawns one, reports its
    /// pid, and parks on a read of its own standard input that only its
    /// parent can end.
    #[test]
    fn the_intermediate_parent() {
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

    /// A child in flight when its parent is killed outright ends with it:
    /// no destructor runs and no deadline is left watching it.
    #[test]
    fn a_child_ends_when_its_parent_is_killed() {
        use std::io::BufRead;

        let mut parent = Command::new(std::env::current_exe().unwrap())
            .args([
                "bounded::tests::the_intermediate_parent",
                "--exact",
                "--nocapture",
            ])
            .env(INTERMEDIATE, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = std::io::BufReader::new(parent.stderr.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix(PID_MARKER)?.trim().parse::<u32>().ok());
        let Some(pid) = pid else {
            let _ = parent.kill();
            let _ = parent.wait();
            panic!("the intermediate never reported its child");
        };
        let ran = !gone(pid);

        parent.kill().unwrap();
        parent.wait().unwrap();
        let outlived = !within_the_deadline(|| gone(pid));
        if outlived {
            let _ = crate::kill_pid(pid, || true);
        }

        assert!(ran, "the child was gone before its parent was killed");
        assert!(
            !outlived,
            "the child outlived the parent that spawned it: it must be tied \
             to its parent"
        );
    }
}
