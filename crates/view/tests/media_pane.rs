//! The media tile's player against the real libmpv: a run plays a generated
//! fixture, answers every key the tile sends, reports where it is, and ends
//! once by itself or not at all when stopped.
//!
//! The player's source is compiled in here as it is in the binary, since an
//! integration test cannot link against a binary crate. A host without
//! ffmpeg or libmpv skips each test with the reason printed, and fails it
//! instead where `VIEW_MEDIA_TEST_REQUIRE_LIBMPV` is set, as on the CI leg
//! that installs both. No test plays sound: a run started here is told
//! `ao=null`, and the view binary is told to try only a sound output no mpv
//! has, as on a host with no sound device, where the tile falls back to the
//! null output and says so.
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

use pane::{PaneOptions, PaneRun, Video};

/// The picture an audio run is asked for, which it never draws.
const AUDIO: Video = Video {
    px: (320, 240),
    fps: 12,
};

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

/// Options for a run that plays no sound on any host: the null output.
fn options() -> PaneOptions {
    options_with(&[])
}

/// [`options`] with `more` set after them.
fn options_with(more: &[(&'static str, &'static str)]) -> PaneOptions {
    let mut extra = vec![("ao", "null")];
    extra.extend_from_slice(more);
    PaneOptions::SESSION.with_extra(Box::leak(extra.into_boxed_slice()))
}

/// [`options`] with the player starting paused.
fn paused() -> PaneOptions {
    options_with(&[("pause", "yes")])
}

/// The small picture the frame tests ask for.
const SMALL: Video = Video {
    px: (64, 48),
    fps: 30,
};

/// The first frame the run sends, past any status, failing with `what`
/// when none comes within [`BUDGET`].
fn first_frame(rx: &mpsc::Receiver<Msg>, what: &str) -> view_core::model::LiveFrame {
    let deadline = Instant::now() + host_deadline(BUDGET);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Msg::MediaFrame { frame, .. }) => return frame,
            Ok(Msg::MediaStatus { .. }) => {}
            other => panic!("{what}: the run sent {other:?} first"),
        }
    }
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
    flac(
        dir,
        name,
        title,
        &format!("sine=frequency=440:duration={seconds}"),
    )
}

/// A `seconds`-long silent track titled `title`, written as FLAC to `dir`.
#[cfg(target_os = "linux")]
fn silence(dir: &Path, name: &str, title: &str, seconds: u32) -> PathBuf {
    flac(dir, name, title, &format!("anullsrc=duration={seconds}"))
}

/// The audio ffmpeg's lavfi `source` makes, titled `title`, written as FLAC
/// to `dir`.
fn flac(dir: &Path, name: &str, title: &str, source: &str) -> PathBuf {
    let path = dir.join(name);
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            source,
        ])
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

/// A `seconds`-long test pattern over a sine tone, 160 by 120 pixels,
/// written as MPEG-4 to `dir`.
fn clip(dir: &Path, name: &str, seconds: u32) -> PathBuf {
    let path = dir.join(name);
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=size=160x120:rate=25:duration={seconds}"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency=440:duration={seconds}"))
        .args(["-c:v", "mpeg4", "-c:a", "aac", "-shortest"])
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

