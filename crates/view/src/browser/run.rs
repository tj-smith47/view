//! One run of the browser tile's browser: a Chromium child driven over the
//! `--remote-debugging-pipe` pair on its descriptors 3 and 4, from its start
//! until the tile closes or the browser ends.
//!
//! A run has four threads of its own. The run's thread spawns the child,
//! waits for it to end or for the tile to close, and ends it; the reader
//! reads its messages and answers its events; the writer sends commands down
//! the pipe in the order they were queued; the deliverer decodes each frame
//! and offers frames and page changes to the loop, latest first, and acks a
//! frame once the loop took it or it was dropped, so the browser draws the
//! next frame only when the tile has room for it. The loop thread only
//! queues: every call is a channel send and a short lock.

use std::collections::HashMap;
#[cfg(test)]
use std::collections::VecDeque;
use std::fs::File;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use view_core::msg::{BrowserCall, BrowserScroll, Msg};
use view_core::native::browser_view::{admit_url, PageRect};
use view_native::browser::detect::Confinement;

use super::cdp::{self, Command as CdpCommand};
use super::input::{self, MouseButton, MouseKind};

#[path = "run/deliver.rs"]
mod deliver;
#[path = "run/profile.rs"]
mod profile;
#[path = "run/read.rs"]
mod read;
#[path = "run/writes.rs"]
mod writes;

#[cfg(test)]
#[path = "run/tests.rs"]
mod tests;

/// Where a run's messages go. It answers whether the message was taken:
/// `false` when the loop's channel was full.
pub(crate) type Sink = Box<dyn Fn(Msg) -> bool + Send + Sync>;

/// What a run finds before it starts its browser, on its own thread, or the
/// notice it ends with instead.
pub(crate) type Find = Box<dyn FnOnce() -> Result<Launch, String> + Send>;

/// The browser a run starts and where its profile lives.
#[derive(Debug, Clone)]
pub(crate) struct Launch {
    /// The program to run.
    pub(crate) binary: PathBuf,
    /// The packaging that confines it, named when its pipe closes early.
    pub(crate) confinement: Option<Confinement>,
    /// View's browser folder in the state home: `<state>/view/browser`.
    pub(crate) root: PathBuf,
    /// Whether the profile is kept: `<root>/profile`, else a new
    /// `<root>/run-<random>` removed when the run ends.
    pub(crate) persistent: bool,
}

/// The JPEG quality screencast frames are asked for.
const QUALITY: u8 = 70;

/// How far one line of a scroll moves the page, in CSS pixels.
const LINE_PX: f64 = 40.0;

/// A wheel turn far enough to reach either end of any page.
const PAGE_END_PX: f64 = 1.0e7;

/// How often a message the loop's channel had no room for is offered again.
const RETRY: Duration = Duration::from_millis(10);

/// How long a closing tile's browser has to save its profile and exit after
/// `Browser.close` before its process group is ended, where its profile is
/// kept.
const CLOSE_BOUND: Duration = Duration::from_millis(1500);

/// How long quitting waits for the browsers still ending where none keeps
/// its profile: each is ended at once, and only reaped and its profile
/// removed in this time.
const EPHEMERAL_QUIT_BOUND: Duration = Duration::from_millis(500);

/// How long quitting waits for the browsers still ending, by whether their
/// profile is kept: a kept profile's browser is given its close bound to
/// save it, and the time to be reaped after.
pub(crate) fn quit_bound(persistent: bool) -> Duration {
    if persistent {
        CLOSE_BOUND + EPHEMERAL_QUIT_BOUND
    } else {
        EPHEMERAL_QUIT_BOUND
    }
}

/// The tile's size: the CSS pixels the page is laid out at, the largest
/// frame the tile shows, and the cells the page stands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Geometry {
    /// The page's width and height in CSS pixels, which input and hint
    /// rectangles are counted in.
    pub(crate) page: (u32, u32),
    /// The largest frame the tile shows, width and height in the pixels it
    /// draws: the screencast's limits.
    pub(crate) frame: (u32, u32),
    /// The cells the page stands in, columns then rows.
    pub(crate) cells: (u16, u16),
}

