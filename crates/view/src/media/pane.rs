//! The media tile's player: libmpv in this process, one worker thread per
//! run, playing with no window of its own and nothing written to the
//! terminal. A file with a picture is drawn by a second thread
//! ([`render`]), started the first time the run plays one, so a run of
//! audio alone never makes a renderer.
//!
//! The library is opened at the first run, on that run's worker, since
//! loading it maps a few hundred shared objects and takes a third of a second
//! cold. Startup only looks for its file ([`installed`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use view_core::msg::{LoanOutcome, MediaCall, MediaCommand, Msg};
use view_core::native::media_view::MediaStatus;

use super::libmpv::{self, Event, Format, Lib, Player, Value, Wake};

#[path = "pane/render.rs"]
mod render;

#[cfg(any(test, feature = "bench-taps"))]
#[path = "pane/stub.rs"]
mod stub;

/// The least time between two reports that differ only in the position: a
/// status line reads in seconds, and mpv moves the position every audio
/// frame.
const STATUS_PACE: Duration = Duration::from_millis(250);

/// How long quitting waits for the player to be destroyed. A player that
/// hangs on its way out is left to the process exit, which ends it.
pub(crate) const STOP_BOUND: Duration = Duration::from_millis(500);

/// Options every run sets, before the player initializes and again after
/// it. The tile's player has no video output until a file has a picture,
/// when `vo` turns to `libmpv` and draws into memory view owns. It never
/// touches the terminal view draws on, binds no keys of its own, opens no
/// IPC socket, and ends when its list does. A host with no sound device
/// still plays the picture and the status line, and the run reports that
/// it plays without sound.
const FORCED: &[(&str, &str)] = &[
    ("vo", "null"),
    ("terminal", "no"),
    ("input-terminal", "no"),
    ("input-default-bindings", "no"),
    ("input-ipc-server", ""),
    ("osc", "no"),
    ("idle", "once"),
    ("keep-open", "no"),
    ("audio-fallback-to-null", "yes"),
];

/// Options that keep a player to the files it is given, in the tile and full
/// screen alike: a file it plays cannot make it look a URL up, follow a
/// reference to another file such as a playlist's entries, or open anything
/// but local files in what the demuxer reads. A URL named as one of the
/// files still plays.
pub(crate) const CONTAINED: &[(&str, &str)] = &[
    ("ytdl", "no"),
    ("access-references", "no"),
    ("demuxer-lavf-o", "protocol_whitelist=[file,crypto,data]"),
];

/// `[media] audio_output` as the config resolved it, recorded once at
/// startup for the tile and full screen alike: the outputs it names, or
/// `None` under `auto`.
static CONFIGURED_AUDIO_OUTPUT: OnceLock<Option<String>> = OnceLock::new();

/// Records the sound outputs `[media] audio_output` names, `None` under
/// `auto`, for every player started after it.
pub(crate) fn configure_audio_output(named: Option<String>) {
    let _ = CONFIGURED_AUDIO_OUTPUT.set(named);
}

/// mpv's own order of sound outputs on Linux and the BSDs, as in mpv 0.41's
/// `audio/out/ao.c`, with PipeWire left out. A name the host's mpv was built
/// without is passed over.
const WITHOUT_PIPEWIRE: &str = "pulse,alsa,oss,jack,sndio,sdl,openal";

/// [`audio_outputs`] for the configured `[media] audio_output`, this
/// process's environment and the system's PipeWire folder.
pub(crate) fn host_audio_outputs(extra: &[(&str, &str)]) -> Option<String> {
    audio_outputs(
        extra,
        CONFIGURED_AUDIO_OUTPUT.get().and_then(Option::as_deref),
        &|key| std::env::var_os(key),
        Path::new(SYSTEM_PIPEWIRE),
    )
}

/// The folder a system-wide PipeWire server puts its socket in.
pub(crate) const SYSTEM_PIPEWIRE: &str = "/run/pipewire";

/// The libmpv client API version the in-pane player would drive, as
/// `(major, minor)`, opening the library the way the first run does, or the
/// loader's reason it cannot be opened.
pub(crate) fn library_api_version() -> Result<(u64, u64), String> {
    library().map(Lib::api_version)
}

