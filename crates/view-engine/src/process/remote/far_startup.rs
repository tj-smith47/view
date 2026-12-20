//! The route a remote spawn's startup chunk takes over the connection's
//! standard input: a far-side reader keeps the chunk in a private file, and
//! the editor's `--cmd` reads the file and removes it before the user's
//! config is sourced.

use std::io::Write;

use super::super::startup_cmd::file_body;
use super::super::EngineConfig;
#[cfg(not(windows))]
use crate::handle::EngineError;

/// What the far-side reader writes to standard error, ahead of a colon and
/// the reason, when it stops before the editor starts.
pub(in crate::process) const FAR_START_REFUSED: &str = far_start_refused!();

/// The far-side reader, run as `sh -c FAR_STARTUP_SCRIPT sh LEN EDITOR...`.
/// It checks that `dd`, `wc`, `mktemp` and `rm` are installed, makes a
/// directory of its own under `$TMPDIR` (`/tmp` where unset) with
/// `mktemp -d`, and copies exactly `LEN` bytes of standard input into
/// `startup.lua` there under umask 077. Each `dd` takes one read of at most
/// the bytes still owed, so nothing of the RPC stream behind the chunk is
/// consumed. With the file whole and the editor found, it exports
/// `VIEW_STARTUP_FILE` naming the file, restores the umask and runs the
/// editor in its place.
///
/// A missing tool, a directory that cannot be made, a short read or an
/// editor that cannot be run stops it with status 1 and a line starting
/// with [`FAR_START_REFUSED`] on standard error. Every stop after the
/// directory is made removes the directory, a hangup, interrupt or
/// termination included.
pub(super) const FAR_STARTUP_SCRIPT: &str = concat!(
    "e() { printf '%s: %s\\n' '",
    far_start_refused!(),
    "' \"$*\" >&2; exit 1; }; ",
    "for t in dd wc mktemp rm; do ",
    "command -v \"$t\" >/dev/null || e \"$t is not installed\"; done; ",
    "u=$(umask); umask 077; ",
    "d=$(mktemp -d \"${TMPDIR:-/tmp}/view-startup.XXXXXX\") || ",
    "e \"no private directory could be made under ${TMPDIR:-/tmp}\"; ",
    "trap 'rm -rf \"$d\"; exit 1' HUP INT TERM; ",
    "f=$d/startup.lua; n=0; : >\"$f\"; ",
    "while [ \"$n\" -lt \"$1\" ]; do ",
    "dd bs=$(($1 - n)) count=1 2>/dev/null >>\"$f\" || break; ",
    "m=$(wc -c <\"$f\") && [ $m -gt $n ] || break; n=$((m)); done; ",
    "umask \"$u\"; ",
    "[ \"$n\" = \"$1\" ] || { rm -rf \"$d\"; ",
    "e \"$n of the $1 bytes of its startup chunk arrived\"; }; ",
    "shift; command -v \"$1\" >/dev/null || { rm -rf \"$d\"; e \"$1 cannot be run\"; }; ",
    "VIEW_STARTUP_FILE=$f; export VIEW_STARTUP_FILE; exec \"$@\"",
);

/// The chunk a spawn of `cfg` sends ahead of its RPC stream, or `None`
/// where the chunk rides the command line or the spawn has none.
pub(super) fn chunk(cfg: &EngineConfig) -> Option<String> {
    cfg.remote
        .as_ref()
        .filter(|remote| remote.startup_over_stdin && carries(cfg))
        .map(|_| file_body())
}

/// Whether a spawn of `cfg` carries a startup chunk, by either route.
pub(super) fn carries(cfg: &EngineConfig) -> bool {
    cfg.late_attach.is_some()
}

/// Takes the standard input of the spawned `child` and writes [`chunk`]
/// through it, ahead of anything else, and nothing where the spawn has
/// none. A client that has already exited refuses the write, and the
/// handshake that fails after it reports what the far side said.
///
/// # Errors
///
/// An error saying the pipe was not captured, and the write's own other
/// than a closed pipe.
#[cfg(not(windows))]
pub(in crate::process) fn take_stdin(
    cfg: &EngineConfig,
    child: &mut std::process::Child,
) -> Result<std::process::ChildStdin, EngineError> {
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| EngineError::Io(std::io::Error::other("stdin pipe not captured")))?;
    match chunk(cfg).map(|chunk| stdin.write_all(chunk.as_bytes())) {
        Some(Err(err)) if err.kind() != std::io::ErrorKind::BrokenPipe => Err(err.into()),
        _ => Ok(stdin),
    }
}