impl Geometry {
    /// Where `cell` lands on the page: the cell itself, held inside the
    /// page, and the page pixels one cell covers. `None` for a tile with
    /// no pixels or no cells.
    fn pointer(self, cell: (u16, u16)) -> Option<((u16, u16), (f64, f64))> {
        let (px, cells) = (self.page, self.cells);
        if px.0 == 0 || px.1 == 0 || cells.0 == 0 || cells.1 == 0 {
            return None;
        }
        let per = |px: u32, cells: u16| f64::from(px) / f64::from(cells);
        Some((
            (cell.0.min(cells.0 - 1), cell.1.min(cells.1 - 1)),
            (per(px.0, cells.0), per(px.1, cells.1)),
        ))
    }

    /// The middle cell, where a key's scroll turns the wheel.
    fn middle(self) -> (u16, u16) {
        (self.cells.0 / 2, self.cells.1 / 2)
    }

    /// The page's pixels as the browser is told them, at least one each
    /// way.
    fn page_size(self) -> (u32, u32) {
        (self.page.0.max(1), self.page.1.max(1))
    }

    /// The frame limits as the browser is told them, at least one each way.
    fn frame_size(self) -> (u32, u32) {
        (self.frame.0.max(1), self.frame.1.max(1))
    }
}

/// The name of the isolated world the hint script runs in.
const HINT_WORLD: &str = "view-hints";

/// A reply the reader waits for.
#[derive(Debug, Clone, Copy)]
enum Pending {
    Discover,
    CreateTarget,
    Attach,
    /// The page's events turned on, which the first navigation waits for.
    Enable,
    /// The navigation to the tile's page, on this try.
    Navigate(u8),
    History(i8),
    /// The title of the entry the page shows.
    Title,
    /// The isolated world made for hint request `request`.
    World(u64),
    /// The hint script's answer for hint request `request`.
    Hints(u64),
    /// Where a chosen hint's element stands now.
    Locate,
}

/// What wakes the run's thread while its browser runs.
enum Wake {
    /// The tile closed.
    Stop,
    /// The reader is done, for the reason given.
    Read(Ended),
}

/// How the reading ended.
enum Ended {
    /// The pipe closed; `answered` once the browser had replied.
    Closed { answered: bool },
    /// Something the reason says.
    Said(String),
}

/// What every thread of a run shares.
struct Shared {
    generation: u64,
    sink: Sink,
    stopped: Mutex<bool>,
    stopping: Condvar,
    wake: mpsc::Sender<Wake>,
    writes: writes::Writes,
    next_id: AtomicU64,
    /// The id of the latest command that navigates the page.
    last_navigate: AtomicU64,
    session: Mutex<Option<String>>,
    /// The address the first navigation goes to, while it waits for the
    /// page's events to turn on.
    first: Mutex<Option<String>>,
    pending: Mutex<HashMap<u64, Pending>>,
    geometry: Mutex<Geometry>,
    /// The page's main frame, which the hint script's world is made in.
    main_frame: Mutex<Option<String>>,
    /// The hint request whose labelled elements the page holds, and the
    /// isolated world they are held in, until hint mode ends or the frame
    /// navigates.
    hint_world: Mutex<Option<(u64, i64)>>,
    /// Whether pages are asked for a dark look, a light one, or nothing.
    dark: Mutex<Option<bool>>,
    /// The most frames a second the deliverer offers, or `None` for as many
    /// as the browser draws.
    fps: Mutex<Option<u32>>,
    outbox: Mutex<deliver::Outbox>,
    offered: Condvar,
    /// The run's messages with the browser, each with how many times it
    /// came in a row, for a failed case to print.
    #[cfg(test)]
    trace: Mutex<VecDeque<(String, u32)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn stopped(&self) -> bool {
        *lock(&self.stopped)
    }

    /// Notes one message with the browser: a method's name, or a reply's
    /// id and outcome. Only the latest are kept, and nothing a page wrote.
    #[cfg(test)]
    fn note(&self, line: impl FnOnce() -> String) {
        const KEPT: usize = 64;
        let line = line();
        let mut trace = lock(&self.trace);
        match trace.back_mut() {
            Some((last, times)) if *last == line => *times += 1,
            _ => {
                trace.push_back((line, 1));
                if trace.len() > KEPT {
                    trace.pop_front();
                }
            }
        }
    }

    #[cfg(not(test))]
    fn note(&self, _line: impl FnOnce() -> String) {}