/// The `ao` a run sets ahead of `extra`, or `None` for mpv's own choice: the
/// outputs `named` lists, and otherwise mpv's order without PipeWire where
/// no PipeWire server answers, read through `var`, `system` being where a
/// system-wide server has its socket. libpipewire can hang for good tearing
/// down a connection that found no server, about one open in fifty, and the
/// player stays at 00:00 with it. An `extra` that sets `ao` decides alone.
pub(crate) fn audio_outputs(
    extra: &[(&str, &str)],
    named: Option<&str>,
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    system: &Path,
) -> Option<String> {
    if extra.iter().any(|&(name, _)| name == "ao") {
        return None;
    }
    if let Some(named) = named.filter(|list| !list.is_empty()) {
        return Some(named.to_owned());
    }
    if cfg!(any(target_os = "macos", not(unix))) || pipewire_answers(var, system) {
        return None;
    }
    Some(WITHOUT_PIPEWIRE.to_owned())
}

/// Whether a PipeWire server accepts a connection on a socket a PipeWire
/// client would try: each one `PIPEWIRE_REMOTE` names, alone or in
/// PipeWire's `[a, b]` list form, or `pipewire-0`, in the runtime folder the
/// environment names or in `system`.
#[cfg(unix)]
fn pipewire_answers(var: &dyn Fn(&str) -> Option<std::ffi::OsString>, system: &Path) -> bool {
    let remote = var("PIPEWIRE_REMOTE");
    let listed = remote
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
        .and_then(|value| value.trim().strip_prefix('[')?.strip_suffix(']'));
    let names: Vec<PathBuf> = match listed {
        Some(list) => list
            .split(',')
            .map(|name| name.trim().trim_matches(['"', '\'']))
            .filter(|name| !name.is_empty())
            .map(PathBuf::from)
            .collect(),
        None => vec![remote.map_or_else(|| PathBuf::from("pipewire-0"), PathBuf::from)],
    };
    let user = ["PIPEWIRE_RUNTIME_DIR", "XDG_RUNTIME_DIR", "USERPROFILE"]
        .iter()
        .find_map(|key| var(key))
        .map(PathBuf::from);
    names
        .iter()
        .flat_map(|name| {
            if name.is_absolute() {
                vec![name.clone()]
            } else {
                user.iter()
                    .map(PathBuf::as_path)
                    .chain([system])
                    .map(|dir| dir.join(name))
                    .collect()
            }
        })
        .any(|socket| std::os::unix::net::UnixStream::connect(socket).is_ok())
}

#[cfg(not(unix))]
fn pipewire_answers(_: &dyn Fn(&str) -> Option<std::ffi::OsString>, _: &Path) -> bool {
    false
}

const PAUSE: u64 = 1;
const TIME_POS: u64 = 2;
const DURATION: u64 = 3;
const VOLUME: u64 = 4;
const MUTE: u64 = 5;
const PLAYLIST_POS: u64 = 6;
const PLAYLIST_COUNT: u64 = 7;
const TITLE: u64 = 8;
const VIDEO: u64 = 9;
const AUDIO_OUTPUT: u64 = 10;

/// The properties a [`MediaStatus`] is built from, by the id each is
/// observed under.
const OBSERVED: &[(u64, &str, Format)] = &[
    (PAUSE, "pause", Format::Flag),
    (TIME_POS, "time-pos", Format::Double),
    (DURATION, "duration", Format::Double),
    (VOLUME, "volume", Format::Double),
    (MUTE, "mute", Format::Flag),
    (PLAYLIST_POS, "playlist-pos", Format::Int),
    (PLAYLIST_COUNT, "playlist-count", Format::Int),
    (TITLE, "metadata/by-key/title", Format::Text),
    (VIDEO, "current-tracks/video/id", Format::Int),
    (AUDIO_OUTPUT, "current-ao", Format::Text),
];

static LIBRARY: OnceLock<Result<Lib, String>> = OnceLock::new();

