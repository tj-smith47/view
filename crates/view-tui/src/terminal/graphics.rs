//! The pictures a terminal that speaks the kitty graphics protocol holds for
//! the placeholder cells on its screen: each one sent once, placed at the
//! cells it covers, and deleted once no cell shows it any more. A live
//! picture's frames replace one another under its one id (see [`live`]).
//!
//! Every command carries `q=2`, so the terminal answers none of them and no
//! frame waits on a reply.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;
use view_core::model::{DecodedImage, TermCaps};

use crate::paint::image::{placement_id, Shown};

mod ask;
mod live;
mod passthrough;
use passthrough::Passthrough;

/// The most base64 bytes one transmission command carries, the protocol's
/// own limit.
const CHUNK: usize = 4096;

/// How long after the frame that gives the terminal its first picture has
/// been written it is asked to draw again, once at each offset. kitty 0.45
/// chooses whether a render draws pictures from the pictures its previous
/// render placed, before it reads the cells that place them
/// (`prepare_to_render_os_window` in kitty/child-monitor.c), so the render
/// that first meets placeholder cells draws none of them and asks for no
/// render after it. The write returning says only that kitty has the bytes:
/// a kitty busy for longer than the first offset reads the frame and that
/// nudge in one pass and renders once, before it counts the picture, so the
/// later offsets are what reach a render after that one.
const SETTLE: [Duration; 4] = [
    Duration::from_millis(50),
    Duration::from_millis(200),
    Duration::from_millis(650),
    Duration::from_millis(2000),
];

/// The empty write [`Transmitted::settle`] makes: an update bracket with
/// nothing in it, which kitty renders after and which changes no cell.
const NUDGE: &[u8] = b"\x1b[?2026h\x1b[?2026l";

/// One cell's size in pixels where the terminal reports none.
const ASSUMED_CELL: (u32, u32) = view_core::model::ASSUMED_CELL_PX;

/// The most pixels a scaled copy built inside the frame holds, a mebibyte of
/// RGBA. A larger one is built on a thread of its own and sent by the first
/// frame after it is done.
const INLINE_PIXELS: u64 = 256 * 1024;

/// How often the loop looks again for a scaled copy still being built.
const BUILD_POLL: Duration = Duration::from_millis(5);

/// What is logged when a scaled copy's thread panicked.
const SCALER_PANICKED: &str = "a picture's scaled copy panicked, and the picture was not sent";

/// A picture's pixels as they are sent: width, height and straight RGBA.
type Bitmap = (u32, u32, Arc<Vec<u8>>);

/// Starts a job on a thread of its own.
type Spawner = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// A scaled copy being built for a picture, with the cells it is for, the
/// copy once its thread has handed it over, and whether
/// [`Transmitted::ready`] has reported it.
#[derive(Debug)]
struct Build<T> {
    cells: (u16, u16),
    bitmap: mpsc::Receiver<T>,
    built: Option<T>,
    reported: bool,
}

/// A picture the terminal holds: the cells its copy was fitted to, the live
/// frame it shows and the picture that frame came from when it is one, the
/// areas of cells it is placed at, and whether a command for it went out
/// while view's window was hidden behind tmux, which may have dropped it.
#[derive(Debug)]
struct Held {
    cells: (u16, u16),
    seq: Option<u64>,
    frame: Option<Arc<DecodedImage>>,
    areas: Vec<Rect>,
    hidden: bool,
}

/// Where a [`Build`] stands.
enum Progress {
    Running,
    Built,
    Failed,
}

impl<T> Build<T> {
    /// A build for `cells` whose copy arrives on `bitmap`.
    fn new(cells: (u16, u16), bitmap: mpsc::Receiver<T>) -> Self {
        Self {
            cells,
            bitmap,
            built: None,
            reported: false,
        }
    }

    /// Takes the copy off its thread once it is there.
    fn progress(&mut self) -> Progress {
        if self.built.is_some() {
            return Progress::Built;
        }
        match self.bitmap.try_recv() {
            Ok(bitmap) => {
                self.built = Some(bitmap);
                Progress::Built
            }
            Err(mpsc::TryRecvError::Empty) => Progress::Running,
            Err(mpsc::TryRecvError::Disconnected) => Progress::Failed,
        }
    }
}

/// The pictures the terminal holds, by id, the scaled copies of still
/// pictures being built, the still pictures whose copy for their cells
/// could not be built, the live pictures' streams, and when the terminal is
/// next owed a render, whether each command goes through tmux, whether
/// view's window is hidden behind it, and the focus gains and held ids
/// last seen.
#[derive(Debug)]
pub(super) struct Transmitted {
    held: HashMap<u32, Held>,
    building: HashMap<u32, Build<Bitmap>>,
    failed: HashSet<(u32, (u16, u16))>,
    live: live::Streams,
    owed: bool,
    sent: bool,
    written_at: Option<Instant>,
    nudged: usize,
    failure: Option<String>,
    reported: bool,
    spawn: Spawner,
    passthrough: bool,
    hidden: bool,
    focus_gains: u64,
    /// The held ids [`HELD_DELETES`] was last written for, `None` for a
    /// copy that writes nothing there.
    published: Option<Vec<u32>>,
    /// The graphics queries still owed to the terminal behind tmux.
    ask: ask::Ask,
    /// Whether nothing is written to the terminal for now, see
    /// [`park`](Self::park).
    parked: bool,
}

/// The deletes for every picture the terminal holds, through the same
/// writer the pictures went through, for the teardown a drop, a panic or a
/// signal runs with no [`Transmitted`] in scope. A crashed view leaves
/// nothing in the terminal's memory once these are written.
static HELD_DELETES: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

/// Writes [`HELD_DELETES`] to `out` once. A teardown reached while the
/// lock is held elsewhere writes none.
///
/// # Errors
///
/// Returns the error `out` fails a write with.
pub(super) fn write_held_deletes<W: Write>(out: &mut W) -> std::io::Result<()> {
    let Ok(mut deletes) = HELD_DELETES.try_lock() else {
        return Ok(());
    };
    out.write_all(&std::mem::take(&mut *deletes))
}

impl Default for Transmitted {
    fn default() -> Self {
        Self {
            held: HashMap::new(),
            building: HashMap::new(),
            failed: HashSet::new(),
            live: live::Streams::default(),
            owed: false,
            sent: false,
            written_at: None,
            nudged: 0,
            failure: None,
            reported: false,
            spawn: spawn_scaler,
            passthrough: false,
            hidden: false,
            focus_gains: 0,
            published: None,
            ask: ask::Ask::default(),
            parked: false,
        }
    }
}

impl Transmitted {
    /// Writes what brings the terminal's pictures in line with `shown`, the
    /// pictures on screen this frame with the cells each covers: to `out`, a
    /// delete for every placement no longer shown (the picture itself once
    /// none of its areas is), the transmission of every still picture not
    /// held, or held for cells none of its areas has any more, whose pixels
    /// are ready, and a placement for every area not yet placed. A picture
    /// whose new copy is still being built stays placed with the copy the
    /// terminal holds.
    ///
    /// A live picture's newer frame and its placements go to `later`, which
    /// the caller writes after the frame's cells, so a frame answering a key
    /// carries no picture's bytes ahead of its cells. Its pixels are written
    /// to a file in `files` when the terminal reads files, and sent inline
    /// otherwise. Live frames are built on threads of their own (see
    /// [`live::Streams::poll`]).
    ///
    /// `cell_px` answers one cell's size in pixels when it is known, and is
    /// asked only when a picture is sent or a frame's build starts. A frame
    /// that sends a picture while the terminal held none owes the terminal a
    /// render once it has been written (see [`flushed`](Self::flushed)).
    ///
    /// # Errors
    ///
    /// Returns the error `out` or `later` fails a write with.
    pub(super) fn sync<W: Write>(
        &mut self,
        out: &mut W,
        later: &mut Vec<u8>,
        shown: &[Shown],
        files: Option<&Path>,
        cell_px: impl Fn() -> Option<(u32, u32)>,
    ) -> std::io::Result<()> {
        let out = &mut Passthrough::new(out, self.passthrough);
        let later = &mut Passthrough::new(later, self.passthrough);
        let shown_at = |id: u32, cells: Option<(u16, u16)>| {
            shown.iter().any(|s| {
                s.id == id && cells.is_none_or(|cells| (s.area.width, s.area.height) == cells)
            })
        };
        let held_none = self.held.is_empty();
        let mut deletes = Vec::new();
        self.held.retain(|&id, held| {
            if !shown_at(id, None) {
                deletes.push((id, None));
                return false;
            }
            held.areas.retain(|area| {
                let kept = shown.iter().any(|s| s.id == id && s.area == *area);
                if !kept {
                    deletes.push((id, Some(placement_id(*area))));
                }
                kept
            });
            true
        });
        for (id, placement) in deletes {
            delete(out, id, placement)?;
        }
        // a build no longer wanted runs to its end on its own thread and its
        // pixels are dropped there
        self.building
            .retain(|&id, build| shown_at(id, Some(build.cells)));
        self.failed.retain(|&(id, cells)| shown_at(id, Some(cells)));
        self.live.retain_shown(shown);
        let mut resent = Vec::new();
        for picture in shown {
            let cells = (picture.area.width, picture.area.height);
            match picture.seq {
                None => {
                    let fitted = self
                        .held
                        .get(&picture.id)
                        .is_some_and(|held| shown_at(picture.id, Some(held.cells)));
                    if !fitted {
                        if let Some((width, height, rgba)) = self.bitmap(picture, cells, &cell_px) {
                            transmit(out, picture.id, width, height, &rgba)?;
                            let held = Held {
                                cells,
                                seq: None,
                                frame: None,
                                areas: Vec::new(),
                                hidden: self.hidden,
                            };
                            self.held.insert(picture.id, held);
                            self.sent = true;
                        }
                    }
                }
                Some(seq) if !resent.contains(&picture.id) => {
                    if self.sync_live(later, picture, seq, files, &cell_px)? {
                        resent.push(picture.id);
                    }
                }
                Some(_) => {}
            }
            if let Some(held) = self.held.get_mut(&picture.id) {
                if !held.areas.contains(&picture.area) {
                    if resent.contains(&picture.id) {
                        place(later, picture.id, picture.area)?;
                    } else {
                        place(out, picture.id, picture.area)?;
                    }
                    held.areas.push(picture.area);
                    held.hidden |= self.hidden;
                }
            }
        }
        self.owed |= held_none && !self.held.is_empty();
        self.publish();
        Ok(())
    }

