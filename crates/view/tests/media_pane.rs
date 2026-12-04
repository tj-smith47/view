//! The media tile's player against the real libmpv: a run plays a generated
//! fixture, answers every key the tile sends, reports where it is, and ends
//! once by itself or not at all when stopped.
//!
//! The player's source is compiled in here as it is in the binary, since an
//! integration test cannot link against a binary crate. A host without
//! ffmpeg or libmpv skips each test with the reason printed, and fails it
//! instead where `VIEW_MEDIA_TEST_REQUIRE_LIBMPV` is set, as on the CI leg
//! that installs both. No sound device is assumed: every run here sets
//! `ao=null`, and reads its mpv config from a scratch directory.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

#[allow(dead_code)]
#[path = "../src/media/libmpv.rs"]
mod libmpv;
#[allow(dead_code)]
#[path = "../src/media/pane.rs"]
mod pane;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use view_core::msg::{LoanOutcome, MediaCommand, Msg};
use view_core::native::media_view::MediaStatus;
use view_test_support::{host_deadline, ScratchDir};

use pane::{PaneOptions, PaneRun};

/// How long one change the test asks for may take to be reported.
const BUDGET: Duration = Duration::from_secs(10);

/// Set on a leg that installs libmpv and ffmpeg, where a skip would hide
/// the tests never running.
const REQUIRE_LIBMPV: &str = "VIEW_MEDIA_TEST_REQUIRE_LIBMPV";

/// Whether this host cannot run the live tests, printing why. Where
/// [`REQUIRE_LIBMPV`] is set the test fails with the reason.
fn skipped() -> bool {
    let Some(why) = missing_tools() else {
        return false;
    };
    assert!(
        std::env::var_os(REQUIRE_LIBMPV).is_none(),
        "{why}, and {REQUIRE_LIBMPV} says this host runs the live tests"
    );
    eprintln!("skipped: {why}");
    true
}

/// Options for a run on a host with no sound device, reading its mpv config
/// from `config` alone, so the developer's own config never reaches a run.
fn options(config: &Path) -> PaneOptions {
    let dir: &'static str = Box::leak(config.to_str().unwrap().to_owned().into_boxed_str());
    let extra: &'static [(&'static str, &'static str)] =
        Box::leak(vec![("ao", "null"), ("config-dir", dir)].into_boxed_slice());
    PaneOptions::SESSION.with_extra(extra)
}

/// Why this host cannot run the live tests, or `None` when it can.
fn missing_tools() -> Option<String> {
    let ffmpeg = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !ffmpeg.is_ok_and(|status| status.success()) {
        return Some("ffmpeg is not on PATH, so no fixture can be made".to_owned());
    }
    libmpv::load(libmpv::LIBRARY_NAMES)
        .err()
        .map(|why| format!("libmpv does not load here: {why}"))
}

/// A `seconds`-long sine tone titled `title`, written as FLAC to `dir`.
fn tone(dir: &Path, name: &str, title: &str, seconds: u32) -> PathBuf {
    let path = dir.join(name);
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg(format!("sine=frequency=440:duration={seconds}"))
        .args(["-metadata", &format!("title={title}"), "-c:a", "flac"])
        .arg(&path)
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "ffmpeg could not write {}",
        path.display()
    );
    path
}

/// A sink that forwards every message to the returned receiver.
fn channel() -> (pane::Sink, mpsc::Receiver<Msg>) {
    let (tx, rx) = mpsc::channel();
    (
        Box::new(move |msg| {
            let _ = tx.send(msg);
            true
        }),
        rx,
    )
}

/// The first status for `generation` that `ready` accepts, failing with
/// `what` when none comes within [`BUDGET`] or the run ends first.
fn until(
    rx: &mpsc::Receiver<Msg>,
    what: &str,
    mut ready: impl FnMut(&MediaStatus) -> bool,
) -> MediaStatus {
    let deadline = Instant::now() + host_deadline(BUDGET);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Msg::MediaStatus { status, .. }) if ready(&status) => return status,
            Ok(Msg::MediaStatus { .. }) => {}
            Ok(other) => panic!("{what}: the run sent {other:?} first"),
            Err(err) => panic!("{what}: no status came ({err:?})"),
        }
    }
}