/// libmpv, opened by the first run that asks.
fn library() -> Result<&'static Lib, String> {
    LIBRARY
        .get_or_init(|| libmpv::load(libmpv::LIBRARY_NAMES))
        .as_ref()
        .map_err(Clone::clone)
}

/// Whether libmpv is on this host, read from the file system alone: a few
/// `stat` calls and, on Linux, one read of the loader's cache. A library that
/// is present and cannot be loaded is found out by the first run, which ends
/// with [`LoanOutcome::PaneUnavailable`] and the loader's reason. A bench
/// build with `VIEW_LIVE_STUB_FPS` set plays every run through the stub
/// (the `stub` module), so it has a tile whatever the host holds.
#[must_use]
pub(crate) fn installed() -> bool {
    #[cfg(feature = "bench-taps")]
    if stub::fps().is_some() {
        return true;
    }
    installed_in(
        &search_dirs(),
        libmpv::LIBRARY_NAMES,
        loader_cache().as_deref(),
    )
}

/// Whether one of `names` is a file: by its own path when it has one, else in
/// one of `dirs` or listed in the loader's `cache`.
fn installed_in(dirs: &[PathBuf], names: &[&str], cache: Option<&[u8]>) -> bool {
    names.iter().any(|name| {
        let path = Path::new(name);
        if path.is_absolute() {
            return path.is_file();
        }
        let listed = cache.is_some_and(|cache| {
            let mut needle = name.as_bytes().to_vec();
            needle.push(0);
            cache
                .windows(needle.len())
                .any(|window| window == needle.as_slice())
        });
        listed || dirs.iter().any(|dir| dir.join(name).is_file())
    })
}

/// The folders the platform loader searches by default, behind the ones the
/// environment adds.
fn search_dirs() -> Vec<PathBuf> {
    let (vars, fixed): (&[&str], Vec<String>) = if cfg!(target_os = "macos") {
        (
            &["DYLD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH"],
            vec!["/opt/homebrew/lib".into(), "/usr/local/lib".into()],
        )
    } else {
        let arch = std::env::consts::ARCH;
        (
            &["LD_LIBRARY_PATH"],
            vec![
                format!("/usr/lib/{arch}-linux-gnu"),
                format!("/lib/{arch}-linux-gnu"),
                "/usr/local/lib".into(),
                "/usr/lib64".into(),
                "/lib64".into(),
                "/usr/lib".into(),
                "/lib".into(),
            ],
        )
    };
    let mut dirs: Vec<PathBuf> = vars
        .iter()
        .filter_map(std::env::var_os)
        .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .collect();
    dirs.extend(fixed.into_iter().map(PathBuf::from));
    dirs
}

/// The glibc loader's cache of library names, where the host has one.
fn loader_cache() -> Option<Vec<u8>> {
    if cfg!(target_os = "linux") {
        std::fs::read("/etc/ld.so.cache").ok()
    } else {
        None
    }
}

/// The mpv command one of the tile's keys runs, or `None` for a command
/// this player has no mapping for.
#[must_use]
pub(crate) fn command_args(cmd: MediaCommand) -> Option<Vec<String>> {
    let words: Vec<String> = match cmd {
        MediaCommand::TogglePause => vec!["cycle".into(), "pause".into()],
        MediaCommand::Seek { seconds } => {
            vec!["seek".into(), seconds.to_string(), "relative".into()]
        }
        MediaCommand::Volume { percent } => {
            vec!["add".into(), "volume".into(), percent.to_string()]
        }
        MediaCommand::ToggleMute => vec!["cycle".into(), "mute".into()],
        MediaCommand::Step { delta: 1 } => vec!["playlist-next".into()],
        MediaCommand::Step { delta: -1 } => vec!["playlist-prev".into()],
        MediaCommand::Step { delta } => {
            vec!["add".into(), "playlist-pos".into(), delta.to_string()]
        }
        _ => return None,
    };
    Some(words)
}

/// Where a run's messages go. A run calls it from its worker thread, and it
/// answers whether the message was taken: `false` when the loop's channel
/// was full.
pub(crate) type Sink = Box<dyn Fn(Msg) -> bool + Send + Sync>;