/// Writes [`chunk`] into `pipe`, the standard input of a client not yet
/// started, and nothing where the spawn has none. The chunk is refused
/// unless the pipe takes it whole, since a write that waited here would
/// wait for a reader that never starts.
///
/// # Errors
///
/// An `InvalidInput` naming the chunk and the pipe's quota where the chunk
/// does not fit, and the write's own.
#[cfg(windows)]
pub(in crate::process) fn send_through(
    cfg: &EngineConfig,
    pipe: &crate::winpipe::SyncPipe,
) -> std::io::Result<()> {
    let Some(chunk) = chunk(cfg) else {
        return Ok(());
    };
    fits(chunk.len(), pipe.write_quota())?;
    std::fs::File::from(pipe.try_clone()?).write_all(chunk.as_bytes())
}

/// Refuses a chunk of `len` bytes that the pipe's write quota `quota` does
/// not take whole, or a quota the pipe did not report.
#[cfg(any(windows, test))]
fn fits(len: usize, quota: Option<u32>) -> std::io::Result<()> {
    let quota = quota.and_then(|quota| usize::try_from(quota).ok());
    if quota.is_some_and(|quota| len <= quota) {
        return Ok(());
    }
    let takes = quota.map_or_else(|| "an unknown number of".to_owned(), |q| q.to_string());
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!(
            "the startup chunk of {len} bytes does not fit the input pipe \
             of the ssh client, which takes {takes} bytes before the \
             client starts"
        ),
    ))
}

#[cfg(test)]
mod fit_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::{file_body, fits};

    /// A chunk is written ahead of the client's start only where the pipe's
    /// quota takes it whole, and the startup chunk takes at most three
    /// quarters of the 64 KiB pipe view asks for.
    #[test]
    fn a_chunk_is_written_ahead_of_the_client_only_where_the_pipe_takes_it_whole() {
        assert!(fits(100, Some(100)).is_ok());
        let err = fits(101, Some(100)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(
            err.to_string(),
            "the startup chunk of 101 bytes does not fit the input pipe \
             of the ssh client, which takes 100 bytes before the client \
             starts"
        );
        assert!(fits(1, None).is_err());
        let len = file_body().len();
        assert!(len <= 64 * 1024 / 4 * 3, "a startup chunk of {len} bytes");
    }
}