fn start(paths: Vec<PathBuf>, generation: u64) -> (PaneRun, mpsc::Receiver<Msg>) {
    let (sink, rx) = channel();
    (
        pane::start(generation, paths, AUDIO, options(), sink).unwrap(),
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
    let (run, rx) = start(vec![first.clone(), second.clone()], 41);

    let playing = until(&rx, "the position advancing", |s| s.position_ms >= 300);
    assert!(!playing.paused);
    assert_eq!((playing.index, playing.count), (0, 2));
    assert_eq!(playing.title, "First");
    assert_eq!(playing.duration_ms, Some(6000));

    run.command(MediaCommand::TogglePause);
    let paused = until(&rx, "the pause", |s| s.paused);
    // keys answered while paused report the position the pause left. mpv
    // reports one more position some time after the pause, once the audio
    // queued ahead of it is accounted for, and that report can land after
    // any of the keys, so the positions take at most two values
    run.command(MediaCommand::Volume { percent: -2 });
    let quieter = until(&rx, "the volume", |s| s.volume == playing.volume - 2);
    assert!(quieter.paused && !quieter.muted);
    run.command(MediaCommand::ToggleMute);
    let muted = until(&rx, "the mute", |s| s.muted);
    run.command(MediaCommand::Volume { percent: -2 });
    let again = until(&rx, "the volume again", |s| s.volume == playing.volume - 4);
    assert!(again.paused);
    let positions = [&paused, &quieter, &muted, &again].map(|s| s.position_ms);
    assert!(
        positions.is_sorted() && positions.windows(2).filter(|w| w[0] != w[1]).count() <= 1,
        "the position moved while paused: {positions:?}"
    );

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
    let (run, rx) = start(vec![first, second], 42);
    until(&rx, "the second run playing", |s| s.position_ms > 0);
    run.stop();
    let after = rest(&rx);
    assert!(after.is_empty(), "a stopped run sent {after:?}");
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// A video plays in the tile's pixels: its frames reach the loop at the size
/// asked for, on one stream with a rising seq, showing a picture and not a
/// blank; a resize changes the size of the frames after it; the end of the
/// list sends one end; and a stopped run sends no frame once its stop has
/// returned.
#[test]
fn libmpv_video_frames_reach_the_loop() {
    use std::sync::Mutex;

    if skipped() {
        return;
    }
    let dir = ScratchDir::new("media-pane-video").unwrap();
    let video = clip(dir.path(), "clip.mp4", 2);
    let small = SMALL;
    let (sink, rx) = channel();
    let run = pane::start(81, vec![video.clone()], small, options(), sink).unwrap();
    let frame = |what: &str, ready: &mut dyn FnMut(&view_core::model::LiveFrame) -> bool| {
        let deadline = Instant::now() + host_deadline(BUDGET);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::MediaFrame { generation, frame }) => {
                    assert_eq!(generation, 81);
                    if ready(&frame) {
                        return frame;
                    }
                }
                Ok(Msg::MediaStatus { .. }) => {}
                other => panic!("{what}: the run sent {other:?} first"),
            }
        }
    };
    let first = frame("a first frame", &mut |_| true);
    assert_eq!((first.image.width, first.image.height), (64, 48));
    let (mut last, mut colourful) = (first.seq, false);
    let later = frame("frames after the first", &mut |f| {
        assert_eq!(f.stream, first.stream, "a frame came on another stream");
        assert!(f.seq > last, "seq {} came after {last}", f.seq);
        last = f.seq;
        let mut pixels = f
            .image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| (px[0], px[1], px[2]));
        let one = pixels.next();
        colourful |= pixels.any(|px| Some(px) != one);
        assert!(f
            .image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255));
        f.seq >= first.seq + 3 && colourful
    });
    assert!(colourful, "every frame was one colour");

    // 90 pixels is 360 bytes a row, which the renderer's 64-byte rows pad
    run.resize((90, 40), small.fps);
    let resized = frame("a frame at the new size", &mut |f| {
        (f.image.width, f.image.height) == (90, 40)
    });
    assert_eq!(resized.stream, later.stream);
    // a 4:3 picture in 90 by 40 pixels stands 53 wide between black bars,
    // so a row read at the wrong stride shows the picture in a bar
    let rows: Vec<&[u8]> = resized.image.rgba.chunks(90 * 4).collect();
    assert_eq!(rows.len(), 40);
    let dark = |px: &[u8; 4]| px[..3].iter().all(|&c| c < 24);
    for (at, row) in rows.iter().enumerate() {
        let (pixels, _) = row.as_chunks::<4>();
        assert!(
            pixels[..12].iter().chain(&pixels[78..]).all(dark),
            "row {at} shows the picture in a bar"
        );
        assert!(
            pixels[30..60].iter().any(|px| !dark(px)),
            "row {at} shows no picture"
        );
    }
    let ended: Vec<_> = rest(&rx)
        .into_iter()
        .filter_map(|msg| match msg {
            Msg::MediaEnded {
                generation,
                outcome,
            } => Some((generation, outcome)),
            Msg::MediaStatus { .. } | Msg::MediaFrame { .. } => None,
            other => panic!("the run sent {other:?}"),
        })
        .collect();
    assert_eq!(ended, [(81, LoanOutcome::Resumed)], "one end, for this run");
    assert!(run.wait_done(host_deadline(BUDGET)));

    let stopped = Arc::new(AtomicBool::new(false));
    let late = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = mpsc::channel();
    let sink: pane::Sink = {
        let (stopped, late) = (Arc::clone(&stopped), Arc::clone(&late));
        Box::new(move |msg| {
            if stopped.load(Ordering::SeqCst) {
                late.lock().unwrap().push(format!("{msg:?}"));
            }
            let _ = tx.send(msg);
            true
        })
    };
    let run = pane::start(82, vec![video.clone()], small, options(), sink).unwrap();
    let deadline = Instant::now() + host_deadline(BUDGET);
    while !matches!(
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now())),
        Ok(Msg::MediaFrame { .. })
    ) {
        assert!(Instant::now() < deadline, "the second run drew no frame");
    }
    run.stop();
    stopped.store(true, Ordering::SeqCst);
    assert!(run.wait_done(host_deadline(BUDGET)));
    assert!(late.lock().unwrap().is_empty(), "after the stop: {late:?}");

    // a song and then a video in one run: no frame while the song plays,
    // and the video's frames once it does
    let song = tone(dir.path(), "song.flac", "Song", 1);
    let (sink, rx) = channel();
    let run = pane::start(83, vec![song, video], small, options(), sink).unwrap();
    let mut index = 0;
    let deadline = Instant::now() + host_deadline(BUDGET);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Msg::MediaStatus { status, .. }) => index = status.index,
            Ok(Msg::MediaFrame { frame, .. }) => {
                assert_eq!(index, 1, "a frame came while the song played");
                assert_eq!((frame.image.width, frame.image.height), (64, 48));
                break;
            }
            other => panic!("the mixed run sent {other:?} before a frame"),
        }
    }
    run.stop();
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