/// The picture a run draws: at `px` pixels wide and high, at most `fps`
/// frames a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Video {
    /// The tile's size in pixels, width then height.
    pub(crate) px: (u32, u32),
    /// The frame cap.
    pub(crate) fps: u32,
}

/// How a run is set up: which libmpv it opens, and options it sets after
/// the forced ones.
#[derive(Clone, Copy)]
pub(crate) struct PaneOptions {
    library: fn() -> Result<&'static Lib, String>,
    extra: &'static [(&'static str, &'static str)],
}

impl PaneOptions {
    /// The options a session runs with: the libmpv the platform loader
    /// finds, and mpv's own choice of audio output.
    pub(crate) const SESSION: PaneOptions = PaneOptions {
        library,
        extra: &[],
    };

    /// These options with `extra` set after the forced ones, as a test sets
    /// `ao=null` on a host with no sound device.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn with_extra(self, extra: &'static [(&'static str, &'static str)]) -> Self {
        Self { extra, ..self }
    }

    /// These options opening libmpv through `library`.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn with_library(self, library: fn() -> Result<&'static Lib, String>) -> Self {
        Self { library, ..self }
    }
}

/// What a run's worker is asked to do, in the order it was asked.
enum Order {
    /// One of the tile's keys.
    Key(MediaCommand),
    /// Pause a playing player before a suspend, answering whether it did.
    Hold(mpsc::Sender<bool>),
    /// Play again what the last hold paused.
    Release,
}

/// What a run and the threads driving it share.
#[derive(Default)]
struct Shared {
    /// Whether the run was stopped. Every message is sent under this lock,
    /// so once a stop has taken it nothing more is sent.
    stopped: Mutex<bool>,
    /// Signalled by a stop, for an end waiting on a full channel.
    stopping: Condvar,
    wake: Arc<Wake>,
    /// The pixels frames are drawn at, `(0, 0)` while the tile is off
    /// screen, when each frame is taken undrawn.
    px: Mutex<(u32, u32)>,
    /// The most frames a second the run sends, which the render thread
    /// reads before each frame.
    fps: AtomicU32,
    /// Wakes the render thread, once the run has one.
    picture: render::Signal,
}

impl Shared {
    fn stopped(&self) -> bool {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.stopping.notify_all();
        self.wake.wake();
    }

    /// Hands `msg` to `sink` unless the run was stopped, answering whether
    /// it is done with: sent, or not wanted.
    fn send(&self, sink: &Sink, msg: Msg) -> bool {
        let stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        *stopped || sink(msg)
    }

    /// Hands `msg`, a run's end or a status the loop must not miss, to
    /// `sink`, trying again while the loop's channel is full, until it is
    /// taken or the run is stopped. The lock is let go between tries, so a
    /// stop from the loop thread, which drains that channel, is never held
    /// up by it.
    fn send_until_taken(&self, sink: &Sink, msg: &Msg) {
        let mut stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        while !*stopped && !sink(msg.clone()) {
            stopped = self
                .stopping
                .wait_timeout(stopped, END_RETRY)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// How often an end that found the loop's channel full is offered again.
const END_RETRY: Duration = Duration::from_millis(10);

/// How long a suspend waits for the player to pause. A player that takes
/// longer pauses when it gets to the order, which keeps its place ahead of
/// the resume.
const SUSPEND_BOUND: Duration = Duration::from_millis(100);

/// One run of the player, from its start until it ends or is stopped.
/// Dropping it stops the run without waiting.
pub(crate) struct PaneRun {
    generation: u64,
    orders: mpsc::Sender<Order>,
    shared: Arc<Shared>,
    done: mpsc::Receiver<()>,
}

/// Starts a run of `paths` in order on a worker thread of its own, sending
/// [`Msg::MediaStatus`] to `sink` as it plays, [`Msg::MediaFrame`] for each
/// picture `video` lets it send, and one [`Msg::MediaEnded`] when it ends by
/// itself or fails. Once [`PaneRun::stop`] returns, the run sends nothing
/// more. A bench build with `VIEW_LIVE_STUB_FPS` set starts the stub
/// producer in the player's place.
///
/// # Errors
///
/// The host refused the worker thread.
pub(crate) fn start(
    generation: u64,
    paths: Vec<PathBuf>,
    video: Video,
    options: PaneOptions,
    sink: Sink,
) -> std::io::Result<PaneRun> {
    #[cfg(feature = "bench-taps")]
    if let Some(fps) = stub::fps() {
        return stub::start(generation, video.px, stub::rate(fps, video.fps), sink);
    }
    let (orders, received) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    let shared = Arc::new(Shared {
        px: Mutex::new(video.px),
        fps: AtomicU32::new(video.fps),
        ..Shared::default()
    });
    let worker = Arc::clone(&shared);
    let sink = Arc::new(sink);
    view_proc::spawn_thread("media-pane", move || {
        let run = Run {
            generation,
            options,
            shared: &worker,
            sink: &sink,
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            play(&run, &paths, &received)
        }))
        .unwrap_or_else(|_| {
            Some(LoanOutcome::PlayerFailed(
                "the player stopped unexpectedly".to_owned(),
            ))
        });
        drop(finished);
        if let Some(outcome) = outcome {
            worker.send_until_taken(
                &sink,
                &Msg::MediaEnded {
                    generation,
                    outcome,
                },
            );
        }
    })?;
    Ok(PaneRun {
        generation,
        orders,
        shared,
        done,
    })
}

impl PaneRun {
    /// Hands the run one of the tile's keys.
    pub(crate) fn command(&self, cmd: MediaCommand) {
        self.order(Order::Key(cmd));
    }