    /// Hands `msg` to the loop unless the run was stopped, answering
    /// whether it is done with: taken, or no longer wanted.
    fn send(&self, msg: Msg) -> bool {
        let stopped = lock(&self.stopped);
        *stopped || (self.sink)(msg)
    }

    /// Offers `msg` until the loop takes it or the run is stopped.
    fn send_until_taken(&self, msg: &Msg) {
        let mut stopped = lock(&self.stopped);
        while !*stopped && !(self.sink)(msg.clone()) {
            stopped = self
                .stopping
                .wait_timeout(stopped, RETRY)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Queues `command` for the writer, aimed at the page when `page`.
    /// Answers the id it was sent with, `None` when the page is not
    /// attached yet or the writer is gone.
    fn queue(&self, command: &CdpCommand, page: bool) -> Option<u64> {
        self.queue_as(command, page, false)
    }

    /// [`Shared::queue`], where a `replaceable` command replaces one still
    /// waiting at the back of the queue that was also `replaceable`.
    fn queue_as(&self, command: &CdpCommand, page: bool, replaceable: bool) -> Option<u64> {
        let session = if page {
            Some(lock(&self.session).clone()?)
        } else {
            None
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let method = command.method;
        // stored before the write, so a reply never arrives ahead of it
        if matches!(
            method,
            "Page.navigate" | "Page.navigateToHistoryEntry" | "Page.reload"
        ) {
            self.last_navigate.store(id, Ordering::SeqCst);
        }
        let bytes = command.encode(id, session.as_deref());
        let queued = self.writes.push(bytes, replaceable);
        // a frame's ack is sent for every frame, and noting those would
        // push out the messages a failed case needs
        if queued && method != "Page.screencastFrameAck" {
            self.note(|| format!("> {id} {method}"));
        }
        queued.then_some(id)
    }

    /// Queues `command` and remembers that its reply is `pending`,
    /// answering whether it was queued.
    fn queue_pending(&self, command: &CdpCommand, page: bool, pending: Pending) -> bool {
        let mut waiting = lock(&self.pending);
        let Some(id) = self.queue(command, page) else {
            return false;
        };
        waiting.insert(id, pending);
        true
    }

    /// Navigates the page to `url`, or makes `url` the address the first
    /// navigation goes to while that one still waits. The lock is held
    /// while queueing, so this one goes out after the first.
    fn navigate_page(&self, url: &str) {
        let mut first = lock(&self.first);
        match first.as_mut() {
            Some(first) => url.clone_into(first),
            None => {
                let _ = self.queue(&cdp::navigate(url), true);
            }
        }
    }

    /// Asks the page for the elements hint request `request` labels: an
    /// isolated world in its main frame first, which the script runs in.
    /// What an earlier request still waits on is let go first, so presses
    /// the page never answers leave one request waiting at most. A page
    /// with no main frame yet, or not attached, could not be looked at.
    fn ask_hints(&self, request: u64) {
        self.end_hints();
        let frame = lock(&self.main_frame).clone();
        let asked = frame.is_some_and(|frame| {
            self.queue_pending(
                &cdp::create_isolated_world(&frame, HINT_WORLD),
                true,
                Pending::World(request),
            )
        });
        if !asked {
            deliver::post_hints(self, request, None);
        }
    }

    /// Lets go of every hint request: the replies still awaited for one are
    /// read past, and the isolated world its elements are held in is
    /// forgotten. A click already asked for is still answered.
    fn end_hints(&self) {
        lock(&self.pending)
            .retain(|_, pending| !matches!(pending, Pending::World(_) | Pending::Hints(_)));
        *lock(&self.hint_world) = None;
    }

    /// Clicks the element at place `element` of hint request `request`'s
    /// answer where it stands now, which the page is asked first, in the
    /// world that holds it. With no such world, the element is gone.
    fn click_hint(&self, request: u64, element: usize) {
        let world = lock(&self.hint_world).take();
        let asked = world
            .filter(|&(held, _)| held == request)
            .is_some_and(|(_, context)| {
                self.queue_pending(
                    &cdp::evaluate_in(context, &cdp::locate(element)),
                    true,
                    Pending::Locate,
                )
            });
        if !asked {
            deliver::post_gone(self);
        }
    }
}

/// One run of the browser. Dropping it stops the run without waiting.
pub(crate) struct Run {
    generation: u64,
    shared: Arc<Shared>,
    done: mpsc::Receiver<()>,
}

/// Starts run `generation` on `url` at `geometry`, asking pages for a dark
/// or light look when `dark` says which and offering at most `fps` frames a
/// second where it is set: a thread of its own runs `find`,
/// starts the browser it names and reads it. The run sends
/// [`Msg::BrowserPage`] as the page changes,
/// [`Msg::BrowserFrame`] for each frame, and one [`Msg::BrowserEnded`] when
/// it ends by itself. Once [`Run::stop`] returns it sends nothing more.
///
/// # Errors
///
/// The host refused the run's thread.
pub(crate) fn start(
    generation: u64,
    url: String,
    geometry: Geometry,
    dark: Option<bool>,
    fps: Option<u32>,
    find: Find,
    sink: Sink,
) -> std::io::Result<Run> {
    let (wake, woken) = mpsc::channel();
    let shared = Arc::new(Shared {
        generation,
        sink,
        stopped: Mutex::new(false),
        stopping: Condvar::new(),
        wake,
        writes: writes::Writes::default(),
        next_id: AtomicU64::new(1),
        last_navigate: AtomicU64::new(0),
        session: Mutex::new(None),
        first: Mutex::new(Some(url.clone())),
        pending: Mutex::new(HashMap::new()),
        geometry: Mutex::new(geometry),
        main_frame: Mutex::new(None),
        hint_world: Mutex::new(None),
        dark: Mutex::new(dark),
        fps: Mutex::new(fps),
        outbox: Mutex::new(deliver::Outbox::default()),
        offered: Condvar::new(),
        #[cfg(test)]
        trace: Mutex::default(),
    });
    let (finished, done) = mpsc::channel::<()>();
    let worker = Arc::clone(&shared);
    view_proc::spawn_thread("view-browser", move || {
        let reason = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drive(&worker, url, find, &woken)
        }))
        .unwrap_or_else(|_| Some("The browser tile stopped unexpectedly.".to_owned()));
        deliver::close(&worker);
        if let Some(reason) = reason {
            worker.send_until_taken(&Msg::BrowserEnded { generation, reason });
        }
        drop(finished);
    })?;
    Ok(Run {
        generation,
        shared,
        done,
    })
}