/// Names a sound output no mpv has for the view binary `cmd` starts, so the
/// tile's player opens no device and falls back to the null output, as on a
/// host with no sound device, and nothing is heard on a developer's machine
/// either.
#[cfg(target_os = "linux")]
fn without_sound(cmd: &mut portable_pty::CommandBuilder) {
    cmd.env("VIEW_MEDIA_AUDIO_OUTPUT", "view-test-no-device");
}

/// The view binary opens an audio file in the media tile, whose bottom edge
/// reads the player's status, and `q` closes the tile and ends the player's
/// thread and every thread libmpv started for it. No sound output opens, so
/// the player plays on without sound and the tile says so.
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
    without_sound(&mut cmd);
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
    assert!(
        shows(&mut session, "No sound device was found"),
        "the tile never said it plays without sound:\n{}",
        session.screen()
    );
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

/// `[media] audio_output` in the config file reaches the tile's player, on a
/// host with a sound device and on one without: told to use the null output
/// it never says it found no sound device, and told to use an output no mpv
/// has it says so. The track is silent, so a player that ignored the file
/// and opened a real device plays nothing a person hears.
#[cfg(target_os = "linux")]
#[test]
fn the_sound_output_the_config_file_names_reaches_the_tiles_player() {
    if skipped() {
        return;
    }
    assert!(
        !played_saying_no_device("null"),
        "the player chose its own output over the null one the file names"
    );
    assert!(
        played_saying_no_device("view-test-no-device"),
        "the player found a sound device the file never named"
    );
}

/// Whether the tile's player, with `[media] audio_output = output` in the
/// config file, said it found no sound device by the time a second of a
/// silent track had played.
#[cfg(target_os = "linux")]
fn played_saying_no_device(output: &str) -> bool {
    use common::{view_command_with, wait_until};
    use view_oracle::PtySession;
    use view_test_support::reap::Stray;

    let home = ScratchDir::new("media-pane-ao").unwrap();
    let runtime = ScratchDir::for_sockets("media-pane-ao-run").unwrap();
    silence(home.path(), "song.flac", "Song", 30);
    let config = home.join("view.toml");
    std::fs::write(&config, format!("[media]\naudio_output = {output:?}\n")).unwrap();
    let init = home.join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('VimEnter', { once = true, callback = function()\n  \
         vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'AO MARKER' })\n  \
         vim.bo.modified = false\nend })\n",
    )
    .unwrap();
    let mut cmd = view_command_with(&home, &init, &["--config", config.to_str().unwrap()]);
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    let servers = Stray::holding_dir(runtime.path());
    let mut session = PtySession::spawn_configured(cmd, 120, 30).unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| s.screen().contains("AO MARKER")),
        "{}",
        session.screen()
    );
    let _ = servers.held();

    session.send(b":e song.flac\r").unwrap();
    let mut told_silent = false;
    let played_a_second = wait_until(&mut session, BUDGET, |s| {
        let screen = s.screen();
        told_silent |= screen.contains("No sound device was found");
        played(&screen).is_some_and(|seconds| seconds >= 1)
    });
    assert!(
        played_a_second,
        "the song never played under {output}:\n{}",
        session.screen()
    );
    told_silent |= session.screen().contains("No sound device was found");

    session.send(b":qa!\r").unwrap();
    assert!(
        session.wait_for_exit(host_deadline(BUDGET)).is_some(),
        "view did not exit:\n{}",
        session.screen()
    );
    told_silent
}