    /// A still picture's pixels as sent for `cells`, or `None` while a
    /// scaled copy is still being built on its own thread, or when that
    /// thread could not be started or panicked, which is remembered for as
    /// long as the picture stays shown at those cells. The frame never
    /// scales a copy larger than [`INLINE_PIXELS`] itself.
    fn bitmap(
        &mut self,
        picture: &Shown,
        cells: (u16, u16),
        cell_px: impl Fn() -> Option<(u32, u32)>,
    ) -> Option<Bitmap> {
        let (id, image) = (picture.id, &picture.image);
        if let Some(build) = self.building.get_mut(&id) {
            match build.progress() {
                Progress::Running => return None,
                Progress::Built => return self.building.remove(&id).and_then(|build| build.built),
                Progress::Failed => {
                    self.building.remove(&id);
                    self.failed.insert((id, cells));
                    self.fail(SCALER_PANICKED.to_owned());
                    return None;
                }
            }
        }
        if self.failed.contains(&(id, cells)) {
            return None;
        }
        let (width, height) = fitted(image, cells, cell_px().unwrap_or(ASSUMED_CELL));
        if (width, height) == (image.width, image.height) {
            return Some((width, height, Arc::clone(&image.rgba)));
        }
        let scale = move |image: &DecodedImage| {
            let rgba = crate::paint::image::resample(image, width, height);
            (width, height, Arc::new(rgba))
        };
        if u64::from(width) * u64::from(height) <= INLINE_PIXELS {
            return Some(scale(image));
        }
        let source = Arc::clone(image);
        let (tx, bitmap) = mpsc::sync_channel(1);
        match (self.spawn)(Box::new(move || {
            let _ = tx.send(scale(&source));
        })) {
            Ok(()) => {
                self.building.insert(id, Build::new(cells, bitmap));
            }
            Err(err) => {
                self.failed.insert((id, cells));
                self.fail(format!(
                    "a picture's scaled copy could not be started, and the picture was not sent: {err}"
                ));
            }
        }
        None
    }

    /// Records `why` for the session's log, the first time a copy fails.
    fn fail(&mut self, why: String) {
        if !std::mem::replace(&mut self.reported, true) {
            self.failure = Some(why);
        }
    }

    /// Why a scaled copy failed, once per session, for the caller to log.
    pub(super) fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
    }

    /// Whether a scaled copy or a live frame has finished building since
    /// the last call, and the next frame has a picture to send. Each is
    /// reported once, whether or not a frame has sent it yet. One whose
    /// thread panicked is dropped here.
    pub(super) fn ready(&mut self) -> bool {
        let mut ready = false;
        let mut failed = Vec::new();
        self.building.retain(|&id, build| match build.progress() {
            Progress::Running => true,
            Progress::Built => {
                ready |= !std::mem::replace(&mut build.reported, true);
                true
            }
            Progress::Failed => {
                failed.push((id, build.cells));
                false
            }
        });
        if !failed.is_empty() {
            self.failed.extend(failed);
            self.fail(SCALER_PANICKED.to_owned());
        }
        let (live, failure) = self.live.ready();
        if let Some(why) = failure {
            self.fail(why);
        }
        ready | live
    }

    /// Whether a picture was transmitted since the last call.
    pub(super) fn take_sent(&mut self) -> bool {
        std::mem::take(&mut self.sent)
    }

    /// Writes a delete for every picture held and forgets them all, so the
    /// next frame that shows one sends it again.
    ///
    /// # Errors
    ///
    /// Returns the error `out` fails a write with.
    pub(super) fn release<W: Write>(&mut self, out: &mut W) -> std::io::Result<()> {
        let out = &mut Passthrough::new(out, self.passthrough);
        self.owed = false;
        self.written_at = None;
        self.building.clear();
        self.live.end_all();
        for id in std::mem::take(&mut self.held).into_keys() {
            delete(out, id, None)?;
        }
        self.publish();
        Ok(())
    }

    /// Forgets every live picture's stream and removes the frame files the
    /// terminal left, for an exit that runs no destructor.
    pub(super) fn end_streams(&mut self) {
        self.live.end_all();
    }

    /// Records that the frame's bytes finished reaching the terminal at
    /// `now`, which starts the wait for the render a first picture owes. A
    /// large picture takes longer to write than the first [`SETTLE`]
    /// offset, and a render asked for while kitty is still reading it is a
    /// render of the same bytes.
    pub(super) fn flushed(&mut self, now: Instant) {
        if std::mem::take(&mut self.owed) {
            self.written_at = Some(now);
            self.nudged = 0;
        }
    }

    /// When the next nudge is due, or `None` when nothing is owed.
    fn next_nudge(&self) -> Option<Instant> {
        let offset = SETTLE.get(self.nudged)?;
        self.written_at.map(|at| at + *offset)
    }

    /// How long from `now` until [`settle`](Self::settle) has something to
    /// write, or a frame is owed for a scaled copy or a live frame being
    /// built, or `None` when nothing is owed or the timers are parked.
    pub(super) fn settle_due(&self, now: Instant) -> Option<Duration> {
        if self.parked {
            return None;
        }
        let settle = self
            .next_nudge()
            .map(|at| at.saturating_duration_since(now));
        let build = (self.building.values().any(|build| build.built.is_none())
            || self.live.running())
        .then_some(BUILD_POLL);
        [settle, build, self.ask.due(now)]
            .into_iter()
            .flatten()
            .min()
    }

    /// Parks every picture timer while `parked`: the terminal is lent to
    /// another program or paint is held, and nothing is written to it.
    /// The asks through tmux still owed are counted from `now` once the
    /// terminal is view's again.
    pub(super) fn park(&mut self, parked: bool, now: Instant) {
        if std::mem::replace(&mut self.parked, parked) && !parked {
            self.ask.resume(now);
        }
    }

    /// Starts asking the graphics queries again through tmux, for a probe
    /// that wrote them wrapped and handed the terminal over at `now`.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(super) fn ask_again_through_tmux(&mut self, now: Instant) {
        self.ask.start(now);
    }

    /// Starts the spent asks through tmux over after a resize.
    pub(super) fn resized(&mut self) {
        self.ask.changed(Instant::now());
    }

    /// Writes the graphics queries through tmux again once a repeat is due
    /// at `now`, and nothing while parked.
    ///
    /// # Errors
    ///
    /// Returns the error `out` fails a write with.
    pub(super) fn ask<W: Write>(&mut self, out: &mut W, now: Instant) -> std::io::Result<()> {
        if self.parked {
            return Ok(());
        }
        self.ask.write(out, now)
    }

    /// Writes the nudge that makes the terminal render again once it is due
    /// at `now`, and owes nothing after the last one.
    ///
    /// # Errors
    ///
    /// Returns the error `out` fails a write with.
    pub(super) fn settle<W: Write>(&mut self, out: &mut W, now: Instant) -> std::io::Result<()> {
        if self.next_nudge().is_some_and(|at| at <= now) {
            self.nudged += 1;
            Passthrough::new(out, self.passthrough).write_all(NUDGE)?;
            out.flush()?;
        }
        Ok(())
    }

    /// The copy a terminal's own session holds, which keeps
    /// [`HELD_DELETES`] current.
    pub(super) fn for_terminal() -> Self {
        Self {
            published: Some(Vec::new()),
            ..Self::default()
        }
    }

    /// Follows `caps`, `focus_gains` and `focused` from the model: every
    /// command goes through tmux where the graphics answer came back
    /// through it, and a terminal that stopped drawing pixels is told to
    /// delete what it holds.
    ///
    /// A focus gain behind tmux starts the render nudges at once, since the
    /// terminal draws none of the cells tmux redraws on the way back until
    /// it renders again, and the frame after the gain may write nothing.
    /// Under `allow-passthrough on` tmux drops what a hidden pane sends, so
    /// the still pictures sent while hidden are sent again; under `all`
    /// nothing was dropped.
    ///
    /// # Errors
    ///
    /// Returns the error `out` fails a write with.
    pub(super) fn follow<W: Write>(
        &mut self,
        out: &mut W,
        caps: &TermCaps,
        focus_gains: u64,
        focused: bool,
    ) -> std::io::Result<()> {
        self.passthrough = caps.tmux.answered;
        self.ask.follow(caps);
        if self.focus_gains != focus_gains {
            self.ask.changed(Instant::now());
        }
        let passes_hidden = caps.tmux.clients.is_some_and(|c| c.passes_hidden);
        self.hidden = self.passthrough && !focused && !passes_hidden;
        if std::mem::replace(&mut self.focus_gains, focus_gains) != focus_gains && self.passthrough
        {
            let before = self.held.len();
            self.held
                .retain(|_, held| held.seq.is_some() || !held.hidden);
            self.owed |= self.held.len() != before;
            self.written_at = Some(Instant::now());
            self.nudged = 0;
        }
        if !crate::paint::draws_pixels(*caps) && !self.held.is_empty() {
            self.release(out)?;
        }
        Ok(())
    }

    /// Writes [`HELD_DELETES`] for the ids held now, where they changed.
    fn publish(&mut self) {
        let Some(published) = &mut self.published else {
            return;
        };
        let mut ids: Vec<u32> = self.held.keys().copied().collect();
        ids.sort_unstable();
        if *published == ids {
            return;
        }
        let mut deletes = Vec::new();
        let mut wrapped = Passthrough::new(&mut deletes, self.passthrough);
        for &id in &ids {
            let _ = delete(&mut wrapped, id, None);
        }
        *published = ids;
        if let Ok(mut held) = HELD_DELETES.lock() {
            *held = deletes;
        }
    }

    /// How many pictures the terminal holds.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.held.len()
    }

    /// Blocks until every live frame being built has been handed over or
    /// its thread has ended without one.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn wait_for_live_builds(&mut self) {
        self.live.wait_for_builds();
    }

    /// Blocks until every scaled copy being built has been handed over or
    /// its thread has ended without one.
    #[cfg(test)]
    pub(super) fn wait_for_builds(&mut self) {
        for build in self.building.values_mut() {
            if build.built.is_none() {
                build.built = build.bitmap.recv().ok();
            }
        }
    }
}