/// Every message the run sends from now until its worker is gone.
fn rest(rx: &mpsc::Receiver<Msg>) -> Vec<Msg> {
    let deadline = Instant::now() + host_deadline(BUDGET);
    let mut out = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(msg) => out.push(msg),
            Err(mpsc::RecvTimeoutError::Disconnected) => return out,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("the run never finished; it sent {out:?}")
            }
        }
    }
}

fn start(paths: Vec<PathBuf>, generation: u64, config: &Path) -> (PaneRun, mpsc::Receiver<Msg>) {
    let (sink, rx) = channel();
    (
        pane::start(generation, paths, options(config), sink).unwrap(),
        rx,
    )
}

/// The ends the run sends from now until its worker is gone, failing on any
/// message other than a status or an end.
fn ends(rx: &mpsc::Receiver<Msg>) -> Vec<(u64, LoanOutcome)> {
    rest(rx)
        .into_iter()
        .filter_map(|msg| match msg {
            Msg::MediaEnded {
                generation,
                outcome,
            } => Some((generation, outcome)),
            Msg::MediaStatus { .. } => None,
            other => panic!("the run sent {other:?}"),
        })
        .collect()
}

#[test]
fn libmpv_plays_a_fixture_and_reports_position() {
    if skipped() {
        return;
    }
    let dir = ScratchDir::new("media-pane-live").unwrap();
    let first = tone(dir.path(), "first.flac", "First", 6);
    let second = tone(dir.path(), "second.flac", "Second", 6);
    let (run, rx) = start(vec![first.clone(), second.clone()], 41, dir.path());

    let playing = until(&rx, "the position advancing", |s| s.position_ms >= 300);
    assert!(!playing.paused);
    assert_eq!((playing.index, playing.count), (0, 2));
    assert_eq!(playing.title, "First");
    assert_eq!(playing.duration_ms, Some(6000));

    run.command(MediaCommand::TogglePause);
    until(&rx, "the pause", |s| s.paused);
    // keys answered while paused report the position the pause left; the
    // first one also takes in a position reported a moment after the
    // pause, once the audio queued ahead of it is accounted for
    run.command(MediaCommand::Volume { percent: -2 });
    let quieter = until(&rx, "the volume", |s| s.volume == playing.volume - 2);
    assert!(quieter.paused && !quieter.muted);
    run.command(MediaCommand::ToggleMute);
    let muted = until(&rx, "the mute", |s| s.muted);
    run.command(MediaCommand::Volume { percent: -2 });
    let quieter = until(&rx, "the volume again", |s| s.volume == playing.volume - 4);
    assert_eq!(
        quieter.position_ms, muted.position_ms,
        "the position moved while paused"
    );
    assert!(quieter.paused);

    run.command(MediaCommand::TogglePause);
    let resumed = until(&rx, "playing again", |s| !s.paused);
    run.command(MediaCommand::Seek { seconds: 2 });
    until(&rx, "the seek", |s| {
        s.position_ms >= resumed.position_ms + 1500
    });

    run.command(MediaCommand::Step { delta: 1 });
    let stepped = until(&rx, "the step", |s| s.index == 1 && s.title == "Second");
    assert!(stepped.muted, "the mute held across the step");

    // the last second of the last file, then the list ends by itself
    run.command(MediaCommand::Seek { seconds: 5 });
    assert_eq!(
        ends(&rx),
        [(41, LoanOutcome::Resumed)],
        "one end, for this run"
    );
    assert!(run.wait_done(host_deadline(BUDGET)));

    // a stopped run says nothing more: no status, and no end
    let (run, rx) = start(vec![first, second], 42, dir.path());
    until(&rx, "the second run playing", |s| s.position_ms > 0);
    run.stop();
    let after = rest(&rx);
    assert!(after.is_empty(), "a stopped run sent {after:?}");
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// The thread names of process `pid`, from `/proc`.
#[cfg(target_os = "linux")]
fn threads(pid: u32) -> Vec<String> {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .filter_map(Result::ok)
        .filter_map(|task| std::fs::read_to_string(task.path().join("comm")).ok())
        .map(|name| name.trim().to_owned())
        .collect()
}

/// The view binary opens an audio file in the media tile, whose bottom edge
/// reads the player's status, and `q` closes the tile and ends the player's
/// thread and every thread libmpv started for it. The user's mpv config
/// sets the null audio output, which is also the config path a person's
/// own settings take.
#[cfg(target_os = "linux")]
#[test]
fn an_audio_file_opens_in_the_tile_and_q_leaves_no_player() {
    use common::{view_command, wait_until};
    use view_oracle::PtySession;
    use view_test_support::reap::Stray;

    if skipped() {
        return;
    }
    let home = ScratchDir::new("media-pane-view").unwrap();
    let runtime = ScratchDir::for_sockets("media-pane-view-run").unwrap();
    tone(home.path(), "song.flac", "Song", 30);
    let mpv = home.join("config").join("mpv");
    std::fs::create_dir_all(&mpv).unwrap();
    std::fs::write(mpv.join("mpv.conf"), "ao=null\n").unwrap();
    let init = home.join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('VimEnter', { once = true, callback = function()\n  \
         vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'MEDIA MARKER' })\n  \
         vim.bo.modified = false\nend })\n",
    )
    .unwrap();
    let mut cmd = view_command(&home, &init);
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    let servers = Stray::holding_dir(runtime.path());
    let mut session = PtySession::spawn_configured(cmd, 120, 30).unwrap();
    let shows = |session: &mut PtySession, text: &str| {
        wait_until(session, BUDGET, |s| s.screen().contains(text))
    };
    assert!(shows(&mut session, "MEDIA MARKER"), "{}", session.screen());
    // the engine drawing the marker runs under the runtime directory
    let _ = servers.held();
    let pid = session.pid().unwrap();
    let before = threads(pid);

    session.send(b":e song.flac\r").unwrap();
    assert!(
        shows(&mut session, "vol 100%"),
        "the tile never showed the player's status:\n{}",
        session.screen()
    );
    assert!(shows(&mut session, "Song"), "{}", session.screen());
    assert!(shows(&mut session, "▶ 00:0"), "{}", session.screen());
    let playing = threads(pid);
    assert!(
        playing.iter().any(|name| name == "media-pane"),
        "no player thread while playing: {playing:?}"
    );

    session.send(b"q").unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| !s.screen().contains("vol 100%")),
        "q left the tile open:\n{}",
        session.screen()
    );
    // a name the session had before the open is view's own; a second
    // timer, say, can start while the tile is up
    let mut left = Vec::new();
    let settled = wait_until(&mut session, BUDGET, |_| {
        left = threads(pid)
            .into_iter()
            .filter(|name| !before.contains(name))
            .collect();
        left.is_empty()
    });
    assert!(
        settled,
        "threads left after q: {left:?}; before the open {before:?}, while playing {playing:?}"
    );

    session.send(b":qa!\r").unwrap();
    assert!(
        session.wait_for_exit(host_deadline(BUDGET)).is_some(),
        "view did not exit:\n{}",
        session.screen()
    );
}