/// The seconds the media tile's status reads as played, from its
/// `▶ MM:SS` mark.
#[cfg(target_os = "linux")]
fn played(screen: &str) -> Option<u32> {
    let (_, after) = screen.split_once("▶ ")?;
    let (minutes, rest) = after.split_once(':')?;
    let seconds = rest.get(..2)?;
    Some(minutes.trim().parse::<u32>().ok()? * 60 + seconds.parse::<u32>().ok()?)
}

/// A media tile in a window of its own plays on through a typed `:restart`
/// and then a `:detach` that leaves view attached: each time the editor view
/// shows after it opens the tile's window again with the same run playing,
/// its position past where it stood when the command was typed, and with no
/// second player started.
#[cfg(target_os = "linux")]
#[test]
fn a_windowed_tile_plays_on_through_a_typed_restart_and_detach() {
    use common::{view_command_with, wait_until};
    use view_oracle::PtySession;
    use view_test_support::reap::Stray;

    if skipped() {
        return;
    }
    let home = ScratchDir::new("media-restart").unwrap();
    let runtime = ScratchDir::for_sockets("media-restart-run").unwrap();
    tone(home.path(), "song.flac", "Song", 120);
    let config = home.join("view.toml");
    std::fs::write(&config, "[ui.surfaces.media]\nplacement = \"windowed\"\n").unwrap();
    let record = home.join("vimenter.txt");
    let init = home.join("init.lua");
    std::fs::write(
        &init,
        format!(
            "vim.api.nvim_create_autocmd('VimEnter', {{ once = true, callback = function()\n  \
             vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ 'RESTART MARKER' }})\n  \
             vim.bo.modified = false\n  \
             vim.fn.writefile({{ tostring(vim.fn.getpid()) }}, '{out}.part')\n  \
             vim.fn.rename('{out}.part', '{out}')\nend }})\n",
            out = record.display()
        ),
    )
    .unwrap();
    let mut cmd = view_command_with(&home, &init, &["--config", config.to_str().unwrap()]);
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    without_sound(&mut cmd);
    let servers = Stray::holding_dir(runtime.path());
    let mut session = PtySession::spawn_configured(cmd, 120, 30).unwrap();
    let engine = |session: &mut PtySession| -> u32 {
        assert!(
            wait_until(session, BUDGET, |_| record.exists()),
            "the editor never recorded its pid:\n{}",
            session.screen()
        );
        std::fs::read_to_string(&record)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    let old = engine(&mut session);
    let _ = servers.held();
    let pid = session.pid().unwrap();

    session.send(b":e song.flac\r").unwrap();
    let mut before = 0;
    assert!(
        wait_until(&mut session, BUDGET, |s| {
            before = played(&s.screen()).unwrap_or(0);
            before >= 2 && s.screen().contains("vol 100%")
        }),
        "the tile never played:\n{}",
        session.screen()
    );
    let players = threads(pid)
        .iter()
        .filter(|name| *name == "media-pane")
        .count();
    assert_eq!(players, 1, "{:?}", threads(pid));

    std::fs::remove_file(&record).unwrap();
    session.send(b":restart\r").unwrap();
    let new = engine(&mut session);
    assert_ne!(new, old, "the editor did not restart");
    let _ = servers.held();
    let mut after = 0;
    assert!(
        wait_until(&mut session, BUDGET, |s| {
            let screen = s.screen();
            after = played(&screen).unwrap_or(0);
            screen.contains("RESTART MARKER") && screen.contains("vol 100%") && after > before
        }),
        "the tile did not come back playing past {before}s:\n{}",
        session.screen()
    );
    let players = threads(pid)
        .iter()
        .filter(|name| *name == "media-pane")
        .count();
    assert_eq!(players, 1, "{:?}", threads(pid));

    // a session started without `--detachable` stays on the same editor
    let before = played(&session.screen()).unwrap_or(after);
    session.send(b":detach\r").unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| s.screen().contains("detachable;")),
        "the detach was not refused:\n{}",
        session.screen()
    );
    let mut after = 0;
    assert!(
        wait_until(&mut session, BUDGET, |s| {
            let screen = s.screen();
            after = played(&screen).unwrap_or(0);
            screen.contains("vol 100%") && after >= before + 2
        }),
        "the tile did not play on past {before}s after the detach:\n{}",
        session.screen()
    );
    let players = threads(pid)
        .iter()
        .filter(|name| *name == "media-pane")
        .count();
    assert_eq!(players, 1, "{:?}", threads(pid));

    session.send(b":qa!\r").unwrap();
    assert!(
        session.wait_for_exit(host_deadline(BUDGET)).is_some(),
        "view did not exit:\n{}",
        session.screen()
    );
}