impl Run {
    /// Carries out one of the tile's calls for this run. A call for another
    /// generation, or one for a page not attached yet, is dropped, apart
    /// from a navigation, which the first navigation goes to.
    pub(crate) fn call(&self, call: BrowserCall) {
        let shared = &self.shared;
        let page = |command: CdpCommand| {
            let _ = shared.queue(&command, true);
        };
        match call {
            BrowserCall::Stop { generation } if generation == self.generation => self.stop(),
            BrowserCall::Navigate { generation, url } if generation == self.generation => {
                // the tile admits every address it sends; a refused one is
                // dropped here as well, whatever sent it
                if let Ok(url) = admit_url(&url) {
                    shared.navigate_page(&url);
                }
            }
            BrowserCall::Key {
                generation,
                notation,
            } if generation == self.generation => {
                for command in input::key_events(&notation).commands {
                    page(command);
                }
            }
            BrowserCall::Text { generation, text } if generation == self.generation => {
                page(cdp::insert_text(&text));
            }
            BrowserCall::Mouse {
                generation,
                cell,
                button,
                action,
            } if generation == self.generation => {
                if let Some((command, moved)) =
                    mouse(*lock(&shared.geometry), cell, &button, &action)
                {
                    let _ = shared.queue_as(&command, true, moved);
                }
            }
            BrowserCall::Scroll {
                generation,
                by,
                cell,
            } if generation == self.generation => {
                if let Some(command) = scroll(*lock(&shared.geometry), by, cell) {
                    page(command);
                }
            }
            BrowserCall::History { generation, delta } if generation == self.generation => {
                shared.queue_pending(
                    &cdp::get_navigation_history(),
                    true,
                    Pending::History(delta),
                );
            }
            BrowserCall::Reload { generation } if generation == self.generation => {
                page(cdp::reload());
            }
            BrowserCall::Hints {
                generation,
                request,
            } if generation == self.generation => shared.ask_hints(request),
            BrowserCall::Click {
                generation,
                request,
                element,
            } if generation == self.generation => shared.click_hint(request, element),
            BrowserCall::HintsEnded { generation } if generation == self.generation => {
                shared.end_hints();
            }
            BrowserCall::Scheme { generation, dark } if generation == self.generation => {
                // kept for an attach still to come, which asks with it
                *lock(&shared.dark) = Some(dark);
                page(cdp::emulate_color_scheme(dark));
            }
            BrowserCall::Resize {
                generation,
                page: page_px,
                frame,
                cells,
                fps,
            } if generation == self.generation => {
                *lock(&shared.fps) = fps;
                let geometry = Geometry {
                    page: page_px,
                    frame,
                    cells,
                };
                // a new rate alone lays nothing out again
                if std::mem::replace(&mut *lock(&shared.geometry), geometry) != geometry {
                    for command in size_commands(geometry) {
                        page(command);
                    }
                }
                deliver::retuned(shared);
            }
            _ => {}
        }
    }