/// A person's mpv config that turns the terminal on, opens an IPC socket
/// and keeps the player open at the end is held off: nothing answers on the
/// socket while the run plays, the run ends at the end of its list, and the
/// terminal options read `no`, which the run checks before it plays. The
/// rest of the config applies.
///
/// mpv opens the socket while it initializes, before the forced options are
/// set again, and leaves its file behind when the reset closes it, so the
/// file's presence says nothing here; a listener on it does.
#[test]
fn a_users_mpv_config_keeps_no_socket_open_and_neither_the_terminal_nor_the_player() {
    if skipped() {
        return;
    }
    let dir = ScratchDir::for_sockets("media-conf").unwrap();
    let socket = dir.join("ipc");
    std::fs::write(
        dir.join("mpv.conf"),
        format!(
            "terminal=yes\ninput-terminal=yes\ninput-ipc-server={}\nkeep-open=yes\nvolume=37\n",
            socket.display()
        ),
    )
    .unwrap();
    let song = tone(dir.path(), "song.flac", "Song", 1);
    let (run, rx) = start(vec![song], 51, dir.path());
    let playing = until(&rx, "the run playing", |s| s.position_ms > 0);
    assert_eq!(
        playing.volume, 37,
        "the run did not read the scratch config"
    );
    assert!(!answers(&socket), "the config's IPC socket is listening");
    assert_eq!(
        ends(&rx),
        [(51, LoanOutcome::Resumed)],
        "the run did not end at the end of its list"
    );
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// Whether something listens on the Unix socket at `path`.
#[cfg(unix)]
fn answers(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

#[cfg(not(unix))]
fn answers(_: &Path) -> bool {
    false
}

/// A listener on a loopback port that counts the connections it gets, and
/// answers `GET /<name>` with `body` where it has one.
struct Server {
    port: u16,
    hits: Arc<AtomicUsize>,
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn start(name: &str, body: Option<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let wanted = format!("GET /{name} ");
        let (counted, finished) = (Arc::clone(&hits), Arc::clone(&done));
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if finished.load(Ordering::SeqCst) {
                    return;
                }
                counted.fetch_add(1, Ordering::SeqCst);
                if let (Ok(stream), Some(body)) = (stream, body.as_deref()) {
                    answer(stream, &wanted, body);
                }
            }
        });
        Self {
            port,
            hits,
            done,
            thread: Some(thread),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

/// Answers one request: `body` for the request line `wanted` opens, and a
/// closed connection for any other.
fn answer(mut stream: TcpStream, wanted: &str, body: &[u8]) {
    let _ = stream.set_read_timeout(Some(host_deadline(BUDGET)));
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => request.extend_from_slice(&chunk[..n]),
        }
    }
    if request.starts_with(wanted.as_bytes()) {
        let head = format!(
            "HTTP/1.0 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A file with an audio extension that holds a playlist naming a URL makes
/// the player fetch nothing: the run ends, and the listener the URL names
/// was never reached.
#[test]
fn a_playlist_inside_an_audio_file_reaches_no_network() {
    if skipped() {
        return;
    }
    let dir = ScratchDir::new("media-pane-playlist").unwrap();
    let server = Server::start("x", None);
    let list = dir.join("list.flac");
    std::fs::write(
        &list,
        format!("#EXTM3U\nhttp://127.0.0.1:{}/x\n", server.port),
    )
    .unwrap();
    let (run, rx) = start(vec![list], 61, dir.path());
    let ended = ends(&rx);
    assert_eq!(server.hits(), 0, "the playlist reached the network");
    assert!(
        matches!(ended[..], [(61, LoanOutcome::PlayerFailed(_))]),
        "{ended:?}"
    );
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// A URL a person names on the command line still plays in the tile.
#[test]
fn a_url_named_on_purpose_still_plays() {
    if skipped() {
        return;
    }
    let dir = ScratchDir::new("media-pane-url").unwrap();
    let song = tone(dir.path(), "far.flac", "Far", 6);
    let server = Server::start("far.flac", Some(std::fs::read(song).unwrap()));
    let url = PathBuf::from(format!("http://127.0.0.1:{}/far.flac", server.port));
    let (run, rx) = start(vec![url], 71, dir.path());
    let playing = until(&rx, "the URL playing", |s| s.position_ms >= 300);
    assert_eq!(playing.title, "Far");
    assert!(server.hits() >= 1);
    run.stop();
    assert!(run.wait_done(host_deadline(BUDGET)));
}