/// `<Esc>` in a windowed tile, under a config mapping `<Esc><Esc>`, leaves
/// for the code at once, and a line typed right behind it lands in the
/// code.
/// Back in the tile from the code, `q` closes it and the code takes the
/// whole width back.
#[cfg(target_os = "linux")]
#[test]
fn esc_then_typing_in_a_windowed_tile_types_into_the_code_and_q_from_it_reflows() {
    use common::{view_command_with, wait_until};
    use view_oracle::PtySession;
    use view_test_support::reap::Stray;

    if skipped() {
        return;
    }
    let home = ScratchDir::new("media-esc").unwrap();
    let runtime = ScratchDir::for_sockets("media-esc-run").unwrap();
    tone(home.path(), "song.flac", "Song", 120);
    let config = home.join("view.toml");
    std::fs::write(&config, "[ui.surfaces.media]\nplacement = \"windowed\"\n").unwrap();
    let init = home.join("init.lua");
    std::fs::write(
        &init,
        "vim.keymap.set('n', '<Esc><Esc>', '<Cmd>echo \"twice\"<CR>')\n\
         vim.api.nvim_create_autocmd('VimEnter', { once = true, callback = function()\n  \
         vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'ESC MARKER' })\n  \
         vim.bo.modified = false\nend })\n",
    )
    .unwrap();
    let mut cmd = view_command_with(&home, &init, &["--config", config.to_str().unwrap()]);
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    without_sound(&mut cmd);
    let servers = Stray::holding_dir(runtime.path());
    let mut session = PtySession::spawn_configured(cmd, 120, 30).unwrap();
    let shows = |session: &mut PtySession, text: &str| {
        wait_until(session, BUDGET, |s| s.screen().contains(text))
    };
    assert!(shows(&mut session, "ESC MARKER"), "{}", session.screen());
    let _ = servers.held();

    session.send(b":e song.flac\r").unwrap();
    assert!(
        shows(&mut session, "vol 100%"),
        "the tile never played:\n{}",
        session.screen()
    );
    // the tile's frame takes the accent and the caret goes while the
    // keyboard is in the tile
    let frame = |s: &vt100::Screen| {
        let (rows, cols) = s.size();
        (0..rows).find_map(|row| {
            (cols / 2..cols).find_map(|col| {
                s.cell(row, col)
                    .filter(|cell| cell.contents() == "\u{256d}")
                    .map(vt100::Cell::fgcolor)
            })
        })
    };
    let focused = session.with_screen(frame);
    assert!(focused.is_some(), "no tile frame:\n{}", session.screen());
    // wider than the half the code keeps beside the tile
    let typed = format!("typed{}", "x".repeat(90));
    session.send(b"\x1b").unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| s.with_screen(|screen| !screen
            .hide_cursor()
            && frame(screen) != focused)),
        "the keyboard never left the tile:\n{}",
        session.screen()
    );
    session.send(format!("O{typed}\x1b").as_bytes()).unwrap();
    assert!(
        shows(&mut session, "typedxxx"),
        "the line never reached the code:\n{}",
        session.screen()
    );
    let screen = session.screen();
    assert!(
        !screen.contains("E21"),
        "the keys reached the tile:\n{screen}"
    );
    assert!(screen.contains("vol 100%"), "the tile closed:\n{screen}");

    let unfocused = session.with_screen(frame);
    assert!(unfocused.is_some(), "no tile frame:\n{}", session.screen());
    session.send(b"\x17l").unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| s.with_screen(|screen| screen
            .hide_cursor()
            && frame(screen) != unfocused)),
        "the keyboard never reached the tile:\n{}",
        session.screen()
    );
    session.send(b"q").unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| {
            let screen = s.screen();
            !screen.contains("vol 100%") && screen.contains(&typed)
        }),
        "the code did not take the width back:\n{}",
        session.screen()
    );

    session.send(b":qa!\r").unwrap();
    assert!(
        session.wait_for_exit(host_deadline(BUDGET)).is_some(),
        "view did not exit:\n{}",
        session.screen()
    );
}