    /// Stops the run without waiting for its browser to go: the run's own
    /// thread ends the browser, after asking it to close and waiting up to
    /// [`CLOSE_BOUND`] where its profile is kept, and the run sends nothing
    /// more.
    pub(crate) fn stop(&self) {
        let shared = &self.shared;
        *lock(&shared.stopped) = true;
        shared.stopping.notify_all();
        {
            // taken so the deliverer is either before its look at the flag
            // or asleep on the condvar when it is told
            let _outbox = lock(&shared.outbox);
            shared.offered.notify_all();
        }
        let _ = shared.wake.send(Wake::Stop);
    }

    /// How many replies the run waits for that a hint request asked for.
    // read by `tests/browser_pipe.rs`, which compiles this file against a
    // fake browser; the binary's own tests start no browser to ask
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn hint_waits(&self) -> usize {
        lock(&self.shared.pending)
            .values()
            .filter(|pending| matches!(pending, Pending::World(_) | Pending::Hints(_)))
            .count()
    }

    /// The run's latest messages with the browser, oldest first.
    // the binary's own tests start no browser, so nothing there reads it
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn trace(&self) -> Vec<String> {
        lock(&self.shared.trace)
            .iter()
            .map(|(line, times)| match times {
                1 => line.clone(),
                _ => format!("{line} x{times}"),
            })
            .collect()
    }