    fn order(&self, order: Order) {
        if self.orders.send(order).is_ok() {
            self.shared.wake.wake();
        }
    }

    /// Tells the run the tile is now `px` pixels wide and high, and its
    /// frames are held to `fps` a second. A frame rate alone draws nothing
    /// again: the next frame the player has is held to it.
    pub(crate) fn resize(&self, px: (u32, u32), fps: u32) {
        self.shared.fps.store(fps, Ordering::Relaxed);
        let moved = std::mem::replace(
            &mut *self
                .shared
                .px
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            px,
        ) != px;
        if moved {
            self.shared.picture.redraw();
        }
    }

    /// Stops the run without waiting for its player to go.
    pub(crate) fn stop(&self) {
        self.shared.stop();
    }

    /// Whether the run's player is gone, waiting up to `bound` for it.
    pub(crate) fn wait_done(&self, bound: Duration) -> bool {
        matches!(
            self.done.recv_timeout(bound),
            Err(mpsc::RecvTimeoutError::Disconnected)
        )
    }
}

impl Drop for PaneRun {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The run the media tile holds, or none.
pub(crate) struct PlayerSlot {
    run: Mutex<Option<PaneRun>>,
    options: PaneOptions,
}

/// The process's one media tile plays through this slot, so a run outlives
/// an engine restart, which rebuilds the executor, and every way out of the
/// session reaches it.
static PROCESS: PlayerSlot = PlayerSlot::new(PaneOptions::SESSION);

impl PlayerSlot {
    /// An empty slot whose runs start with `options`.
    #[must_use]
    pub(crate) const fn new(options: PaneOptions) -> Self {
        Self {
            run: Mutex::new(None),
            options,
        }
    }

    /// The session's slot.
    #[must_use]
    pub(crate) fn process() -> &'static PlayerSlot {
        &PROCESS
    }