/// The colours of every half-block cell on the screen, top to bottom.
#[cfg(target_os = "linux")]
fn half_blocks(screen: &vt100::Screen) -> Vec<(vt100::Color, vt100::Color)> {
    let (rows, cols) = screen.size();
    (0..rows)
        .flat_map(|row| (0..cols).map(move |col| (row, col)))
        .filter_map(|(row, col)| screen.cell(row, col))
        .filter(|cell| cell.contents() == "▀")
        .map(|cell| (cell.fgcolor(), cell.bgcolor()))
        .collect()
}

/// The view binary opens a video in the media tile, on a terminal that
/// shows no pictures, as half-block cells whose colours change as it plays,
/// and `q` closes the tile, takes the picture off the screen and ends every
/// thread the player started.
#[cfg(target_os = "linux")]
#[test]
fn a_video_opens_in_the_tile_in_half_blocks_and_q_leaves_no_player() {
    use common::{view_command_on, wait_until};
    use view_oracle::PtySession;
    use view_test_support::reap::Stray;

    if skipped() {
        return;
    }
    let home = ScratchDir::new("media-video-view").unwrap();
    let runtime = ScratchDir::for_sockets("media-video-view-run").unwrap();
    clip(home.path(), "clip.mp4", 30);
    let init = home.join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('VimEnter', { once = true, callback = function()\n  \
         vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'VIDEO MARKER' })\n  \
         vim.bo.modified = false\nend })\n",
    )
    .unwrap();
    // the standard tier claims no picture protocol, so the tile draws in
    // half blocks
    let mut cmd = view_command_on(&home, &init, "standard");
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    without_sound(&mut cmd);
    let servers = Stray::holding_dir(runtime.path());
    let mut session = PtySession::spawn_configured(cmd, 120, 30).unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| s
            .screen()
            .contains("VIDEO MARKER")),
        "{}",
        session.screen()
    );
    let _ = servers.held();
    let pid = session.pid().unwrap();
    let before = threads(pid);

    session.send(b":e clip.mp4\r").unwrap();
    let mut first = Vec::new();
    assert!(
        wait_until(&mut session, BUDGET, |s| {
            first = s.with_screen(half_blocks);
            !first.is_empty()
        }),
        "the tile never drew the video:\n{}",
        session.screen()
    );
    assert!(
        wait_until(&mut session, BUDGET, |s| s.with_screen(half_blocks)
            != first),
        "the video's cells never changed:\n{}",
        session.screen()
    );
    let playing = threads(pid);
    assert!(
        playing.iter().any(|name| name == "media-picture"),
        "no render thread while playing: {playing:?}"
    );

    session.send(b"q").unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| s
            .with_screen(half_blocks)
            .is_empty()),
        "q left the picture on screen:\n{}",
        session.screen()
    );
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