    /// The generation this run draws for.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the run is over, its browser reaped and an ephemeral profile
    /// removed, waiting up to `bound` for it.
    pub(crate) fn wait_done(&self, bound: Duration) -> bool {
        matches!(
            self.done.recv_timeout(bound),
            Err(mpsc::RecvTimeoutError::Disconnected)
        )
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The commands that lay the page out at `geometry`'s page size and limit
/// its frames to the frame size, which the browser scales each frame down
/// to fit.
fn size_commands(geometry: Geometry) -> [CdpCommand; 2] {
    let (width, height) = geometry.page_size();
    let (max_width, max_height) = geometry.frame_size();
    [
        cdp::set_device_metrics(width, height, 1.0),
        cdp::start_screencast(max_width, max_height, QUALITY),
    ]
}

/// `Input.dispatchMouseEvent` for nvim's `button` doing `action` over
/// `cell`, and whether it is a move. `None` for a button the page has no
/// event for, or a tile with no size.
fn mouse(
    geometry: Geometry,
    cell: (u16, u16),
    button: &str,
    action: &str,
) -> Option<(CdpCommand, bool)> {
    let button = match button {
        "left" => MouseButton::Left,
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        "move" => MouseButton::None,
        _ => return None,
    };
    let (kind, held) = match action {
        _ if button == MouseButton::None => (MouseKind::Moved, 0),
        "press" => (MouseKind::Pressed, button.bit()),
        "drag" => (MouseKind::Moved, button.bit()),
        "release" => (MouseKind::Released, 0),
        _ => return None,
    };
    let (cell, cell_px) = geometry.pointer(cell)?;
    let command = input::mouse_at(cell, cell_px, 1.0, button, kind, held, 1);
    Some((command, kind == MouseKind::Moved))
}

/// A left click at the centre of `rect`: the pointer moved there, then the
/// button pressed and released. The page is drawn at one device pixel to a
/// CSS pixel, so a page pixel is a CSS one.
fn click(rect: PageRect) -> [CdpCommand; 3] {
    let point = rect.centre();
    let left = MouseButton::Left;
    [
        input::mouse_at_point(point, MouseButton::None, MouseKind::Moved, 0, 0),
        input::mouse_at_point(point, left, MouseKind::Pressed, left.bit(), 1),
        input::mouse_at_point(point, left, MouseKind::Released, 0, 1),
    ]
}

/// The wheel turn `by` asks for, over `cell` or the page's middle. `None`
/// for a tile with no size.
fn scroll(geometry: Geometry, by: BrowserScroll, cell: Option<(u16, u16)>) -> Option<CdpCommand> {
    let half_page = f64::from(geometry.page_size().1) / 2.0;
    let delta = match by {
        BrowserScroll::Lines(n) => (0.0, f64::from(n) * LINE_PX),
        BrowserScroll::HalfPages(n) => (0.0, f64::from(n) * half_page),
        BrowserScroll::Top => (0.0, -PAGE_END_PX),
        BrowserScroll::Bottom => (0.0, PAGE_END_PX),
        BrowserScroll::Columns(n) => (f64::from(n) * LINE_PX, 0.0),
        _ => (0.0, 0.0),
    };
    let (cell, cell_px) = geometry.pointer(cell.unwrap_or_else(|| geometry.middle()))?;
    Some(input::wheel_at(cell, cell_px, 1.0, delta))
}

/// The run's body on its own thread: finds and starts the browser, waits
/// for it to end or the run to be stopped, then ends it, reaps it and
/// removes an ephemeral profile. Answers the reason a person reads, `None`
/// for a stop.
fn drive(
    shared: &Arc<Shared>,
    url: String,
    find: Find,
    woken: &mpsc::Receiver<Wake>,
) -> Option<String> {
    let launch = match find() {
        Ok(launch) => launch,
        Err(reason) => return Some(reason),
    };
    if shared.stopped() {
        return None;
    }
    profile::sweep(&launch.root);
    // a stop is the one wake that comes before the browser is started
    let mut wait = |pause: Duration| {
        matches!(
            woken.recv_timeout(pause),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    };
    let reason = match profile::Profile::make(&launch.root, launch.persistent, &mut wait) {
        Ok(profile) => {
            let reason = run_child(shared, &launch, profile.dir(), url, woken);
            profile.finish();
            reason
        }
        Err(reason) => Some(reason),
    };
    if shared.stopped() {
        None
    } else {
        reason
    }
}

/// A pipe whose two ends close on exec.
#[cfg(not(target_vendor = "apple"))]
fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    Ok(rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?)
}

// macOS has no pipe2, so the flag is set on each end after the pipe is
// made. A fork in that gap execs with both ends open in a child that never
// reads them, which holds the browser's pipe open past its exit.
#[cfg(target_vendor = "apple")]
fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = rustix::pipe::pipe()?;
    for end in [&read, &write] {
        let mut flags = rustix::io::fcntl_getfd(end)?;
        flags.insert(rustix::io::FdFlags::CLOEXEC);
        rustix::io::fcntl_setfd(end, flags)?;
    }
    Ok((read, write))
}

/// A copy of `fd` numbered 5 or more, closing on exec, so the child's
/// `dup2` onto 3 and 4 never lands on the other end it still has to copy.
fn above_four(fd: &OwnedFd) -> std::io::Result<OwnedFd> {
    Ok(rustix::io::fcntl_dupfd_cloexec(fd, 5)?)
}

/// Starts the browser and waits for it to end or the run to be stopped.
/// Answers the reason it ended with, `None` for a stop.
fn run_child(
    shared: &Arc<Shared>,
    launch: &Launch,
    profile: &Path,
    url: String,
    woken: &mpsc::Receiver<Wake>,
) -> Option<String> {
    let (width, height) = lock(&shared.geometry).page_size();
    let (to_child, ours_write, ours_read, from_child) = match pipes() {
        Ok(ends) => ends,
        Err(err) => return Some(format!("The browser's pipes could not be made: {err}.")),
    };
    let mut command = Command::new(&launch.binary);
    command
        .arg("--headless=new")
        .arg("--remote-debugging-pipe")
        .arg(profile::user_data_dir(profile))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--deny-permission-prompts")
        .arg(format!("--window-size={width},{height}"))
        .arg("about:blank")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    inherit_pipes(&mut command, &to_child, &from_child);
    let spawned = view_proc::spawn_tied_to_this_process(command);
    drop((to_child, from_child));
    let mut child = match spawned {
        Ok(child) => child,
        Err(err) => {
            return Some(format!(
                "The browser at {} could not be started: {err}.",
                launch.binary.display()
            ))
        }
    };
    if shared.stopped() {
        // stopped while it was being started, before it read anything
        end_group(&mut child);
        let _ = view_proc::wait(&mut child);
        return None;
    }
    shared.writes.open();
    let threads = writes::spawn_writer(shared, File::from(ours_write))
        .and_then(|()| deliver::spawn(shared))
        .and_then(|()| read::spawn(shared, File::from(ours_read), url));
    let ended = match threads {
        Ok(()) => wait_for_end(shared, woken, launch.persistent),
        Err(err) => Some(Ended::Said(format!(
            "The browser could not start a thread: {err}."
        ))),
    };
    shared.writes.close();
    end_group(&mut child);
    let status = view_proc::wait(&mut child).ok();
    Some(match ended? {
        Ended::Said(reason) => reason,
        Ended::Closed { answered: true } => match status.and_then(|s| s.code()) {
            Some(code) => format!("The browser stopped (exit code {code})."),
            None => "The browser stopped.".to_owned(),
        },
        Ended::Closed { answered: false } => early_close(launch),
    })
}

/// Waits for the reader to finish, answering how it ended, or `None` once
/// the run is stopped. A stop of a `persistent` profile's browser asks it
/// to close, so it saves the profile, and waits up to [`CLOSE_BOUND`] for
/// it to close its pipe; a reader still waiting on a pipe some other
/// process holds open is left to it. Any other profile is removed once the
/// browser is ended, so its browser is ended at once.
fn wait_for_end(shared: &Shared, woken: &mpsc::Receiver<Wake>, persistent: bool) -> Option<Ended> {
    if let Ok(Wake::Read(ended)) = woken.recv() {
        return Some(ended);
    }
    if !persistent {
        return None;
    }
    let _ = shared.queue(&cdp::browser_close(), false);
    let deadline = Instant::now() + CLOSE_BOUND;
    while let Ok(wake) = woken.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if matches!(wake, Wake::Read(_)) {
            break;
        }
    }
    None
}