#[cfg(all(test, windows))]
mod pipe_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use std::io::Write;

    use super::super::super::startup_cmd::file_body;
    use super::super::super::EngineConfig;
    use super::super::RemoteSpec;
    use super::send_through;

    /// The startup chunk takes at most three quarters of the buffer Windows
    /// grants the pipe it is written into ahead of the client's start, and
    /// a pipe too full to take it whole refuses it by name and takes
    /// nothing.
    #[test]
    fn the_chunk_fits_the_pipe_it_is_written_into_with_room() {
        let (_theirs, ours) = crate::winpipe::child_stdin_pipe().unwrap();
        let capacity = usize::try_from(ours.capacity().unwrap()).unwrap();
        let len = file_body().len();
        assert!(
            len <= capacity / 4 * 3,
            "a chunk of {len} bytes, a pipe of {capacity}"
        );
        let cfg = EngineConfig::default()
            .with_remote(RemoteSpec::new("host").with_startup_over_stdin(true))
            .with_late_attach(80, 24);
        let filler = vec![0; capacity - len / 2];
        std::fs::File::from(ours.try_clone().unwrap())
            .write_all(&filler)
            .unwrap();
        let err = send_through(&cfg, &ours).unwrap_err();
        assert!(err.to_string().contains("does not fit"), "{err}");
        let quota = usize::try_from(ours.write_quota().unwrap()).unwrap();
        assert_eq!(
            quota,
            capacity - filler.len(),
            "the refused chunk was written"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::super::super::EngineConfig;
    use super::super::RemoteSpec;
    use super::{take_stdin, FAR_STARTUP_SCRIPT};

    /// A command that prints the reader's file, a `|`, what is left of its
    /// standard input, a `|` and the modes of the directory and the file.
    const SHOW: [&str; 3] = [
        "sh",
        "-c",
        r#"cat "$VIEW_STARTUP_FILE"
printf '|'
cat
printf '|'
ls -ld "$VIEW_STARTUP_FILE" "${VIEW_STARTUP_FILE%/*}" | cut -c1-10 | tr '\n' ' '"#,
    ];

    /// The reader over `len` bytes under a `TMPDIR` of `tmp`, running
    /// `editor` once the chunk is kept.
    fn reader_of(tmp: &Path, len: usize, editor: &[&str]) -> Command {
        let mut command = Command::new("sh");
        command
            .args(["-c", FAR_STARTUP_SCRIPT, "sh", &len.to_string()])
            .args(editor)
            .env("TMPDIR", tmp)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// What `command` wrote to standard error and its exit code, given
    /// `input` and then the end of its input, with nothing left in `tmp`.
    fn stopped(mut command: Command, input: &[u8], tmp: &Path) -> (String, Option<i32>) {
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // a reader that stops before it reads closes the pipe under the write
        let _ = stdin.write_all(input);
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        let left: Vec<_> = std::fs::read_dir(tmp).unwrap().collect();
        assert!(left.is_empty(), "the reader left {left:?}");
        (String::from_utf8(out.stderr).unwrap(), out.status.code())
    }

    /// The file the reader is filling under `tmp`, once it exists.
    fn file_in(tmp: &Path) -> Option<PathBuf> {
        let dir = std::fs::read_dir(tmp).ok()?.next()?.ok()?.path();
        Some(dir.join("startup.lua"))
    }

    /// Waits until the reader's file under `tmp` holds `len` bytes.
    fn wait_for_file(tmp: &Path, len: u64) {
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        while file_in(tmp)
            .and_then(|file| std::fs::metadata(file).ok())
            .is_none_or(|meta| meta.len() < len)
        {
            assert!(Instant::now() < deadline, "the reader took no bytes");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The file `name` resolves to on this host's `PATH`.
    fn on_path(name: &str) -> PathBuf {
        let path = std::env::var_os("PATH").unwrap();
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|file| file.is_file())
            .unwrap()
    }

    /// A chunk that arrives in two writes, the second only after the first
    /// is in the file, is kept whole and nothing past it: the bytes behind
    /// it reach the command the reader runs, and the file and its
    /// directory are open to this user alone.
    #[test]
    fn the_reader_keeps_exactly_the_chunk_however_it_arrives() {
        let tmp = view_test_support::ScratchDir::for_sockets("far-startup-split").unwrap();
        let chunk = "x".repeat(20_000) + "-- the end";
        let mut child = reader_of(tmp.path(), chunk.len(), &SHOW).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let (first, second) = chunk.split_at(7_000);
        stdin.write_all(first.as_bytes()).unwrap();
        wait_for_file(tmp.path(), 7_000);
        stdin.write_all(second.as_bytes()).unwrap();
        stdin.write_all(b"rpc behind").unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let said = String::from_utf8(out.stdout).unwrap();
        assert_eq!(said, format!("{chunk}|rpc behind|drwx------ -rw------- "));
    }

    /// A chunk cut short by the end of its input stops the reader with
    /// status 1 and a line saying how much arrived, and removes its
    /// directory.
    #[test]
    fn a_chunk_cut_short_stops_the_reader_and_removes_its_directory() {
        let tmp = view_test_support::ScratchDir::for_sockets("far-startup-short").unwrap();
        let said = stopped(reader_of(tmp.path(), 100, &SHOW), &[b'y'; 40], tmp.path());
        assert_eq!(
            said,
            (
                "view: the far side cannot start: 40 of the 100 bytes \
                 of its startup chunk arrived\n"
                    .to_owned(),
                Some(1)
            )
        );
    }

    /// A far side missing one of the tools the reader runs is named before
    /// anything is read or made.
    #[test]
    fn a_missing_tool_is_named_before_anything_is_read() {
        let tmp = view_test_support::ScratchDir::for_sockets("far-startup-tools").unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for tool in ["sh", "mktemp", "wc"] {
            std::os::unix::fs::symlink(on_path(tool), bin.join(tool)).unwrap();
        }
        let far = tmp.path().join("far");
        std::fs::create_dir(&far).unwrap();
        let mut command = reader_of(&far, 100, &SHOW);
        command.env("PATH", &bin);
        let said = stopped(command, &[b'y'; 100], &far);
        assert_eq!(
            said,
            (
                "view: the far side cannot start: dd is not installed\n".to_owned(),
                Some(1)
            )
        );
    }

    /// A `TMPDIR` the reader cannot make its directory under is named in
    /// the line it stops with, a space in it included.
    #[test]
    fn a_private_directory_that_cannot_be_made_is_named() {
        let tmp = view_test_support::ScratchDir::for_sockets("far-startup-mktemp").unwrap();
        let missing = tmp.path().join("no such dir");
        let (said, code) = stopped(reader_of(&missing, 100, &SHOW), &[b'y'; 100], tmp.path());
        assert_eq!(code, Some(1), "{said}");
        let line = format!(
            "view: the far side cannot start: no private directory could be made under {}\n",
            missing.display()
        );
        assert!(said.ends_with(&line), "{said}");
    }

    /// An editor the far side cannot run is named, and the directory
    /// holding the chunk is removed, the socket script started behind the
    /// reader included.
    #[test]
    fn an_editor_that_cannot_be_run_leaves_no_directory() {
        let tmp = view_test_support::ScratchDir::for_sockets("far-startup-exec").unwrap();
        let command = reader_of(tmp.path(), 100, &["/nonexistent/editor", "--embed"]);
        let said = stopped(command, &[b'y'; 100], tmp.path());
        assert_eq!(
            said,
            (
                "view: the far side cannot start: /nonexistent/editor cannot be run\n".to_owned(),
                Some(1)
            )
        );
        // behind the socket script the reader's own check finds `sh`
        let listen = super::super::super::socket::REMOTE_LISTEN_SCRIPT;
        let command = reader_of(
            tmp.path(),
            100,
            &["sh", "-c", listen, "sh", "/nonexistent/editor", "--embed"],
        );
        let said = stopped(command, &[b'y'; 100], tmp.path());
        assert_eq!(
            said,
            (
                "view: the far side cannot start: /nonexistent/editor cannot be run\n".to_owned(),
                Some(1)
            )
        );
    }

    /// A hangup, interrupt or termination while the chunk is being read
    /// removes the reader's directory.
    #[test]
    fn a_signal_while_reading_removes_the_directory() {
        let tmp = view_test_support::ScratchDir::for_sockets("far-startup-signal").unwrap();
        for signal in ["HUP", "INT", "TERM"] {
            let mut command = reader_of(tmp.path(), 100, &SHOW);
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
            let mut child = command.spawn().unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(&[b'y'; 40]).unwrap();
            wait_for_file(tmp.path(), 40);
            let group = format!("-{}", child.id());
            // a shell runs a trap between two commands, so a signal that
            // lands as it starts the next read is held until that read
            // ends, and the read waits on an input this test keeps open.
            // The signal is sent again until the reader is gone.
            let deadline =
                Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
            let status = loop {
                let sent = Command::new("kill")
                    .args([&format!("-{signal}"), "--", &group])
                    .status()
                    .unwrap();
                let resend =
                    Instant::now() + view_test_support::host_deadline(Duration::from_millis(200));
                let exited = loop {
                    if let Some(status) = child.try_wait().unwrap() {
                        break Some(status);
                    }
                    if Instant::now() >= resend {
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                };
                if let Some(status) = exited {
                    break status;
                }
                assert!(sent.success(), "{signal}: the reader's group is gone");
                assert!(Instant::now() < deadline, "{signal}: the reader stayed");
            };
            drop(stdin);
            let left: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().collect();
            assert!(left.is_empty(), "{signal}: {status:?} left {left:?}");
        }
    }

    /// A far side that has stopped before reading the chunk takes nothing,
    /// and the write is no failure of its own: the far side's words reach
    /// the person through the handshake that fails after it.
    #[test]
    fn a_far_side_that_stopped_before_reading_leaves_the_handshake_to_say_why() {
        let cfg = EngineConfig::default()
            .with_remote(RemoteSpec::new("host").with_startup_over_stdin(true))
            .with_late_attach(80, 24);
        let mut child = Command::new("sh")
            .args(["-c", ":"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + view_test_support::host_deadline(Duration::from_secs(10));
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the child did not exit");
            std::thread::sleep(Duration::from_millis(2));
        }
        let sent = take_stdin(&cfg, &mut child);
        assert!(sent.is_ok(), "{:?}", sent.err());
    }
}