/// An mpv config in a folder the player is pointed at as its config folder
/// never reaches it: a config that turns the terminal on, opens an IPC
/// socket, keeps the player open at the end and sets the volume changes
/// nothing. The run plays at mpv's own volume, no socket file is made, and
/// the run ends at the end of its list.
#[test]
fn an_mpv_config_in_the_players_folder_never_reaches_it() {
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
    let folder: &'static str = Box::leak(dir.path().to_str().unwrap().to_owned().into_boxed_str());
    let (sink, rx) = channel();
    let pointed = options_with(Box::leak(Box::new([("config-dir", folder)])));
    let run = pane::start(51, vec![song], AUDIO, pointed, sink).unwrap();
    let playing = until(&rx, "the run playing", |s| s.position_ms > 0);
    assert_eq!(playing.volume, 100, "the run read the config's volume");
    assert!(!socket.exists(), "the config's IPC socket was made");
    assert_eq!(
        ends(&rx),
        [(51, LoanOutcome::Resumed)],
        "the run did not end at the end of its list"
    );
    assert!(!socket.exists(), "the config's IPC socket was made");
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// The view binary's tile reads none of the person's own mpv config, from
/// `MPV_HOME` or from the XDG config folder: a config there that turns the
/// terminal on, prints its own status and messages, opens an IPC socket and
/// sets the volume leaves the tile playing at mpv's own volume, writes
/// nothing of the player's to the terminal, and makes no socket file.
#[cfg(target_os = "linux")]
#[test]
fn the_tile_reads_none_of_the_users_mpv_config() {
    use common::{view_command, wait_until};
    use view_oracle::PtySession;
    use view_test_support::reap::Stray;

    if skipped() {
        return;
    }
    let home = ScratchDir::new("media-user-conf").unwrap();
    let runtime = ScratchDir::for_sockets("media-user-conf-run").unwrap();
    tone(home.path(), "song.flac", "Song", 30);
    let socket = runtime.join("mpv-ipc");
    let conf = format!(
        "terminal=yes\ninput-terminal=yes\nmsg-level=all=v\nterm-playing-msg=MPVLEAK\n\
         term-status-msg=MPVLEAK ${{time-pos}}\ninput-ipc-server={}\nvolume=37\n",
        socket.display()
    );
    let mpv_home = home.join("mpv-home");
    for dir in [home.join("config").join("mpv"), mpv_home.clone()] {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mpv.conf"), &conf).unwrap();
    }
    let init = home.join("init.lua");
    std::fs::write(
        &init,
        "vim.api.nvim_create_autocmd('VimEnter', { once = true, callback = function()\n  \
         vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'CONF MARKER' })\n  \
         vim.bo.modified = false\nend })\n",
    )
    .unwrap();
    let mut cmd = view_command(&home, &init);
    cmd.env("XDG_RUNTIME_DIR", runtime.path());
    without_sound(&mut cmd);
    cmd.env("MPV_HOME", &mpv_home);
    let servers = Stray::holding_dir(runtime.path());
    let mut session = PtySession::spawn_configured(cmd, 120, 30).unwrap();
    let shows = |session: &mut PtySession, text: &str| {
        wait_until(session, BUDGET, |s| s.screen().contains(text))
    };
    assert!(shows(&mut session, "CONF MARKER"), "{}", session.screen());
    let _ = servers.held();

    session.send(b":e song.flac\r").unwrap();
    assert!(
        shows(&mut session, "vol 100%"),
        "the tile never played at mpv's own volume:\n{}",
        session.screen()
    );
    assert!(shows(&mut session, "▶ 00:0"), "{}", session.screen());
    // a status the player printed would land within its own pace of the
    // position moving on
    assert!(shows(&mut session, "▶ 00:02"), "{}", session.screen());
    let screen = session.screen();
    assert!(
        !screen.contains("MPVLEAK"),
        "the player wrote to the terminal:\n{screen}"
    );
    assert!(
        !screen.contains("vol 37%"),
        "the config's volume applied:\n{screen}"
    );
    assert!(!socket.exists(), "the config's IPC socket was made");

    session.send(b"q").unwrap();
    assert!(
        wait_until(&mut session, BUDGET, |s| !s.screen().contains("vol 100%")),
        "q left the tile open:\n{}",
        session.screen()
    );
    session.send(b":qa!\r").unwrap();
    assert!(
        session.wait_for_exit(host_deadline(BUDGET)).is_some(),
        "view did not exit:\n{}",
        session.screen()
    );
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
    let (run, rx) = start(vec![list], 61);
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
    let (run, rx) = start(vec![url], 71);
    let playing = until(&rx, "the URL playing", |s| s.position_ms >= 300);
    assert_eq!(playing.title, "Far");
    assert!(server.hits() >= 1);
    run.stop();
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// A paused video sends its frame and then no other, so a frame the loop's
/// channel refused is drawn and sent again: every frame is refused for a
/// spell longer than the player's own start, and the picture still comes.
#[test]
fn a_paused_videos_frame_the_loop_refused_is_sent_again() {
    use std::sync::Mutex;

    if skipped() {
        return;
    }
    let dir = ScratchDir::new("media-pane-refused").unwrap();
    let video = clip(dir.path(), "clip.mp4", 2);
    let first_refusal: Arc<Mutex<Option<Instant>>> = Arc::default();
    let spell = host_deadline(Duration::from_secs(1));
    let (tx, rx) = mpsc::channel();
    let sink: pane::Sink = {
        let first_refusal = Arc::clone(&first_refusal);
        Box::new(move |msg| {
            if matches!(msg, Msg::MediaFrame { .. }) {
                let mut first = first_refusal.lock().unwrap();
                if first.get_or_insert_with(Instant::now).elapsed() < spell {
                    return false;
                }
            }
            let _ = tx.send(msg);
            true
        })
    };
    let run = pane::start(91, vec![video], SMALL, paused(), sink).unwrap();
    let frame = first_frame(&rx, "the paused picture after its refusals");
    assert!(
        first_refusal.lock().unwrap().is_some(),
        "no frame was refused"
    );
    assert_eq!((frame.image.width, frame.image.height), (64, 48));
    run.stop();
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// A frame the loop takes before the status saying the file has a picture
/// is one the loop drops, so once that status is taken the picture is
/// drawn again: a paused video still shows, though its first status was
/// refused and its one frame went ahead of the retry.
#[test]
fn a_frame_ahead_of_the_status_that_shows_pictures_is_drawn_again() {
    use std::sync::Mutex;

    if skipped() {
        return;
    }
    let dir = ScratchDir::new("media-pane-late-status").unwrap();
    let video = clip(dir.path(), "clip.mp4", 2);
    let refused = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let sink: pane::Sink = {
        let refused = Arc::clone(&refused);
        // one lock over the refusal and the send keeps the receiver's order
        // the order the loop would take them in
        let tx = Mutex::new(tx);
        Box::new(move |msg| {
            let tx = tx.lock().unwrap();
            let pictured = matches!(&msg, Msg::MediaStatus { status, .. } if status.video);
            if pictured && !refused.swap(true, Ordering::SeqCst) {
                return false;
            }
            let _ = tx.send(msg);
            true
        })
    };
    let run = pane::start(92, vec![video], SMALL, paused(), sink).unwrap();
    let deadline = Instant::now() + host_deadline(BUDGET);
    let mut shows = false;
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Msg::MediaStatus { status, .. }) => shows = status.video,
            Ok(Msg::MediaFrame { .. }) if shows => break,
            Ok(Msg::MediaFrame { .. }) => {}
            other => panic!("no frame came after the status with a picture: {other:?}"),
        }
    }
    assert!(refused.load(Ordering::SeqCst), "no status was refused");
    run.stop();
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// A run held to two frames a second on a 25 frames a second clip takes
/// the frames between undrawn and plays on: it ends when the clip does,
/// and its frames rise no faster than its cap.
#[test]
fn a_run_under_its_cap_plays_on_time_and_draws_at_the_cap() {
    if skipped() {
        return;
    }
    let dir = ScratchDir::new("media-pane-cap").unwrap();
    let video = clip(dir.path(), "clip.mp4", 2);
    let capped = Video {
        px: (64, 48),
        fps: 2,
    };
    let (sink, rx) = channel();
    let started = Instant::now();
    let run = pane::start(93, vec![video], capped, options(), sink).unwrap();
    let mut seqs = Vec::new();
    let mut ended = Vec::new();
    for msg in rest(&rx) {
        match msg {
            Msg::MediaFrame { frame, .. } => seqs.push(frame.seq),
            Msg::MediaEnded { outcome, .. } => ended.push(outcome),
            Msg::MediaStatus { .. } => {}
            other => panic!("the run sent {other:?}"),
        }
    }
    let took = started.elapsed();
    assert_eq!(ended, [LoanOutcome::Resumed]);
    assert!(
        took <= host_deadline(Duration::from_secs(5)),
        "a two-second clip took {took:?}"
    );
    assert!(!seqs.is_empty(), "the run drew no frame");
    let cap = took.as_secs_f64().ceil() as u64 * 2 + 1;
    assert!(
        seqs.len() as u64 <= cap && seqs.last().copied().unwrap_or(0) <= cap,
        "{} frames, the last seq {:?}, in {took:?}",
        seqs.len(),
        seqs.last()
    );
    assert!(run.wait_done(host_deadline(BUDGET)));
}

/// A paused run draws while the player starts, its first frame and the
/// redraw the player asks for once its output is set up, and then nothing:
/// no frame comes in the half second after that start has had its own.
#[test]
fn a_paused_run_sends_no_frames_once_started() {
    if skipped() {
        return;
    }
    let dir = ScratchDir::new("media-pane-paused").unwrap();
    let video = clip(dir.path(), "clip.mp4", 2);
    let (sink, rx) = channel();
    let run = pane::start(94, vec![video], SMALL, paused(), sink).unwrap();
    let first = first_frame(&rx, "the paused picture");
    let frames_within = |window: Duration| {
        let until = Instant::now() + window;
        let mut seqs = Vec::new();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return seqs;
            }
            match rx.recv_timeout(left) {
                Ok(Msg::MediaFrame { frame, .. }) => seqs.push(frame.seq),
                Ok(Msg::MediaStatus { .. }) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                other => panic!("the paused run sent {other:?}"),
            }
        }
    };
    let starting = frames_within(host_deadline(Duration::from_millis(500)));
    assert!(
        starting.len() <= 2,
        "{starting:?} came after frame {} while the player started",
        first.seq
    );
    let paused = frames_within(host_deadline(Duration::from_millis(500)));
    assert!(paused.is_empty(), "{paused:?} came while paused");
    run.stop();
    assert!(run.wait_done(host_deadline(BUDGET)));
}