/// The folder picture files are written in, made by the capability probe,
/// or why it could not be made safe. Neither where the probe asked no
/// terminal to read a file.
pub(super) fn picture_folder() -> (Option<std::path::PathBuf>, Option<String>) {
    #[cfg(unix)]
    match crate::tiers::made_picture_dir() {
        Some(Ok(dir)) => return (Some(dir), None),
        Some(Err(why)) => return (None, Some(why)),
        None => {}
    }
    (None, None)
}

/// Starts `job` on a thread of its own.
fn spawn_scaler(job: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("view-picture-scale".into())
        .spawn(job)
        .map(drop)
}

/// One cell's size in pixels, as the terminal reports it, or `None` where
/// it reports none.
#[must_use]
pub fn cell_pixels() -> Option<(u32, u32)> {
    let size = crossterm::terminal::window_size().ok()?;
    (size.columns > 0 && size.rows > 0 && size.width > 0 && size.height > 0).then(|| {
        (
            u32::from(size.width / size.columns),
            u32::from(size.height / size.rows),
        )
    })
}

/// Deletes placement `placement` of picture `id`, or with `None` the
/// picture, every placement of it and the memory the terminal holds for it.
fn delete<W: Write>(out: &mut W, id: u32, placement: Option<u32>) -> std::io::Result<()> {
    match placement {
        Some(p) => write!(out, "\x1b_Ga=d,d=i,i={id},p={p},q=2\x1b\\"),
        None => write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\"),
    }
}

/// Places picture `id` for the placeholder cells at `area`, under the
/// placement those cells name.
fn place<W: Write>(out: &mut W, id: u32, area: Rect) -> std::io::Result<()> {
    write!(
        out,
        "\x1b_Ga=p,U=1,i={id},p={},c={},r={},q=2\x1b\\",
        placement_id(area),
        area.width,
        area.height
    )
}

