//! The pictures a terminal that speaks the kitty graphics protocol holds for
//! the placeholder cells on its screen: each one sent once, placed at the
//! cells it covers, and deleted once no cell shows it any more.
//!
//! Every command carries `q=2`, so the terminal answers none of them and no
//! frame waits on a reply.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;
use view_core::model::DecodedImage;

use crate::paint::image::placement_id;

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
const ASSUMED_CELL: (u32, u32) = (10, 20);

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
struct Build {
    cells: (u16, u16),
    bitmap: mpsc::Receiver<Bitmap>,
    built: Option<Bitmap>,
    reported: bool,
}

/// A picture the terminal holds: the cells its copy was fitted to, and the
/// areas of cells it is placed at.
#[derive(Debug)]
struct Held {
    cells: (u16, u16),
    areas: Vec<Rect>,
}

/// Where a [`Build`] stands.
enum Progress {
    Running,
    Built,
    Failed,
}

impl Build {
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

/// The pictures the terminal holds, by id, the scaled copies still being
/// built, the pictures whose copy for their cells could not be built, and
/// when the terminal is next owed a render.
#[derive(Debug)]
pub(super) struct Transmitted {
    held: HashMap<u32, Held>,
    building: HashMap<u32, Build>,
    failed: HashSet<(u32, (u16, u16))>,
    owed: bool,
    sent: bool,
    written_at: Option<Instant>,
    nudged: usize,
    failure: Option<String>,
    reported: bool,
    spawn: Spawner,
}

impl Default for Transmitted {
    fn default() -> Self {
        Self {
            held: HashMap::new(),
            building: HashMap::new(),
            failed: HashSet::new(),
            owed: false,
            sent: false,
            written_at: None,
            nudged: 0,
            failure: None,
            reported: false,
            spawn: spawn_scaler,
        }
    }
}

impl Transmitted {
    /// Writes to `out` what brings the terminal's pictures in line with
    /// `shown`, the pictures on screen this frame with the cells each
    /// covers: a delete for every placement no longer shown (the picture
    /// itself once none of its areas is), the transmission of every shown
    /// picture not held, or held for cells none of its areas has any more,
    /// whose pixels are ready, and a placement for every area not yet
    /// placed. A picture whose new copy is still being built stays placed
    /// with the copy the terminal holds. `cell_px` answers one cell's size in
    /// pixels when it is known, and is asked only when a picture is sent. A
    /// frame that sends a picture while the terminal held none owes the
    /// terminal a render once it has been written (see
    /// [`flushed`](Self::flushed)).
    ///
    /// # Errors
    ///
    /// Returns the error `out` fails a write with.
    pub(super) fn sync<W: Write>(
        &mut self,
        out: &mut W,
        shown: &[(Arc<DecodedImage>, Rect)],
        cell_px: impl Fn() -> Option<(u32, u32)>,
    ) -> std::io::Result<()> {
        let shown_at = |id: u32, cells: Option<(u16, u16)>| {
            shown.iter().any(|(image, at)| {
                image.id == id && cells.is_none_or(|cells| (at.width, at.height) == cells)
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
                let kept = shown.iter().any(|(image, at)| image.id == id && at == area);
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
        for (image, area) in shown {
            let current = self
                .held
                .get(&image.id)
                .is_some_and(|held| shown_at(image.id, Some(held.cells)));
            if !current {
                let cells = (area.width, area.height);
                if let Some((width, height, rgba)) = self.bitmap(image, cells, &cell_px) {
                    transmit(out, image.id, width, height, &rgba)?;
                    // the areas of the copy just replaced are placed again
                    // below, under the new one
                    let areas = Vec::new();
                    self.held.insert(image.id, Held { cells, areas });
                    self.sent = true;
                }
            }
            if let Some(held) = self.held.get_mut(&image.id) {
                if !held.areas.contains(area) {
                    place(out, image.id, *area)?;
                    held.areas.push(*area);
                }
            }
        }
        self.owed |= held_none && !self.held.is_empty();
        Ok(())
    }

    /// `image`'s pixels as sent for `cells`, or `None` while a scaled copy
    /// is still being built on its own thread, or when that thread could
    /// not be started or panicked, which is remembered for as long as the
    /// picture stays shown at those cells. The frame never scales a copy
    /// larger than [`INLINE_PIXELS`] itself.
    fn bitmap(
        &mut self,
        image: &Arc<DecodedImage>,
        cells: (u16, u16),
        cell_px: impl Fn() -> Option<(u32, u32)>,
    ) -> Option<Bitmap> {
        if let Some(build) = self.building.get_mut(&image.id) {
            match build.progress() {
                Progress::Running => return None,
                Progress::Built => {
                    return self
                        .building
                        .remove(&image.id)
                        .and_then(|build| build.built)
                }
                Progress::Failed => {
                    self.building.remove(&image.id);
                    self.failed.insert((image.id, cells));
                    self.fail(SCALER_PANICKED.to_owned());
                    return None;
                }
            }
        }
        if self.failed.contains(&(image.id, cells)) {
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
                let build = Build {
                    cells,
                    bitmap,
                    built: None,
                    reported: false,
                };
                self.building.insert(image.id, build);
            }
            Err(err) => {
                self.failed.insert((image.id, cells));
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

    /// Whether a scaled copy has finished building since the last call, and
    /// the next frame has a picture to send. Each copy is reported once,
    /// whether or not a frame has sent it yet. A copy whose thread panicked
    /// is dropped here.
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
        ready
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
        self.owed = false;
        self.written_at = None;
        self.building.clear();
        for id in std::mem::take(&mut self.held).into_keys() {
            delete(out, id, None)?;
        }
        Ok(())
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
    /// write, or `None` when nothing is owed.
    pub(super) fn settle_due(&self, now: Instant) -> Option<Duration> {
        let settle = self
            .next_nudge()
            .map(|at| at.saturating_duration_since(now));
        let build = self
            .building
            .values()
            .any(|build| build.built.is_none())
            .then_some(BUILD_POLL);
        match (settle, build) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (only, None) | (None, only) => only,
        }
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
            out.write_all(NUDGE)?;
            out.flush()?;
        }
        Ok(())
    }

    /// How many pictures the terminal holds.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.held.len()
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

/// Starts `job` on a thread of its own.
fn spawn_scaler(job: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("view-picture-scale".into())
        .spawn(job)
        .map(drop)
}

/// One cell's size in pixels, as the terminal reports it.
pub(super) fn cell_pixels() -> Option<(u32, u32)> {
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
/// at most [`CHUNK`] base64 bytes each.
fn transmit<W: Write>(
    out: &mut W,
    id: u32,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> std::io::Result<()> {
    let data = base64(rgba);
    let mut chunks = data.chunks(CHUNK).peekable();
    let mut first = true;
    while let Some(chunk) = chunks.next() {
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
        out.write_all(chunk)?;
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

/// `bytes` in standard base64 with padding.
fn base64(bytes: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let n = group
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &byte)| n | (u32::from(byte) << (16 - 8 * i)));
        for i in 0..4 {
            out.push(if i <= group.len() {
                ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]
            } else {
                b'='
            });
        }
    }
    out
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
    fn at(image: &Arc<DecodedImage>, cols: u16, rows: u16) -> (Arc<DecodedImage>, Rect) {
        (Arc::clone(image), Rect::new(0, 0, cols, rows))
    }

    /// The size and RGBA bytes `shown` sends once every build is done,
    /// with no cell size reported.
    fn sent(shown: &[(Arc<DecodedImage>, Rect)]) -> Vec<(String, usize)> {
        let mut held = Transmitted::default();
        let mut out = Vec::new();
        held.sync(&mut out, shown, || None).unwrap();
        held.wait_for_builds();
        assert_eq!(held.ready(), !held.building.is_empty());
        held.sync(&mut out, shown, || None).unwrap();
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
        held.sync(&mut out, &full_screen, || None).unwrap();
        assert!(out.is_empty() && held.building.len() == 1, "{out:?}");
        assert_eq!(held.settle_due(Instant::now()), Some(BUILD_POLL));
        held.wait_for_builds();
        assert!(held.ready());
        held.sync(&mut out, &full_screen, || None).unwrap();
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
            let shown: Vec<_> = area
                .map(|at| (Arc::clone(&image), at))
                .into_iter()
                .collect();
            let mut out = Vec::new();
            held.sync(&mut out, &shown, || None).unwrap();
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
            held.sync(&mut out, &[(Arc::clone(&large), at)], || None)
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
                held.sync(&mut out, &shown, || None).unwrap();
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
        let both = [(Arc::clone(&image), left), (Arc::clone(&image), right)];
        let mut held = Transmitted::default();
        let mut out = Vec::new();
        held.sync(&mut out, &both, || None).unwrap();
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
        let step = |held: &mut Transmitted, shown: &[(Arc<DecodedImage>, Rect)]| {
            let mut out = Vec::new();
            held.sync(&mut out, shown, || None).unwrap();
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
}