/// The browser's two pipes: (the child's read end, view's write end, view's
/// read end, the child's write end), the child's ends numbered above 4.
fn pipes() -> std::io::Result<(OwnedFd, OwnedFd, OwnedFd, OwnedFd)> {
    let (to_child, ours_write) = pipe()?;
    let (ours_read, from_child) = pipe()?;
    Ok((
        above_four(&to_child)?,
        ours_write,
        ours_read,
        above_four(&from_child)?,
    ))
}

/// Has the child take `to_child` as its descriptor 3 and `from_child` as 4.
fn inherit_pipes(command: &mut Command, to_child: &OwnedFd, from_child: &OwnedFd) {
    let (read, write) = (to_child.as_raw_fd(), from_child.as_raw_fd());
    // SAFETY: the closure runs in the forked child before exec and calls
    // only `dup2`, which is async-signal-safe and touches no allocator or
    // lock. Both sources are numbered 5 or more (`above_four`) and stay
    // open in the parent until the spawn returns, so neither copy lands on
    // the other and each is a live descriptor. `dup2` onto a different
    // number leaves the copy without close-on-exec, so 3 and 4 alone of
    // view's pipes reach the browser.
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(move || {
            for (from, to) in [(read, 3), (write, 4)] {
                if libc::dup2(from, to) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// Ends the browser and every helper process it started in its group. The
/// child is still unreaped here, which keeps its group id from being handed
/// to another process.
fn end_group(child: &mut Child) {
    let pid = rustix::process::Pid::from_child(child);
    let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    let _ = child.kill();
}

/// Why the browser's pipe closed before it answered anything.
fn early_close(launch: &Launch) -> String {
    match launch.confinement {
        Some(kind) => format!(
            "The browser at {} closed its debugging pipe before answering. It is a {} \
             package, whose confinement can keep the pipe from reaching it. Set [browser] binary \
             to a Chromium installed outside {}.",
            launch.binary.display(),
            kind.word(),
            kind.word(),
        ),
        None => format!(
            "The browser at {} closed its debugging pipe before answering. Set [browser] \
             binary to a current Chromium-family browser.",
            launch.binary.display()
        ),
    }
}