/// Sends `rgba`, a `width` by `height` picture, under `id`, in commands of
/// at most [`CHUNK`] base64 bytes each, encoded a chunk at a time straight
/// into `out`.
fn transmit<W: Write>(
    out: &mut W,
    id: u32,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> std::io::Result<()> {
    let mut encoded = [0; CHUNK];
    let mut chunks = rgba.chunks(RAW_CHUNK).peekable();
    let mut first = true;
    while let Some(raw) = chunks.next() {
        let more = u8::from(chunks.peek().is_some());
        if first {
            write!(
                out,
                "\x1b_Ga=t,f=32,s={width},v={height},i={id},q=2,m={more};"
            )?;
            first = false;
        } else {
            write!(out, "\x1b_Gm={more},q=2;")?;
        }
        let len = encode(raw, &mut encoded);
        out.write_all(&encoded[..len])?;
        out.write_all(b"\x1b\\")?;
    }
    Ok(())
}

/// The size `image` is sent at for `cells`, one cell being `cell` pixels:
/// scaled down to fit the cells' pixels with its aspect kept, and never
/// scaled up.
fn fitted(image: &DecodedImage, cells: (u16, u16), cell: (u32, u32)) -> (u32, u32) {
    let room_w = u64::from(cell.0) * u64::from(cells.0);
    let room_h = u64::from(cell.1) * u64::from(cells.1);
    let (w, h) = (u64::from(image.width), u64::from(image.height));
    if w == 0 || h == 0 || room_w == 0 || room_h == 0 || (w <= room_w && h <= room_h) {
        return (image.width, image.height);
    }
    let (to_w, to_h) = if w * room_h > h * room_w {
        (room_w, (h * room_w / w).max(1))
    } else {
        ((w * room_h / h).max(1), room_h)
    };
    (
        u32::try_from(to_w).unwrap_or(image.width),
        u32::try_from(to_h).unwrap_or(image.height),
    )
}

/// How many raw bytes one [`CHUNK`] of base64 carries.
const RAW_CHUNK: usize = CHUNK / 4 * 3;

/// Appends `bytes` to `out` in standard base64 with padding, a chunk at a
/// time, with no whole copy of the encoding held beside it.
pub(crate) fn base64_into(bytes: &[u8], out: &mut Vec<u8>) {
    let mut encoded = [0; CHUNK];
    for raw in bytes.chunks(RAW_CHUNK) {
        let len = encode(raw, &mut encoded);
        out.extend_from_slice(&encoded[..len]);
    }
}

/// Encodes `bytes`, at most [`RAW_CHUNK`] of them, into the front of `out`
/// in standard base64 with padding, and answers how many bytes it wrote.
fn encode(bytes: &[u8], out: &mut [u8; CHUNK]) -> usize {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut len = 0;
    for (group, slot) in bytes.chunks(3).zip(out.as_chunks_mut::<4>().0) {
        let n = group
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &byte)| n | (u32::from(byte) << (16 - 8 * i)));
        for (i, byte) in slot.iter_mut().enumerate() {
            *byte = if i <= group.len() {
                ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]
            } else {
                b'='
            };
        }
        len += 4;
    }
    len
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use view_core::grid::GridDamage;
    use view_core::model::{Model, OverlayKind, TermCaps};
    use view_core::native::geometry::OverlayBox;
    use view_core::native::image_view::ImageViewState;

    use super::super::Term;
    use super::*;

    /// `bytes` in standard base64 with padding, whole.
    fn base64(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        base64_into(bytes, &mut out);
        out
    }

    /// A 30 by 12 terminal showing the picture viewer on `paths` pictures,
    /// the first decoded as picture `id`.
    fn viewer(kitty: bool, paths: usize, id: u32) -> Model {
        let mut model = Model::with_term_size(30, 12);
        model.caps = TermCaps::default().with_kitty_graphics(kitty);
        let names = (0..paths).map(|n| format!("{n}.png").into()).collect();
        let state = ImageViewState::open(names).unwrap();
        model.push_overlay(OverlayBox::new(70, 70), OverlayKind::Image(state));
        decode(&mut model, id);
        model
    }

    /// The viewer's state on `model`'s overlay stack.
    fn state(model: &mut Model) -> &mut ImageViewState {
        match &mut model.overlays_mut()[0].kind {
            OverlayKind::Image(state) => state,
            _ => panic!("the viewer is not on top"),
        }
    }

    /// Answers the viewer's decode with a 2 by 2 picture under `id`.
    fn decode(model: &mut Model, id: u32) {
        let state = state(model);
        let image = DecodedImage {
            id,
            width: 2,
            height: 2,
            rgba: Arc::new(vec![200; 16]),
        };
        assert!(state.decoded(state.generation(), Ok(Arc::new(image))));
    }

    /// The bytes one whole frame of `model` queues on `term`.
    fn frame(term: &mut Term, model: &Model) -> String {
        term.queue_frame(model, &view_surface::render(model), &GridDamage::full())
            .unwrap();
        let bytes = std::mem::take(&mut *term.frame_buf.borrow_mut());
        String::from_utf8(bytes).unwrap()
    }

    /// Every graphics command in `bytes`, without its introducer and
    /// terminator.
    fn commands(bytes: &str) -> Vec<&str> {
        bytes
            .split("\x1b_G")
            .skip(1)
            .map(|rest| rest.split("\x1b\\").next().unwrap())
            .collect()
    }

    /// A 30 by 12 terminal and the one layer showing frame `seq` of live
    /// stream 66 at `area`: a 2 by 2 picture whose every byte is `fill`.
    fn live(
        kitty: bool,
        seq: u64,
        fill: u8,
        area: view_surface::Rect,
    ) -> (Model, view_surface::Surface) {
        let mut model = Model::with_term_size(30, 12);
        model.caps = TermCaps::default().with_kitty_graphics(kitty);
        let image = picture(1000 + u32::from(fill), 2, 2, vec![fill; 16]);
        let frame = view_core::model::LiveFrame::new(66, seq, image);
        let layer =
            view_surface::Layer::new(area, view_surface::LayerKind::Live(frame), model.caps);
        (model, view_surface::Surface::from_layers(vec![layer]))
    }

    /// The bytes one frame of `surface` queues on `term`, painted with
    /// `damage` as the grid's: its cells' write, then its pictures' write.
    fn live_frame(
        term: &mut Term,
        (model, surface): &(Model, view_surface::Surface),
        damage: &GridDamage,
    ) -> (String, String) {
        term.queue_frame(model, surface, damage).unwrap();
        let cells = std::mem::take(&mut *term.frame_buf.borrow_mut());
        let pictures = std::mem::take(&mut term.live_buf);
        (
            String::from_utf8(cells).unwrap(),
            String::from_utf8(pictures).unwrap(),
        )
    }

    /// The live tile [`live`] is drawn at: row 2, column 3, two cells wide and
    /// one tall, which [`placement_id`] numbers 8196.
    fn live_at() -> view_surface::Rect {
        view_surface::Rect::new(2, 3, 2, 1)
    }

    #[test]
    fn a_live_frame_with_a_new_seq_is_sent_again_under_the_same_id() {
        for sync in [false, true] {
            let (open, close) = if sync {
                ("\x1b[?2026h", "\x1b[?2026l")
            } else {
                ("", "")
            };
            let caps = TermCaps::from_probe(sync, false, false).with_kitty_graphics(true);
            let mut term = Term::frame_probe(caps);
            let quiet = GridDamage::default();
            let with_caps = |(mut model, surface): (Model, view_surface::Surface)| {
                model.caps = caps;
                (model, surface)
            };
            let (_, first) = live_frame(&mut term, &with_caps(live(true, 1, 9, live_at())), &quiet);
            assert_eq!(
                first,
                format!(
                    "{open}\x1b_Ga=t,f=32,s=2,v=2,i=66,q=2,m=0;CQkJCQkJCQkJCQkJCQkJCQ==\x1b\\\
                     \x1b_Ga=p,U=1,i=66,p=8196,c=2,r=1,q=2\x1b\\{close}"
                ),
                "sync {sync}"
            );
            let frame_two = with_caps(live(true, 2, 10, live_at()));
            let second = live_frame(&mut term, &frame_two, &quiet);
            assert_eq!(
                second,
                (
                    String::new(),
                    format!(
                        "{open}\x1b_Ga=t,f=32,s=2,v=2,i=66,q=2,m=0;CgoKCgoKCgoKCgoKCgoKCg==\x1b\\\
                         \x1b_Ga=p,U=1,i=66,p=8196,c=2,r=1,q=2\x1b\\{close}"
                    )
                ),
                "sync {sync}: the new frame is sent under the stream's id and placed again in \
                 the pictures' write, and nothing else is written"
            );
            assert_eq!(term.transmitted.len(), 1);
            let same = live_frame(&mut term, &frame_two, &quiet);
            assert_eq!(
                same,
                (String::new(), String::new()),
                "a frame at the seq already sent is sent once"
            );
        }
    }

    #[test]
    fn placeholder_cells_do_not_change_between_live_frames() {
        let mut term = Term::frame_probe(TermCaps::default().with_kitty_graphics(true));
        let quiet = GridDamage::default();
        let (first, _) = live_frame(&mut term, &live(true, 1, 9, live_at()), &quiet);
        let row: String = ['\u{10EEEE}', '\u{0305}', '\u{0305}'].into_iter().collect();
        assert!(first.contains(&row), "{first:?}");
        for seq in 2..=5 {
            let fill = u8::try_from(seq).unwrap();
            let (cells, pictures) =
                live_frame(&mut term, &live(true, seq, fill, live_at()), &quiet);
            assert!(pictures.contains("a=t,f=32,"), "frame {seq} was not sent");
            assert!(
                !cells.contains('\u{10EEEE}') && !pictures.contains('\u{10EEEE}'),
                "frame {seq} rewrote a placeholder cell: {cells:?}"
            );
        }
    }

    #[test]
    fn half_block_live_frames_repaint_the_tile_rows_only() {
        let tile = view_surface::Rect::new(4, 5, 6, 3);
        let mut term = Term::frame_probe(TermCaps::default());
        let quiet = GridDamage::default();
        let (first, _) = live_frame(&mut term, &live(false, 1, 40, tile), &quiet);
        let frame_two = live(false, 2, 200, tile);
        let (next, pictures) = live_frame(&mut term, &frame_two, &quiet);
        assert!(
            next.contains('\u{2580}'),
            "the new frame was not drawn: {next:?}"
        );
        assert!(!next.contains("\x1b_G") && pictures.is_empty(), "{next:?}");
        // every row outside the tile is overwritten with a mark after the
        // first frame, so any byte the second frame prints there, however
        // its cursor got to the cell, takes the mark away
        let mut screen = vt100::Parser::new(12, 30, 0);
        screen.process(first.as_bytes());
        let outside: Vec<u16> = (0..12)
            .filter(|row| !(tile.row..tile.row + tile.height).contains(row))
            .collect();
        for &row in &outside {
            screen.process(format!("\x1b[0m\x1b[{};1H{}", row + 1, "#".repeat(30)).as_bytes());
        }
        screen.process(next.as_bytes());
        for &row in &outside {
            let text: String = (0..30)
                .map(|col| {
                    screen
                        .screen()
                        .cell(row, col)
                        .unwrap()
                        .contents()
                        .to_owned()
                })
                .collect();
            assert_eq!(
                text,
                "#".repeat(30),
                "row {row} outside the tile was repainted: {next:?}"
            );
        }
        let same = live_frame(&mut term, &frame_two, &quiet);
        assert_eq!(
            same,
            (String::new(), String::new()),
            "a frame at the seq already drawn repaints nothing"
        );
    }

    /// Labels over a live page show on the placeholder path and in half
    /// blocks, stay through a new frame, and give the cells back to the
    /// picture once they go.
    #[test]
    fn hint_labels_stand_over_a_live_page_and_survive_its_next_frame() {
        let tile = view_surface::Rect::new(4, 5, 6, 3);
        for kitty in [false, true] {
            let mut term = Term::frame_probe(TermCaps::default().with_kitty_graphics(kitty));
            let quiet = GridDamage::default();
            let labelled = |seq: u64, fill: u8, labels: bool| {
                let (model, surface) = live(kitty, seq, fill, tile);
                let mut layers = surface.layers;
                if labels {
                    let mut mark = view_core::native::browser_view::HintMark::default();
                    mark.col = 1;
                    mark.row = 2;
                    mark.label = "as".to_owned();
                    layers.push(view_surface::Layer::new(
                        tile,
                        view_surface::LayerKind::Hints(vec![mark]),
                        model.caps,
                    ));
                }
                (model, view_surface::Surface::from_layers(layers))
            };
            let mut screen = vt100::Parser::new(12, 30, 0);
            let at = |screen: &vt100::Parser, col: u16| {
                screen.screen().cell(6, col).unwrap().contents().to_owned()
            };
            for (seq, fill, labels) in [(1, 40, true), (2, 200, true), (3, 90, false)] {
                let (cells, _) = live_frame(&mut term, &labelled(seq, fill, labels), &quiet);
                screen.process(cells.as_bytes());
                let shown = (at(&screen, 6), at(&screen, 7));
                if labels {
                    assert_eq!(
                        shown,
                        ("a".to_owned(), "s".to_owned()),
                        "kitty {kitty}, frame {seq}: {cells:?}"
                    );
                } else {
                    assert_ne!(shown.0, "a", "kitty {kitty}: the label stayed");
                }
            }
        }
    }

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), encoded.as_bytes(), "{plain:?}");
        }
        assert_eq!(base64(&[0xfb, 0xff, 0xbf]), b"+/+/");
    }

    #[test]
    fn transmission_is_chunked_at_4096() {
        let rgba: Vec<u8> = (0..40 * 40 * 4).map(|n| (n % 251) as u8).collect();
        let mut out = Vec::new();
        transmit(&mut out, 7, 40, 40, &rgba).unwrap();
        let out = String::from_utf8(out).unwrap();
        let sent = commands(&out);
        let heads: Vec<&str> = sent.iter().map(|c| c.split(';').next().unwrap()).collect();
        assert_eq!(
            heads,
            ["a=t,f=32,s=40,v=40,i=7,q=2,m=1", "m=1,q=2", "m=0,q=2"]
        );
        let payloads: Vec<&str> = sent.iter().map(|c| c.split(';').nth(1).unwrap()).collect();
        assert_eq!(
            payloads.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [4096, 4096, 8536 - 8192]
        );
        assert_eq!(payloads.concat().as_bytes(), base64(&rgba));
    }

    #[test]
    fn an_image_is_transmitted_once_across_frames() {
        let model = viewer(true, 1, 0x12_3456);
        let mut term = Term::frame_probe(model.caps);
        let first = frame(&mut term, &model);
        let sent = commands(&first);
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[0].starts_with("a=t,f=32,s=2,v=2,i=1193046,q=2,m=0;"));
        assert!(sent[1].starts_with("a=p,U=1,i=1193046,"), "{sent:?}");
        let place = first.find("a=p").unwrap();
        let cell = first.find('\u{10EEEE}').expect("placeholder cells");
        assert!(
            place < cell,
            "a cell named the picture before it was placed"
        );
        let row: String = [
            '\u{10EEEE}',
            '\u{0305}',
            '\u{0305}',
            '\u{10EEEE}',
            '\u{0305}',
            '\u{030D}',
        ]
        .into_iter()
        .collect();
        assert!(
            first.contains(&row),
            "two cells of a row rode on the terminal's own advance"
        );
        assert_eq!(term.transmitted.len(), 1);

        let second = frame(&mut term, &model);
        assert!(!second.contains("\x1b_G"), "{second:?}");
    }

    #[test]
    fn stepping_through_ten_pictures_holds_one_and_deletes_before_it_places() {
        let mut model = viewer(true, 10, 1);
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        for id in 2..=10 {
            assert!(state(&mut model).step(1));
            decode(&mut model, id);
            let bytes = frame(&mut term, &model);
            let sent = commands(&bytes);
            assert_eq!(sent[0], format!("a=d,d=I,i={},q=2", id - 1), "{sent:?}");
            assert!(sent
                .iter()
                .any(|c| c.starts_with(&format!("a=p,U=1,i={id},"))));
            assert_eq!(term.transmitted.len(), 1, "after picture {id}");
        }
    }

    #[test]
    fn a_resize_that_moves_the_cells_places_the_picture_again() {
        let model = viewer(true, 1, 5);
        let mut term = Term::frame_probe(model.caps);
        let first = frame(&mut term, &model);
        let mut wider = viewer(true, 1, 5);
        wider.term_width = 60;
        wider.term_height = 24;
        let bytes = frame(&mut term, &wider);
        let sent = commands(&bytes);
        assert!(sent[0].starts_with("a=d,d=i,i=5,p="), "{sent:?}");
        assert!(sent[1].starts_with("a=t,f=32,"), "{sent:?}");
        let place = |c: &&&str| c.starts_with("a=p");
        assert_ne!(
            sent.iter().find(place),
            commands(&first).iter().find(place),
            "the placement kept its cells"
        );
        assert_eq!(term.transmitted.len(), 1);
    }

    #[test]
    fn closing_the_viewer_deletes_its_picture() {
        let model = viewer(true, 1, 9);
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        let mut closed = Model::with_term_size(30, 12);
        closed.caps = model.caps;
        assert_eq!(commands(&frame(&mut term, &closed)), ["a=d,d=I,i=9,q=2"]);
        assert_eq!(term.transmitted.len(), 0);
    }

    #[test]
    fn suspend_deletes_transmitted_images() {
        let model = viewer(true, 1, 3);
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        let mut released = Vec::new();
        term.release_held_state(&mut released).unwrap();
        assert_eq!(
            commands(&String::from_utf8(released).unwrap()),
            ["a=d,d=I,i=3,q=2"]
        );
        assert_eq!(term.transmitted.len(), 0);
        term.forget_the_screen();
        let back = frame(&mut term, &model);
        assert!(back.contains("a=t,f=32,s=2,v=2,i=3,"), "{back:?}");
    }

    /// `bytes` with each wrap tmux passes on written as `<G>` and `</G>`
    /// around the command it carries.
    fn unwrapped(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes)
            .replace("\x1bPtmux;\x1b\x1b_G", "<G>")
            .replace("\x1b\x1b\\\x1b\\", "</G>")
    }

    /// What tmux says about one kitty, under `allow-passthrough all` when
    /// `passes_hidden`.
    fn kitty_client(passes_hidden: bool) -> Option<view_core::model::TmuxClients> {
        let kitty = view_core::model::TmuxClient {
            name: view_core::model::ClientName::Draws,
            foreground: true,
            underline: true,
        };
        Some(view_core::model::TmuxClients::read([kitty], passes_hidden))
    }

    /// The viewer on picture 3 through a tmux that passes it on.
    fn through_tmux() -> Model {
        let mut model = viewer(true, 1, 3);
        model.caps = TermCaps::default()
            .with_tmux(true, false)
            .with_tmux_clients(kitty_client(false));
        model
    }

    #[test]
    fn through_tmux_every_picture_command_reaches_the_terminal_wrapped() {
        let model = through_tmux();
        let mut term = Term::frame_probe(model.caps);
        let bytes = unwrapped(frame(&mut term, &model).as_bytes());
        assert!(!bytes.contains("\x1b_G"), "a bare command: {bytes:?}");
        assert!(
            bytes.contains("<G>a=t,f=32,s=2,v=2,i=3,q=2,m=0;"),
            "{bytes:?}"
        );
        assert!(bytes.contains("<G>a=p,U=1,i=3,"), "{bytes:?}");
        // the cells that show it are tmux's own text, never wrapped
        assert!(bytes.contains('\u{10EEEE}'), "{bytes:?}");
        let mut released = Vec::new();
        term.release_held_state(&mut released).unwrap();
        assert_eq!(
            released,
            b"\x1bPtmux;\x1b\x1b_Ga=d,d=I,i=3,q=2\x1b\x1b\\\x1b\\"
        );
    }

    #[test]
    fn through_tmux_the_render_nudge_reaches_the_terminal_wrapped() {
        let model = through_tmux();
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        let now = Instant::now();
        term.transmitted.flushed(now);
        let mut nudged = Vec::new();
        term.transmitted
            .settle(&mut nudged, now + SETTLE[0])
            .unwrap();
        assert_eq!(
            nudged,
            b"\x1bPtmux;\x1b\x1b[?2026h\x1b\\\x1bPtmux;\x1b\x1b[?2026l\x1b\\"
        );
    }

    #[test]
    fn a_focus_gain_resends_only_what_went_out_while_hidden_and_owes_a_render() {
        let mut model = through_tmux();
        model.focused = false;
        let mut term = Term::frame_probe(model.caps);
        let hidden = unwrapped(frame(&mut term, &model).as_bytes());
        assert!(hidden.contains("<G>a=t,f=32,s=2,v=2,i=3,"), "{hidden:?}");
        let now = Instant::now();
        term.transmitted.flushed(now);
        for offset in SETTLE {
            term.transmitted
                .settle(&mut Vec::new(), now + offset)
                .unwrap();
        }
        let late = now + Duration::from_secs(10);
        assert_eq!(term.pictures_due(late), None);
        model.focus_gains += 1;
        model.focused = true;
        let back = unwrapped(frame(&mut term, &model).as_bytes());
        assert!(back.contains("<G>a=t,f=32,s=2,v=2,i=3,"), "{back:?}");
        assert!(back.contains("<G>a=p,U=1,i=3,"), "{back:?}");
        term.transmitted.flushed(late);
        assert!(term.pictures_due(late).is_some());
        // sent while shown, so the next gain writes no picture bytes and
        // still nudges the terminal to render
        for offset in SETTLE {
            term.transmitted
                .settle(&mut Vec::new(), late + offset)
                .unwrap();
        }
        model.focus_gains += 1;
        let again = unwrapped(frame(&mut term, &model).as_bytes());
        assert!(!again.contains("a=t"), "{again:?}");
        assert_nudged_after_the_gain(&mut term);
    }

    /// A terminal whose probe sent the queries wrapped at `start`, and the
    /// model it draws.
    fn asking(start: Instant) -> (std::mem::ManuallyDrop<Term>, Model) {
        let model = Model::with_term_size(30, 12);
        let mut term = Term::frame_probe(model.caps);
        term.transmitted.ask_again_through_tmux(start);
        (term, model)
    }

    /// What the asks through tmux write at `now`.
    fn asked(term: &mut Term, now: Instant) -> Vec<u8> {
        let mut out = Vec::new();
        term.transmitted.ask(&mut out, now).unwrap();
        out
    }

    /// Writes every ask of the run that started at `start`.
    fn spend_asks(term: &mut Term, start: Instant) -> Instant {
        let end = start + Duration::from_secs(5);
        assert!(!asked(term, end).is_empty(), "nothing was owed");
        assert_eq!(term.pictures_due(end), None, "the asks were not spent");
        end
    }

    #[test]
    fn an_ask_overdue_while_the_terminal_is_lent_is_neither_due_nor_written() {
        let start = Instant::now();
        let (mut term, _) = asking(start);
        let late = start + Duration::from_secs(10);
        assert_eq!(term.pictures_due(late), Some(Duration::ZERO));
        term.park_pictures(true, late);
        assert_eq!(
            term.pictures_due(late),
            None,
            "a timer nothing writes wakes the loop at once, every pass"
        );
        assert!(asked(&mut term, late).is_empty(), "asked during a loan");
        // a render nudge owed over the loan is parked with it
        term.transmitted.owed = true;
        term.transmitted.flushed(start);
        assert_eq!(term.pictures_due(late), None, "the nudge");
        let back = late + Duration::from_secs(60);
        term.park_pictures(false, back);
        assert_eq!(
            term.pictures_due(back),
            Some(Duration::ZERO),
            "the nudge owed since before the loan"
        );
        for offset in SETTLE {
            term.transmitted
                .settle(&mut Vec::new(), back + offset)
                .unwrap();
        }
        let due = term.pictures_due(back);
        assert!(
            due.is_some_and(|due| !due.is_zero()),
            "the asks are counted from the end of the loan: {due:?}"
        );
        assert!(!asked(&mut term, back + Duration::from_secs(5)).is_empty());
    }

    #[test]
    fn an_answer_ends_the_asks_through_the_frame_that_follows_it() {
        let start = Instant::now();
        let (mut term, mut model) = asking(start);
        let _ = frame(&mut term, &model);
        assert!(term.pictures_due(start).is_some(), "ended with no answer");
        model.caps = model.caps.with_tmux(true, false);
        let _ = frame(&mut term, &model);
        let late = start + Duration::from_secs(10);
        assert!(asked(&mut term, late).is_empty(), "asked after the answer");
        model.focus_gains += 1;
        let _ = frame(&mut term, &model);
        assert!(asked(&mut term, late + Duration::from_secs(10)).is_empty());
    }

    #[test]
    fn a_focus_gain_and_a_resize_each_start_the_spent_asks_over() {
        let start = Instant::now();
        let (mut term, mut model) = asking(start);
        let _ = frame(&mut term, &model);
        spend_asks(&mut term, start);
        // a frame nothing changed for owes nothing
        let _ = frame(&mut term, &model);
        assert_eq!(term.pictures_due(Instant::now()), None);
        model.focus_gains += 1;
        let _ = frame(&mut term, &model);
        let gained = Instant::now();
        assert!(term.pictures_due(gained).is_some(), "the focus gain");
        spend_asks(&mut term, gained);
        model.term_height += 1;
        let _ = frame(&mut term, &model);
        let resized = Instant::now();
        assert!(term.pictures_due(resized).is_some(), "the resize");
        spend_asks(&mut term, resized);
    }

    /// Asserts a render nudge is due after a focus gain with no frame
    /// written since, and that it goes out wrapped.
    fn assert_nudged_after_the_gain(term: &mut Term) {
        let now = Instant::now();
        assert!(term.pictures_due(now).is_some(), "no nudge after the gain");
        let mut nudged = Vec::new();
        term.transmitted
            .settle(&mut nudged, now + SETTLE[0])
            .unwrap();
        assert_eq!(
            nudged,
            b"\x1bPtmux;\x1b\x1b[?2026h\x1b\\\x1bPtmux;\x1b\x1b[?2026l\x1b\\"
        );
    }

    #[test]
    fn a_focus_gain_with_no_hidden_transmission_only_nudges_a_render() {
        let mut model = through_tmux();
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        model.focused = false;
        let _ = frame(&mut term, &model);
        model.focus_gains += 1;
        model.focused = true;
        let back = unwrapped(frame(&mut term, &model).as_bytes());
        assert!(!back.contains("a=t"), "{back:?}");
        assert_nudged_after_the_gain(&mut term);
    }

    #[test]
    fn under_passthrough_all_a_focus_gain_only_nudges_a_render() {
        let mut model = through_tmux();
        model.caps = model.caps.with_tmux_clients(kitty_client(true));
        model.focused = false;
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        model.focus_gains += 1;
        model.focused = true;
        let back = unwrapped(frame(&mut term, &model).as_bytes());
        assert!(!back.contains("a=t"), "{back:?}");
        assert_nudged_after_the_gain(&mut term);
    }

    #[test]
    fn the_teardown_deletes_every_held_picture_through_tmux() {
        let model = through_tmux();
        let mut term = Term::frame_probe(model.caps);
        term.transmitted = Transmitted::for_terminal();
        let _ = frame(&mut term, &model);
        let mut teardown = Vec::new();
        write_held_deletes(&mut teardown).unwrap();
        assert_eq!(
            teardown,
            b"\x1bPtmux;\x1b\x1b_Ga=d,d=I,i=3,q=2\x1b\x1b\\\x1b\\"
        );
        let mut again = Vec::new();
        write_held_deletes(&mut again).unwrap();
        assert!(again.is_empty(), "{again:?}");
    }

    #[test]
    fn focus_gained_outside_tmux_sends_nothing_again() {
        let mut model = viewer(true, 1, 3);
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        model.focus_gains += 1;
        assert!(!frame(&mut term, &model).contains("a=t"));
    }

    #[test]
    fn pictures_taken_away_delete_what_the_terminal_holds() {
        let mut model = viewer(true, 1, 3);
        model.caps = TermCaps::default()
            .with_tmux(true, false)
            .with_tmux_clients(kitty_client(false));
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        model.caps = model.caps.with_tmux_clients(None);
        let after = unwrapped(frame(&mut term, &model).as_bytes());
        assert!(after.contains("<G>a=d,d=I,i=3,q=2</G>"), "{after:?}");
        assert_eq!(term.transmitted.len(), 0);
    }

    #[test]
    fn the_first_picture_the_terminal_holds_owes_renders_after_it_until_one_counts_it() {
        let mut model = viewer(true, 2, 3);
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        let now = Instant::now();
        assert_eq!(
            term.pictures_due(now),
            None,
            "the wait starts once the frame is written"
        );
        term.transmitted.flushed(now);
        assert_eq!(term.pictures_due(now), Some(SETTLE[0]));
        let mut early = Vec::new();
        term.transmitted.settle(&mut early, now).unwrap();
        assert!(early.is_empty(), "{early:?}");
        let mut due = now;
        for offset in SETTLE {
            due = now + offset + Duration::from_millis(5);
            let mut nudged = Vec::new();
            term.transmitted.settle(&mut nudged, due).unwrap();
            assert_eq!(nudged, NUDGE, "at {offset:?}");
        }
        assert_eq!(term.pictures_due(due), None);
        let _ = frame(&mut term, &model);
        term.transmitted.flushed(due);
        assert_eq!(
            term.pictures_due(due),
            None,
            "an unchanged frame owes nothing"
        );
        assert!(state(&mut model).step(1));
        decode(&mut model, 4);
        let stepped = frame(&mut term, &model);
        assert!(stepped.contains("i=4,"), "{stepped:?}");
        term.transmitted.flushed(due);
        assert_eq!(
            term.pictures_due(due),
            None,
            "a terminal that already drew a picture draws the next one itself"
        );
        term.release_held_state(&mut Vec::new()).unwrap();
        term.forget_the_screen();
        let _ = frame(&mut term, &model);
        term.transmitted.flushed(due);
        assert!(
            term.pictures_due(due).is_some(),
            "the picture sent again after a loan is a first picture"
        );
        let plain = viewer(false, 1, 3);
        let mut term = Term::frame_probe(plain.caps);
        let _ = frame(&mut term, &plain);
        term.transmitted.flushed(now);
        assert_eq!(term.pictures_due(now), None);
    }

    #[test]
    fn without_the_capability_no_graphics_bytes_are_written() {
        let mut model = viewer(false, 10, 1);
        let mut term = Term::frame_probe(model.caps);
        let mut bytes = frame(&mut term, &model);
        assert!(bytes.contains('\u{2580}'), "the half blocks were not drawn");
        assert!(state(&mut model).step(1));
        decode(&mut model, 2);
        bytes += &frame(&mut term, &model);
        bytes += &frame(&mut term, &Model::with_term_size(30, 12));
        let mut released = Vec::new();
        term.release_held_state(&mut released).unwrap();
        bytes += &String::from_utf8(released).unwrap();
        assert!(!bytes.contains("\x1b_G"), "{bytes:?}");
        assert!(!bytes.contains('\u{10EEEE}'), "{bytes:?}");
    }

    /// `image` shown at a `cols` by `rows` area in the top left corner.
    fn at(image: &Arc<DecodedImage>, cols: u16, rows: u16) -> Shown {
        placed(image, Rect::new(0, 0, cols, rows))
    }

    /// `image`, a still picture, shown at `area`.
    fn placed(image: &Arc<DecodedImage>, area: Rect) -> Shown {
        Shown {
            id: image.id,
            seq: None,
            image: Arc::clone(image),
            area,
        }
    }

    /// The size and RGBA bytes `shown` sends once every build is done,
    /// with no cell size reported.
    fn sent(shown: &[Shown]) -> Vec<(String, usize)> {
        let mut held = Transmitted::default();
        let mut out = Vec::new();
        held.sync(&mut out, &mut Vec::new(), shown, None, || None)
            .unwrap();
        held.wait_for_builds();
        assert_eq!(held.ready(), !held.building.is_empty());
        held.sync(&mut out, &mut Vec::new(), shown, None, || None)
            .unwrap();
        let out = String::from_utf8(out).unwrap();
        let sent = commands(&out);
        let mut pictures = Vec::new();
        for command in &sent {
            let (head, payload) = command.split_once(';').unwrap_or((command, ""));
            if let Some(size) = head.strip_prefix("a=t,f=32,") {
                let size = size.split(",i=").next().unwrap().to_string();
                pictures.push((size, 0));
            }
            if let Some((_, bytes)) = pictures.last_mut() {
                *bytes += payload.len() / 4 * 3 - payload.matches('=').count();
            }
        }
        pictures
    }

    fn picture(id: u32, width: u32, height: u32, rgba: Vec<u8>) -> Arc<DecodedImage> {
        Arc::new(DecodedImage {
            id,
            width,
            height,
            rgba: Arc::new(rgba),
        })
    }

    #[test]
    fn a_picture_larger_than_its_cells_is_sent_at_their_size() {
        let image = picture(1, 8, 4, [10, 20, 30, 255].repeat(32));
        assert_eq!(fitted(&image, (2, 2), (2, 4)), (4, 2));
        assert_eq!(
            crate::paint::image::resample(&image, 4, 2),
            [10, 20, 30, 255].repeat(8)
        );
        assert_eq!(fitted(&image, (10, 10), (8, 16)), (8, 4));
    }

    #[test]
    fn a_64_megapixel_picture_sends_no_more_pixels_than_its_cells_hold() {
        let image = picture(1, 8000, 8000, vec![0; 8000 * 8000 * 4]);
        let (cell_w, cell_h) = ASSUMED_CELL;
        let room = 40 * cell_w * 20 * cell_h;
        let in_40_by_20 = sent(&[at(&image, 40, 20)]);
        assert_eq!(
            in_40_by_20,
            [("s=400,v=400".to_string(), room as usize * 4)]
        );
        // a million pixels, past what a frame builds itself
        let mut held = Transmitted::default();
        let mut out = Vec::new();
        let full_screen = [at(&image, 200, 50)];
        held.sync(&mut out, &mut Vec::new(), &full_screen, None, || None)
            .unwrap();
        assert!(out.is_empty() && held.building.len() == 1, "{out:?}");
        assert_eq!(held.settle_due(Instant::now()), Some(BUILD_POLL));
        held.wait_for_builds();
        assert!(held.ready());
        held.sync(&mut out, &mut Vec::new(), &full_screen, None, || None)
            .unwrap();
        assert!(!out.is_empty() && held.building.is_empty());
        let now = Instant::now();
        assert_eq!(
            held.settle_due(now),
            None,
            "nothing is owed before the write"
        );
        held.flushed(now);
        assert_eq!(
            held.settle_due(now),
            Some(SETTLE[0]),
            "the frame that sends a built picture owes a render after it"
        );
        let side = 50 * cell_h;
        assert_eq!(
            sent(&full_screen),
            [(
                format!("s={side},v={side}"),
                side as usize * side as usize * 4
            )]
        );
    }

    #[test]
    fn a_tiny_picture_is_sent_at_its_own_size() {
        let image = picture(1, 3, 2, [1, 2, 3, 255].repeat(6));
        assert_eq!(
            sent(&[at(&image, 40, 20)]),
            [("s=3,v=2".to_string(), 3 * 2 * 4)]
        );
    }
    /// A picture viewer on a 160 by 60 terminal showing a 1600 by 1200
    /// picture, whose copy for its cells is too large to build in a frame.
    fn large_viewer() -> Model {
        let mut model = Model::with_term_size(160, 60);
        model.caps = TermCaps::default().with_kitty_graphics(true);
        let opened = ImageViewState::open(vec!["large.png".into()]).unwrap();
        model.push_overlay(OverlayBox::new(70, 70), OverlayKind::Image(opened));
        let viewer = state(&mut model);
        let image = DecodedImage {
            id: 7,
            width: 1600,
            height: 1200,
            rgba: Arc::new(vec![90; 1600 * 1200 * 4]),
        };
        assert!(viewer.decoded(viewer.generation(), Ok(Arc::new(image))));
        model
    }

    #[test]
    fn a_copy_finished_on_its_thread_marks_the_next_frame_dirty() {
        let mut model = large_viewer();
        let mut term = Term::frame_probe(model.caps);
        let first = frame(&mut term, &model);
        model.dirty = false;
        assert!(!first.contains("\x1b_G"), "the copy was built in the frame");
        term.owe_built_pictures(&mut model);
        term.transmitted.wait_for_builds();
        term.owe_built_pictures(&mut model);
        assert!(model.dirty, "a finished copy owed no frame");
        // the loop paints only a dirty model
        let next = if model.dirty {
            frame(&mut term, &model)
        } else {
            String::new()
        };
        assert!(next.contains("a=t,f=32,"), "the picture stayed blank");
        model.dirty = false;
        term.owe_built_pictures(&mut model);
        assert!(!model.dirty, "a copy already sent owes another frame");
    }

    #[test]
    fn a_finished_copy_marks_one_frame_dirty_however_many_pass_without_sending_it() {
        let mut model = large_viewer();
        let mut term = Term::frame_probe(model.caps);
        let _ = frame(&mut term, &model);
        term.transmitted.wait_for_builds();
        let mut marked = 0;
        for _ in 0..3 {
            model.dirty = false;
            term.owe_built_pictures(&mut model);
            marked += usize::from(model.dirty);
        }
        assert_eq!(marked, 1, "a copy no frame sent marked every pass dirty");
        assert_eq!(
            term.pictures_due(Instant::now()),
            None,
            "a finished copy kept the loop polling"
        );
        assert!(frame(&mut term, &model).contains("a=t,f=32,"));
    }

    #[test]
    fn a_picture_that_moves_keeps_its_copy_and_one_resized_is_sent_again() {
        let image = picture(4, 2, 2, vec![9; 16]);
        let step = |held: &mut Transmitted, area: Option<Rect>| {
            let shown: Vec<_> = area.map(|at| placed(&image, at)).into_iter().collect();
            let mut out = Vec::new();
            held.sync(&mut out, &mut Vec::new(), &shown, None, || None)
                .unwrap();
            String::from_utf8(out).unwrap()
        };
        let heads = |bytes: &str| -> Vec<String> {
            commands(bytes)
                .iter()
                .map(|c| c.split(';').next().unwrap().to_string())
                .collect()
        };
        let (here, there, wider) = (
            Rect::new(0, 0, 4, 2),
            Rect::new(5, 0, 4, 2),
            Rect::new(5, 0, 6, 3),
        );
        let (p_here, p_there) = (placement_id(here), placement_id(there));
        let mut held = Transmitted::default();
        let _ = step(&mut held, Some(here));
        assert_eq!(
            heads(&step(&mut held, Some(there))),
            [
                format!("a=d,d=i,i=4,p={p_here},q=2"),
                format!("a=p,U=1,i=4,p={p_there},c=4,r=2,q=2"),
            ],
            "a move freed or sent the picture again"
        );
        assert_eq!(
            heads(&step(&mut held, Some(wider))),
            [
                format!("a=d,d=i,i=4,p={p_there},q=2"),
                "a=t,f=32,s=2,v=2,i=4,q=2,m=0".to_string(),
                format!("a=p,U=1,i=4,p={p_there},c=6,r=3,q=2"),
            ],
            "a resize kept the copy fitted to the old cells"
        );
        assert_eq!(heads(&step(&mut held, None)), ["a=d,d=I,i=4,q=2"]);
        assert_eq!(held.len(), 0);

        // a copy too large for the frame: the old one stays placed while the
        // new one is built
        let large = picture(5, 1200, 1200, vec![0; 1200 * 1200 * 4]);
        let mut held = Transmitted::default();
        let sync = |held: &mut Transmitted, at: Rect| {
            let mut out = Vec::new();
            held.sync(
                &mut out,
                &mut Vec::new(),
                &[placed(&large, at)],
                None,
                || None,
            )
            .unwrap();
            String::from_utf8(out).unwrap()
        };
        let (big, smaller) = (Rect::new(0, 0, 200, 50), Rect::new(0, 0, 190, 48));
        let _ = sync(&mut held, big);
        held.wait_for_builds();
        assert!(sync(&mut held, big).contains("a=t,"));
        let building = sync(&mut held, smaller);
        assert!(!building.contains("a=t,"), "{building:?}");
        assert!(!building.contains("d=I"), "{building:?}");
        assert!(building.contains("a=p,U=1,i=5,"), "{building:?}");
        held.wait_for_builds();
        assert!(held.ready());
        let built = sync(&mut held, smaller);
        assert!(built.contains("a=t,f=32,s=960,v=960,i=5,"), "{built:?}");
        assert!(built.contains("a=p,U=1,i=5,"), "{built:?}");
    }

    thread_local! {
        /// How many scaled copies this test thread's spawners were asked to
        /// start.
        static SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// A spawner the host refuses.
    fn refused(_: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        SPAWNS.set(SPAWNS.get() + 1);
        Err(std::io::Error::other("no more threads"))
    }

    /// A spawner whose thread panics before its job hands anything over.
    fn panicking(job: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        SPAWNS.set(SPAWNS.get() + 1);
        std::thread::spawn(move || {
            let _job = job;
            panic!("the scaler fails");
        });
        Ok(())
    }

    #[test]
    fn a_copy_whose_thread_cannot_start_or_panics_is_tried_once_left_unsent_and_logged_once() {
        let image = picture(1, 1200, 1200, vec![0; 1200 * 1200 * 4]);
        let shown = [at(&image, 200, 50)];
        for spawn in [refused as Spawner, panicking] {
            let mut held = Transmitted {
                spawn,
                ..Transmitted::default()
            };
            SPAWNS.set(0);
            let mut logged = 0;
            for _ in 0..3 {
                let mut out = Vec::new();
                held.sync(&mut out, &mut Vec::new(), &shown, None, || None)
                    .unwrap();
                held.wait_for_builds();
                assert!(!held.ready());
                assert!(out.is_empty(), "the frame scaled the picture itself");
                assert_eq!(held.len(), 0);
                logged += usize::from(held.take_failure().is_some());
            }
            assert_eq!(SPAWNS.get(), 1, "a copy that failed was tried again");
            assert_eq!(logged, 1, "the failure was logged {logged} times");
        }
    }

    #[test]
    fn one_picture_in_two_places_is_sent_once_placed_twice_and_deleted_once() {
        let image = picture(4, 2, 2, vec![9; 16]);
        let left = Rect::new(0, 0, 4, 2);
        let right = Rect::new(10, 3, 6, 3);
        let both = [placed(&image, left), placed(&image, right)];
        let mut held = Transmitted::default();
        let mut out = Vec::new();
        held.sync(&mut out, &mut Vec::new(), &both, None, || None)
            .unwrap();
        let out = String::from_utf8(out).unwrap();
        let sent = commands(&out);
        let heads: Vec<&str> = sent.iter().map(|c| c.split(';').next().unwrap()).collect();
        let (p_left, p_right) = (placement_id(left), placement_id(right));
        assert_ne!(p_left, p_right);
        assert_eq!(
            heads,
            [
                "a=t,f=32,s=2,v=2,i=4,q=2,m=0".to_string(),
                format!("a=p,U=1,i=4,p={p_left},c=4,r=2,q=2"),
                format!("a=p,U=1,i=4,p={p_right},c=6,r=3,q=2"),
            ]
        );
        let step = |held: &mut Transmitted, shown: &[Shown]| {
            let mut out = Vec::new();
            held.sync(&mut out, &mut Vec::new(), shown, None, || None)
                .unwrap();
            String::from_utf8(out).unwrap()
        };
        let one = step(&mut held, &both[..1]);
        assert_eq!(commands(&one), [format!("a=d,d=i,i=4,p={p_right},q=2")]);
        let again = step(&mut held, &both);
        assert_eq!(
            commands(&again),
            [format!("a=p,U=1,i=4,p={p_right},c=6,r=3,q=2")],
            "a picture already held is placed and not sent again"
        );
        assert_eq!(commands(&step(&mut held, &[])), ["a=d,d=I,i=4,q=2"]);
        assert_eq!(held.len(), 0);
    }

    #[test]
    fn a_frame_that_carried_a_picture_gives_its_buffer_back() {
        let mut model = viewer(true, 1, 6);
        let image = DecodedImage {
            id: 8,
            width: 400,
            height: 300,
            rgba: Arc::new(vec![120; 400 * 300 * 4]),
        };
        let viewer = state(&mut model);
        assert!(viewer.decoded(viewer.generation(), Ok(Arc::new(image))));
        let mut term = Term::frame_probe(model.caps);
        let plain = Model::with_term_size(30, 12);
        term.queue_frame(&plain, &view_surface::render(&plain), &GridDamage::full())
            .unwrap();
        let plain_len = term.frame_buf.borrow().len();
        term.frame_written(Instant::now());
        term.queue_frame(&model, &view_surface::render(&model), &GridDamage::full())
            .unwrap();
        let picture_len = term.frame_buf.borrow().len();
        assert!(picture_len > 4 * plain_len, "{picture_len} {plain_len}");
        term.frame_written(Instant::now());
        let capacity = term.frame_buf.borrow().capacity();
        assert!(
            capacity <= plain_len,
            "the buffer kept {capacity} bytes after a {picture_len} byte picture"
        );
    }

    /// Frame `seq` of live stream 66, a `width` by `height` picture whose
    /// every byte is `fill`, shown at `cols` by `rows` cells.
    fn live_shown(seq: u64, fill: u8, (width, height): (u32, u32), cols: u16, rows: u16) -> Shown {
        let image = picture(
            5000 + u32::from(fill),
            width,
            height,
            vec![fill; (width * height * 4) as usize],
        );
        Shown {
            id: 66,
            seq: Some(seq),
            image,
            area: Rect::new(0, 0, cols, rows),
        }
    }

    thread_local! {
        /// The jobs [`deferred`] was handed and has not run.
        static DEFERRED: std::cell::RefCell<Vec<Box<dyn FnOnce() + Send>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// A spawner whose jobs wait until the test runs them, a scale slower
    /// than any number of frames.
    fn deferred(job: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        DEFERRED.with(|jobs| jobs.borrow_mut().push(job));
        Ok(())
    }

    /// Runs every job [`deferred`] holds, answering how many there were.
    fn run_deferred() -> usize {
        let jobs = DEFERRED.with(|jobs| std::mem::take(&mut *jobs.borrow_mut()));
        let count = jobs.len();
        for job in jobs {
            job();
        }
        count
    }

    /// A spawner that runs its job before it returns.
    fn inline(job: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        job();
        Ok(())
    }

    /// One pass of `held` over `shown`, ten by twenty pixel cells, on the
    /// direct medium or into `files`: the cells' write and the pictures'.
    fn pass(
        held: &mut Transmitted,
        shown: &[Shown],
        files: Option<&std::path::Path>,
    ) -> (String, String) {
        let (mut out, mut later) = (Vec::new(), Vec::new());
        held.sync(&mut out, &mut later, shown, files, || Some((10, 20)))
            .unwrap();
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(later).unwrap(),
        )
    }

    #[test]
    fn live_frames_advancing_faster_than_their_scale_still_reach_the_terminal() {
        let mut held = Transmitted {
            spawn: deferred,
            ..Transmitted::default()
        };
        run_deferred();
        let mut sent = Vec::new();
        for seq in 1..=12 {
            let shown = [live_shown(seq, u8::try_from(seq).unwrap(), (64, 32), 2, 1)];
            let (cells, pictures) = pass(&mut held, &shown, None);
            assert!(
                !cells.contains("a=t"),
                "frame {seq} scaled on the loop: {cells:?}"
            );
            if pictures.contains("a=t,") {
                sent.push(seq);
            }
            // the scale takes three frames
            if seq % 3 == 0 {
                assert!(run_deferred() <= 1, "more than one scale in flight");
                assert!(held.ready(), "a finished scale owes no frame");
            }
        }
        assert_eq!(
            sent,
            [4, 7, 10],
            "every finished scale is sent by the next frame, and the newest frame starts next"
        );
    }

    #[test]
    fn a_failed_scale_is_remembered_for_its_frame_and_the_next_frame_is_tried() {
        let mut held = Transmitted {
            spawn: refused,
            ..Transmitted::default()
        };
        SPAWNS.set(0);
        for _ in 0..2 {
            pass(&mut held, &[live_shown(1, 1, (64, 32), 2, 1)], None);
        }
        assert_eq!(
            SPAWNS.get(),
            1,
            "a frame whose scale failed was tried again"
        );
        pass(&mut held, &[live_shown(2, 2, (64, 32), 2, 1)], None);
        assert_eq!(SPAWNS.get(), 2, "one failed scale stopped the stream");
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a live frame's seq was reused for other pixels")]
    fn a_reused_seq_with_other_pixels_trips_an_assertion() {
        let mut held = Transmitted::default();
        pass(&mut held, &[live_shown(1, 1, (2, 2), 2, 1)], None);
        pass(&mut held, &[live_shown(1, 2, (2, 2), 2, 1)], None);
    }

    #[test]
    fn a_live_frame_on_the_direct_medium_stays_under_its_base64_budget() {
        let mut held = Transmitted {
            spawn: inline,
            ..Transmitted::default()
        };
        let shown = [live_shown(1, 7, (2000, 1000), 200, 60)];
        pass(&mut held, &shown, None);
        let (_, pictures) = pass(&mut held, &[live_shown(2, 8, (2000, 1000), 200, 60)], None);
        let commands = commands(&pictures);
        let head = commands
            .iter()
            .find_map(|command| command.strip_prefix("a=t,f=32,"))
            .unwrap_or_else(|| panic!("no frame was sent: {pictures:?}"));
        let size: Vec<u32> = head
            .split(',')
            .take(2)
            .map(|field| field[2..].parse().unwrap())
            .collect();
        let pixels = u64::from(size[0]) * u64::from(size[1]);
        assert!(pixels <= live::MAX_LIVE_PIXELS, "{size:?}");
        assert!(
            pixels * 2 > live::MAX_LIVE_PIXELS,
            "{size:?} is coarser than the cap needs"
        );
        assert_eq!(size[0] / size[1], 2, "{size:?} lost the picture's shape");
        let base64: usize = commands
            .iter()
            .filter_map(|command| command.split_once(';'))
            .map(|(_, payload)| payload.len())
            .sum();
        assert!(
            u64::try_from(base64).unwrap() <= view_core::model::LIVE_BASE64_BUDGET,
            "{base64} bytes of base64"
        );
    }

    #[test]
    fn the_live_pictures_buffer_keeps_its_size_across_frames() {
        let mut model = Model::with_term_size(30, 12);
        model.caps = TermCaps::default().with_kitty_graphics(true);
        let mut term = Term::frame_probe(model.caps);
        let mut written = Vec::new();
        for seq in 1..=3 {
            let surface = live(true, seq, u8::try_from(seq).unwrap(), live_at()).1;
            term.queue_frame(&model, &surface, &GridDamage::default())
                .unwrap();
            let len = term.live_buf.len();
            assert!(len > 0, "frame {seq} sent no picture");
            term.write_frame(&mut written).unwrap();
            assert!(term.live_buf.is_empty());
            assert!(
                term.live_buf.capacity() >= len,
                "the pictures' buffer gave back its {len} bytes"
            );
        }
    }

    #[test]
    fn a_live_frame_on_the_file_medium_names_a_file_the_terminal_reads_and_none_outlives_it() {
        let scratch = view_test_support::ScratchDir::new("live-files").unwrap();
        let dir = scratch.path();
        let files = || -> Vec<std::path::PathBuf> {
            let mut files: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            files.sort();
            files
        };
        let mut held = Transmitted {
            spawn: inline,
            ..Transmitted::default()
        };
        let first = [live_shown(1, 9, (2, 2), 2, 1)];
        let (cells, pictures) = pass(&mut held, &first, Some(dir));
        let written = files();
        assert_eq!(written.len(), 1, "{written:?}");
        let path = &written[0];
        assert!(
            path.to_string_lossy().contains("tty-graphics-protocol"),
            "the terminal deletes no file without the mark: {path:?}"
        );
        assert_eq!(std::fs::read(path).unwrap(), vec![9; 16]);
        let named = String::from_utf8(base64(path.as_os_str().as_encoded_bytes())).unwrap();
        assert!(cells.is_empty(), "{cells:?}");
        assert_eq!(
            pictures,
            format!(
                "\x1b_Ga=t,f=32,s=2,v=2,i=66,t=t,q=2;{named}\x1b\\\
                 \x1b_Ga=p,U=1,i=66,p=1,c=2,r=1,q=2\x1b\\"
            ),
            "the tty write is the escape naming the file"
        );
        let (_, again) = pass(&mut held, &first, Some(dir));
        assert!(again.is_empty(), "the frame was sent twice: {again:?}");
        for seq in 2..=12 {
            pass(&mut held, &[live_shown(seq, 9, (2, 2), 2, 1)], Some(dir));
            // the frame written last retires the oldest file, and the next
            // frame's build removes it
            assert_eq!(
                files().len(),
                usize::try_from(seq).unwrap().min(live::FILES_KEPT + 1),
                "frame {seq}: {:?}",
                files()
            );
        }
        pass(&mut held, &[], Some(dir));
        assert_eq!(
            files(),
            Vec::<std::path::PathBuf>::new(),
            "the stream ended and left files"
        );
        pass(&mut held, &[live_shown(13, 9, (2, 2), 2, 1)], Some(dir));
        held.release(&mut Vec::new()).unwrap();
        assert_eq!(
            files(),
            Vec::<std::path::PathBuf>::new(),
            "a release left files"
        );
        pass(&mut held, &[live_shown(14, 9, (2, 2), 2, 1)], Some(dir));
        held.end_streams();
        assert_eq!(
            files(),
            Vec::<std::path::PathBuf>::new(),
            "the restore an exit makes left files"
        );
        pass(&mut held, &[live_shown(15, 9, (2, 2), 2, 1)], Some(dir));
        drop(held);
        assert_eq!(files(), Vec::<std::path::PathBuf>::new(), "exit left files");
    }
}