    /// Carries out one of the tile's calls. Nothing here waits on the
    /// player: a start spawns its worker, and the rest are channel sends and
    /// a wake-up. Answers the message a start the host refused a thread for
    /// owes the tile, for the caller to route.
    #[must_use]
    pub(crate) fn call(&self, call: MediaCall, sink: Sink) -> Option<Msg> {
        let mut held = self.run.lock().unwrap_or_else(PoisonError::into_inner);
        match call {
            MediaCall::Start {
                generation,
                paths,
                px,
                fps,
            } => {
                if let Some(old) = held.take() {
                    old.stop();
                }
                match start(generation, paths, Video { px, fps }, self.options, sink) {
                    Ok(run) => *held = Some(run),
                    Err(err) => {
                        return Some(Msg::MediaEnded {
                            generation,
                            outcome: LoanOutcome::PlayerFailed(format!(
                                "the player could not start a thread: {err}"
                            )),
                        })
                    }
                }
            }
            MediaCall::Command { generation, cmd } => {
                if let Some(run) = held.as_ref().filter(|run| run.generation == generation) {
                    run.command(cmd);
                }
            }
            MediaCall::Stop { generation }
                if held
                    .as_ref()
                    .is_some_and(|run| run.generation == generation) =>
            {
                if let Some(run) = held.take() {
                    run.stop();
                }
            }
            // a run this slot no longer holds is already stopped
            MediaCall::Stop { .. } => {}
            MediaCall::Resize {
                generation,
                px,
                fps,
            } => {
                if let Some(run) = held.as_ref().filter(|run| run.generation == generation) {
                    run.resize(px, fps);
                }
            }
            // a kind of call this player does not know asks nothing of it
            _ => {}
        }
        None
    }

    /// Stops the run, waiting up to [`STOP_BOUND`] for its player to go.
    pub(crate) fn stop_bounded(&self) {
        let run = self
            .run
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(run) = run {
            run.stop();
            let _ = run.wait_done(STOP_BOUND);
        }
    }

    /// Pauses a playing run before the process is suspended, returning
    /// whether it paused one within [`SUSPEND_BOUND`]. The run reads its
    /// player's own `pause` when it gets to the order, after every key
    /// typed before it, so music paused a moment ago stays paused.
    pub(crate) fn hold_for_suspend(&self) -> bool {
        let (reply, answer) = mpsc::channel();
        {
            let held = self.run.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(run) = held.as_ref() else {
                return false;
            };
            run.order(Order::Hold(reply));
        }
        matches!(answer.recv_timeout(SUSPEND_BOUND), Ok(true))
    }

    /// Plays again what [`hold_for_suspend`](Self::hold_for_suspend) paused,
    /// including a pause the player got to after the suspend stopped
    /// waiting for it.
    pub(crate) fn resume_after_suspend(&self) {
        let held = self.run.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(run) = held.as_ref() {
            run.order(Order::Release);
        }
    }
}

/// Stops the session's player when dropped, on every way out of the loop.
pub(crate) struct StopsThePlayer;

impl Drop for StopsThePlayer {
    fn drop(&mut self) {
        PlayerSlot::process().stop_bounded();
    }
}

/// What a run's worker plays with.
struct Run<'a> {
    generation: u64,
    options: PaneOptions,
    shared: &'a Arc<Shared>,
    sink: &'a Arc<Sink>,
}

/// Plays `paths`, answering `None` when the run was stopped and how it ended
/// otherwise.
fn play(run: &Run<'_>, paths: &[PathBuf], orders: &mpsc::Receiver<Order>) -> Option<LoanOutcome> {
    let Run {
        generation,
        options,
        shared,
        sink,
        ..
    } = *run;
    // the tile is offered only where the library's file was found, so a
    // library that does not load is one this host has and cannot use
    let lib = match (options.library)() {
        Ok(lib) => lib,
        Err(why) => return Some(LoanOutcome::PaneUnavailable(why)),
    };
    if shared.stopped() {
        return None;
    }
    let audio = host_audio_outputs(options.extra);
    let player = match open(lib, paths, options, audio.as_deref()) {
        Ok(player) => player,
        Err(why) => return Some(LoanOutcome::PlayerFailed(why)),
    };
    if shared.stopped() {
        return None;
    }
    player.publish(&shared.wake);
    // declared after the player, so every way out drops it first
    let mut picture: Option<render::Renderer<'_>> = None;
    let mut picture_refused = false;
    let null_asked = FORCED
        .iter()
        .chain(options.extra)
        .filter(|&&(name, _)| name == "ao")
        .map(|&(_, value)| value)
        .chain(audio.as_deref())
        .flat_map(|list| list.split(','))
        .any(|output| output == "null");
    let mut report = Report::new(paths.len(), null_asked);
    let mut loaded_any = false;
    let mut failure = None;
    let mut held = false;
    // whether the last status the loop took said the file has a picture
    let mut shown_pictures = false;
    loop {
        if shared.stopped() {
            return None;
        }
        while let Ok(order) = orders.try_recv() {
            obey(&player, order, &mut held);
        }
        match player.wait(report.due(Instant::now())) {
            Event::Shutdown => break,
            Event::FileLoaded => loaded_any = true,
            Event::EndFile { failed: Some(why) } => failure = Some(why),
            Event::Property { id, value } => report.take(id, value),
            Event::Timeout | Event::EndFile { failed: None } | Event::Other => {}
        }
        let at = Instant::now();
        if let Some(status) = report.ready(at) {
            let video = status.video;
            let taken = shared.send(sink, Msg::MediaStatus { generation, status });
            report.delivered(taken, at);
            // the loop drops a frame that came before the status saying the
            // file has a picture, and a paused or still picture sends no
            // other
            if taken && video && !shown_pictures {
                shared.picture.redraw();
            }
            if taken {
                shown_pictures = video;
            }
        }
        if report.now.video && picture.is_none() && !picture_refused {
            picture = show_pictures(run, &player);
            picture_refused = picture.is_none();
        }
    }
    drop(picture);
    drop(player);
    Some(match failure {
        Some(why) if !loaded_any => LoanOutcome::PlayerFailed(why),
        _ => LoanOutcome::Resumed,
    })
}

/// Starts drawing `player`'s pictures and points its video at the renderer,
/// or `None` when no renderer could be made; the run then plays on with no
/// picture.
fn show_pictures<'p>(run: &Run<'_>, player: &'p Player) -> Option<render::Renderer<'p>> {
    let job = render::Job {
        generation: run.generation,
        shared: Arc::clone(run.shared),
        sink: Arc::clone(run.sink),
    };
    let renderer = render::Renderer::start(player, job).ok()?;
    // the renderer has to stand before the video output that draws into it
    player.set_option("vo", "libmpv").ok()?;
    Some(renderer)
}

/// Carries out one order on `player`. `held` is whether the last hold
/// paused it.
fn obey(player: &Player, order: Order, held: &mut bool) {
    match order {
        Order::Key(cmd) => {
            if let Some(args) = command_args(cmd) {
                let args: Vec<&[u8]> = args.iter().map(String::as_bytes).collect();
                let _ = player.command(&args);
            }
        }
        Order::Hold(reply) => {
            let playing = player.flag("pause").is_ok_and(|paused| !paused);
            *held |= playing && player.command(&[b"set", b"pause", b"yes"]).is_ok();
            let _ = reply.send(*held);
        }
        Order::Release => {
            if std::mem::take(held) {
                let _ = player.command(&[b"set", b"pause", b"no"]);
            }
        }
    }
}

/// A player set up for the tile and playing `paths`, trying the sound
/// outputs `audio` names where it names any.
fn open(
    lib: &'static Lib,
    paths: &[PathBuf],
    options: PaneOptions,
    audio: Option<&str>,
) -> Result<Player, String> {
    let player = Player::create(lib)?;
    // mpv reads its config folder while it initializes: `mpv.conf`,
    // `input.conf` and every script there, `MPV_HOME` and the XDG folder
    // included. The tile reads none of them
    player.set_option("config", "no")?;
    let audio = audio.map(|outputs| ("ao", outputs));
    let forced = || {
        FORCED
            .iter()
            .copied()
            .chain(CONTAINED.iter().copied())
            .chain(audio)
            .chain(options.extra.iter().copied())
    };
    for (name, value) in forced() {
        player.set_option(name, value)?;
    }
    player.initialize()?;
    // a client option the init sequence revises is set back, and a
    // terminal still on past the reset ends the run here, before anything
    // plays
    for (name, value) in forced() {
        let _ = player.set_option(name, value);
    }
    for name in ["terminal", "input-terminal"] {
        if player.flag(name)? {
            return Err(format!(
                "the player has {name}=yes, and the tile's player may not use the terminal"
            ));
        }
    }
    for &(id, name, format) in OBSERVED {
        player.observe(id, name, format)?;
    }
    for (index, path) in paths.iter().enumerate() {
        let how: &[u8] = if index == 0 { b"replace" } else { b"append" };
        player.command(&[b"loadfile", &path_bytes(path), how])?;
    }
    Ok(player)
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

/// The status a run reports, and the pace it reports it at.
struct Report {
    now: MediaStatus,
    heard: bool,
    /// Whether the run was told to use the null sound output, which then
    /// says nothing about a missing device.
    null_asked: bool,
    sent: Option<(MediaStatus, Instant)>,
    /// When a status the sink did not take is offered again.
    retry: Option<Instant>,
}

impl Report {
    fn new(count: usize, null_asked: bool) -> Self {
        let mut now = MediaStatus::default();
        now.count = count;
        Self {
            now,
            heard: false,
            null_asked,
            sent: None,
            retry: None,
        }
    }

    /// Folds one property's new value in.
    fn take(&mut self, id: u64, value: Value) {
        self.heard = true;
        let now = &mut self.now;
        match (id, value) {
            (PAUSE, Value::Flag(paused)) => now.paused = paused,
            (TIME_POS, Value::Double(seconds)) => now.position_ms = millis(seconds),
            (TIME_POS, _) => now.position_ms = 0,
            (DURATION, Value::Double(seconds)) => now.duration_ms = Some(millis(seconds)),
            (DURATION, _) => now.duration_ms = None,
            (VOLUME, Value::Double(volume)) => now.volume = volume.max(0.0).round() as u32,
            (MUTE, Value::Flag(muted)) => now.muted = muted,
            (PLAYLIST_POS, Value::Int(index)) => {
                now.index = usize::try_from(index).unwrap_or(now.index);
            }
            (PLAYLIST_COUNT, Value::Int(count)) => {
                now.count = usize::try_from(count).unwrap_or(now.count);
            }
            (TITLE, Value::Text(title)) => now.title = title,
            (TITLE, _) => now.title.clear(),
            (VIDEO, value) => now.video = matches!(value, Value::Int(_)),
            // the output the first file with sound opened: `null` where no
            // device could be opened and mpv fell back to it
            (AUDIO_OUTPUT, value) => {
                now.silent = !self.null_asked && matches!(&value, Value::Text(ao) if ao == "null");
            }
            _ => {}
        }
    }

    /// The status to send at `at`, if any: a change other than the position
    /// at once, a moved position once [`STATUS_PACE`] has passed since the
    /// last one sent, and a status the sink did not take once its retry is
    /// due. [`delivered`](Self::delivered) says how the send went.
    fn ready(&mut self, at: Instant) -> Option<MediaStatus> {
        if !self.heard || self.due(at).is_some() {
            return None;
        }
        if self
            .sent
            .as_ref()
            .is_some_and(|(sent, _)| *sent == self.now)
        {
            self.retry = None;
            return None;
        }
        Some(self.now.clone())
    }

    /// Notes how the status [`ready`](Self::ready) gave at `at` went: taken,
    /// or left for a retry [`STATUS_PACE`] later, since a paused player
    /// sends nothing that would replace it.
    fn delivered(&mut self, taken: bool, at: Instant) {
        if taken {
            self.sent = Some((self.now.clone(), at));
            self.retry = None;
        } else {
            self.retry = Some(at + STATUS_PACE);
        }
    }

    /// How long until a status waiting to be sent is due, or `None` when
    /// nothing is waiting.
    fn due(&self, at: Instant) -> Option<Duration> {
        let left = |until: Instant| {
            Some(until.saturating_duration_since(at)).filter(|left| !left.is_zero())
        };
        if let Some(retry) = self.retry {
            return left(retry);
        }
        let (sent, when) = self.sent.as_ref()?;
        let mut moved = sent.clone();
        moved.position_ms = self.now.position_ms;
        let only_moved = *sent != self.now && moved == self.now;
        if only_moved {
            left(*when + STATUS_PACE)
        } else {
            None
        }
    }
}

fn millis(seconds: f64) -> u64 {
    (seconds.max(0.0) * 1000.0).round() as u64
}

#[cfg(test)]
#[path = "pane/tests.rs"]
mod tests;
