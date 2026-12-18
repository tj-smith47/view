//! Live pictures: a stream's frames, each sent under the stream's one id in
//! place of the frame before it. A frame is scaled on a thread of its own,
//! one at a time per stream, and its bytes are written after the cells of
//! the frame that shows it: by temporary file where the terminal reads this
//! machine's files, and inline under
//! [`LIVE_BASE64_BUDGET`](view_core::model::LIVE_BASE64_BUDGET) where it
//! does not.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};

use view_core::model::DecodedImage;

use super::{fitted, transmit, Build, Held, Progress, Shown, Spawner, Transmitted, ASSUMED_CELL};

pub(super) use view_core::model::MAX_LIVE_PIXELS;

/// How many of a stream's frame files are left for the terminal to read.
/// A terminal reads its input in order, so a file this many frames old has
/// been read by any terminal that reads them at all, and a terminal that
/// reads none leaves no more than this many behind.
pub(super) const FILES_KEPT: usize = 4;

/// What is logged when a live frame could not be scaled or written.
const FRAME_FAILED: &str =
    "a live picture's frame could not be scaled or written, and it was not sent";

/// A live frame's pixels, scaled for the cells they were built for.
#[derive(Debug)]
pub(super) struct Frame {
    seq: u64,
    cells: (u16, u16),
    width: u32,
    height: u32,
    /// The picture the frame was scaled from.
    source: Arc<DecodedImage>,
    pixels: Pixels,
}

/// Where a [`Frame`]'s pixels are.
#[derive(Debug)]
enum Pixels {
    Inline(Arc<Vec<u8>>),
    /// A temporary file, until the frame is written and the path is handed
    /// to the stream's list of files.
    File(Option<PathBuf>),
}

impl Drop for Frame {
    fn drop(&mut self) {
        if let Pixels::File(Some(path)) = &self.pixels {
            // a frame overtaken before it was written leaves no file
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Frame {
    /// The seq it shows and the cells it was scaled for.
    fn shows(&self) -> ((u16, u16), u64) {
        (self.cells, self.seq)
    }
}

/// A frame being built for a stream, with the seq it shows.
#[derive(Debug)]
struct LiveBuild {
    seq: u64,
    build: Build<Frame>,
}

/// Frame files the terminal has had time to read, removed when this is
/// dropped: on the thread of the next frame's build, so the paint thread
/// that writes frames makes no file system call for them.
#[derive(Debug, Default)]
struct Retired(Vec<PathBuf>);

impl Drop for Retired {
    fn drop(&mut self) {
        for path in self.0.drain(..) {
            // a terminal that read it deleted it already
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The streams' frames being built, the frames whose build failed, the
/// files each stream has written, and those old enough to remove.
#[derive(Debug, Default)]
pub(super) struct Streams {
    builds: HashMap<u32, LiveBuild>,
    failed: HashSet<(u32, u64, (u16, u16))>,
    files: HashMap<u32, VecDeque<PathBuf>>,
    retired: Retired,
}

/// What [`Streams::poll`] found: a frame to write, and why a frame failed.
pub(super) struct Polled {
    pub(super) frame: Option<Frame>,
    pub(super) failure: Option<String>,
}

impl Streams {
    /// Forgets every stream `shown` no longer shows: its build is dropped,
    /// and its thread's frame with it, and its files are removed. A failed
    /// frame is forgotten once its stream shows another.
    pub(super) fn retain_shown(&mut self, shown: &[Shown]) {
        let showing = |id: u32| shown.iter().any(|s| s.id == id && s.seq.is_some());
        self.builds.retain(|&id, _| showing(id));
        self.failed.retain(|&(id, seq, cells)| {
            shown
                .iter()
                .any(|s| s.id == id && s.seq == Some(seq) && (s.area.width, s.area.height) == cells)
        });
        let ended: Vec<u32> = self
            .files
            .keys()
            .copied()
            .filter(|&id| !showing(id))
            .collect();
        for id in ended {
            self.end(id);
        }
    }

    /// The newest frame of `picture`'s stream ready to write, given that the
    /// terminal holds `held` (its cells and seq), and the next build started
    /// when the terminal is still behind. One build per stream runs at a
    /// time and is kept to its end; once it is done the frame shown then is
    /// the one built next. `cell_px` is asked only when a build starts.
    pub(super) fn poll(
        &mut self,
        picture: &Shown,
        held: Option<((u16, u16), u64)>,
        files: Option<&Path>,
        spawn: Spawner,
        cell_px: impl Fn() -> (u32, u32),
    ) -> Polled {
        let id = picture.id;
        let Some(seq) = picture.seq else {
            return Polled {
                frame: None,
                failure: None,
            };
        };
        let cells = (picture.area.width, picture.area.height);
        let mut frame = None;
        let mut failure = None;
        if let Some(live) = self.builds.get_mut(&id) {
            match live.build.progress() {
                Progress::Running => {
                    return Polled {
                        frame: None,
                        failure: None,
                    }
                }
                Progress::Built => {
                    frame = self.builds.remove(&id).and_then(|live| live.build.built)
                }
                Progress::Failed => {
                    if let Some(live) = self.builds.remove(&id) {
                        self.failed.insert((id, live.seq, live.build.cells));
                    }
                    failure = Some(FRAME_FAILED.to_owned());
                }
            }
        }
        let holds = frame.as_ref().map(Frame::shows).or(held);
        if holds != Some((cells, seq)) && !self.failed.contains(&(id, seq, cells)) {
            match self.start(picture, seq, cells, files, spawn, &cell_px) {
                // the newest frame goes; one overtaken in the same pass
                // removes its own file as it drops
                Ok(Some(newer)) => frame = Some(newer),
                Ok(None) => {}
                Err(why) => {
                    self.failed.insert((id, seq, cells));
                    failure = Some(why);
                }
            }
        }
        Polled { frame, failure }
    }

    /// Starts building frame `seq` of `picture` for `cells`, answering the
    /// frame at once when it needs no thread (pixels already the size they
    /// are sent at, on the direct medium) or its thread finished before
    /// this call looked.
    fn start(
        &mut self,
        picture: &Shown,
        seq: u64,
        cells: (u16, u16),
        files: Option<&Path>,
        spawn: Spawner,
        cell_px: &impl Fn() -> (u32, u32),
    ) -> Result<Option<Frame>, String> {
        let source = Arc::clone(&picture.image);
        let (width, height) = live_size(&source, cells, cell_px(), files.is_none());
        let as_is = (width, height) == (source.width, source.height);
        if as_is && files.is_none() {
            return Ok(Some(Frame {
                seq,
                cells,
                width,
                height,
                pixels: Pixels::Inline(Arc::clone(&source.rgba)),
                source,
            }));
        }
        let path = files.map(|dir| dir.join(frame_file_name(picture.id, seq)));
        let (tx, bitmap) = mpsc::sync_channel(1);
        let retired = std::mem::take(&mut self.retired);
        let job = move || {
            drop(retired);
            let rgba = if as_is {
                Arc::clone(&source.rgba)
            } else {
                Arc::new(crate::paint::image::resample(&source, width, height))
            };
            let pixels = match path {
                None => Pixels::Inline(rgba),
                Some(path) => match write_frame_file(&path, &rgba) {
                    Ok(()) => Pixels::File(Some(path)),
                    Err(_) => {
                        let _ = std::fs::remove_file(&path);
                        return;
                    }
                },
            };
            // a stream that ended meanwhile drops the frame, and its file
            let _ = tx.send(Frame {
                seq,
                cells,
                width,
                height,
                source,
                pixels,
            });
        };
        spawn(Box::new(job)).map_err(|err| {
            format!("a live picture's frame could not be started, and it was not sent: {err}")
        })?;
        let mut build = Build::new(cells, bitmap);
        if let Progress::Built = build.progress() {
            return Ok(build.built);
        }
        self.builds.insert(picture.id, LiveBuild { seq, build });
        Ok(None)
    }

    /// Whether a frame finished building since the last call, each once,
    /// and why one failed, for the session's log.
    pub(super) fn ready(&mut self) -> (bool, Option<String>) {
        let mut ready = false;
        let mut failed = Vec::new();
        self.builds.retain(|&id, live| match live.build.progress() {
            Progress::Running => true,
            Progress::Built => {
                ready |= !std::mem::replace(&mut live.build.reported, true);
                true
            }
            Progress::Failed => {
                failed.push((id, live.seq, live.build.cells));
                false
            }
        });
        let failure = (!failed.is_empty()).then(|| FRAME_FAILED.to_owned());
        self.failed.extend(failed);
        (ready, failure)
    }

    /// Blocks until every frame being built has been handed over or its
    /// thread has ended without one.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn wait_for_builds(&mut self) {
        for live in self.builds.values_mut() {
            if live.build.built.is_none() {
                live.build.built = live.build.bitmap.recv().ok();
            }
        }
    }

    /// Whether a frame is still being built.
    pub(super) fn running(&self) -> bool {
        self.builds.values().any(|live| live.build.built.is_none())
    }

    /// Writes `frame` of stream `id` to `out`.
    ///
    /// The form is a same-id transmission. The protocol says "When
    /// re-transmitting image data for a specific id, the existing image and
    /// all its placements must be deleted" and "The new data replaces the
    /// old image data but is not actually displayed until a placement for it
    /// is created", so the caller places the picture again after it, in the
    /// same bracket. The cells that name the picture are untouched, since a
    /// placeholder names an image id and a placement id and neither changes.
    ///
    /// # Errors
    ///
    /// Returns the error `out` fails a write with.
    pub(super) fn write<W: Write>(
        &mut self,
        out: &mut W,
        id: u32,
        mut frame: Frame,
    ) -> std::io::Result<()> {
        let (width, height) = (frame.width, frame.height);
        match &mut frame.pixels {
            Pixels::Inline(rgba) => transmit(out, id, width, height, rgba),
            Pixels::File(path) => {
                let Some(path) = path.take() else {
                    return Ok(());
                };
                let mut named = Vec::new();
                super::base64_into(path.as_os_str().as_encoded_bytes(), &mut named);
                write!(out, "\x1b_Ga=t,f=32,s={width},v={height},i={id},t=t,q=2;")?;
                out.write_all(&named)?;
                out.write_all(b"\x1b\\")?;
                let kept = self.files.entry(id).or_default();
                kept.push_back(path);
                while kept.len() > FILES_KEPT {
                    if let Some(read) = kept.pop_front() {
                        self.retired.0.push(read);
                    }
                }
                Ok(())
            }
        }
    }

    /// Forgets stream `id`, removing every file it wrote that the terminal
    /// left, and every file retired so far.
    fn end(&mut self, id: u32) {
        self.builds.remove(&id);
        self.retired = Retired::default();
        for path in self.files.remove(&id).unwrap_or_default() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Forgets every stream, removing every file left.
    pub(super) fn end_all(&mut self) {
        self.retired = Retired::default();
        let ids: Vec<u32> = self
            .files
            .keys()
            .chain(self.builds.keys())
            .copied()
            .collect();
        for id in ids {
            self.end(id);
        }
        self.failed.clear();
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        self.end_all();
    }
}

impl Transmitted {
    /// Brings live `picture`, at frame `seq`, in line on the terminal: the
    /// newest frame built for it goes to `later`, and the next build starts
    /// while the terminal is behind. Answers whether a frame was written,
    /// which deleted every placement of the copy before it.
    ///
    /// # Errors
    ///
    /// Returns the error `later` fails a write with.
    pub(super) fn sync_live(
        &mut self,
        later: &mut impl Write,
        picture: &Shown,
        seq: u64,
        files: Option<&Path>,
        cell_px: &impl Fn() -> Option<(u32, u32)>,
    ) -> std::io::Result<bool> {
        let cells = (picture.area.width, picture.area.height);
        let held = self.held.get(&picture.id);
        if let Some(held) = held.filter(|held| held.seq == Some(seq)) {
            debug_assert!(
                held.frame
                    .as_ref()
                    .is_none_or(|frame| Arc::ptr_eq(frame, &picture.image)),
                "a live frame's seq was reused for other pixels"
            );
        }
        let holds = held.and_then(|held| Some((held.cells, held.seq?)));
        if holds == Some((cells, seq)) {
            return Ok(false);
        }
        let cell = || cell_px().unwrap_or(ASSUMED_CELL);
        let polled = self.live.poll(picture, holds, files, self.spawn, cell);
        if let Some(why) = polled.failure {
            self.fail(why);
        }
        let Some(frame) = polled.frame else {
            return Ok(false);
        };
        let ((cells, seq), source) = (frame.shows(), Arc::clone(&frame.source));
        self.live.write(later, picture.id, frame)?;
        let held = Held {
            cells,
            seq: Some(seq),
            frame: Some(source),
            areas: Vec::new(),
            hidden: false,
        };
        self.held.insert(picture.id, held);
        Ok(true)
    }
}

/// The size a live frame of `image` is sent at for `cells`, one cell being
/// `cell` pixels: fitted as a still picture is, and with `capped` held to
/// [`MAX_LIVE_PIXELS`] with its shape kept.
fn live_size(
    image: &DecodedImage,
    cells: (u16, u16),
    cell: (u32, u32),
    capped: bool,
) -> (u32, u32) {
    let (width, height) = fitted(image, cells, cell);
    if capped {
        view_core::model::fit_pixels(width, height, MAX_LIVE_PIXELS)
    } else {
        (width, height)
    }
}

/// The name of the file frame `seq` of stream `id` is written to, which
/// carries the mark the protocol requires before a terminal deletes it.
fn frame_file_name(id: u32, seq: u64) -> String {
    format!(
        "view-{}-{}-{id}-{seq}",
        crate::tiers::PICTURE_FILE_MARK,
        std::process::id()
    )
}

/// Writes `rgba` to a new file at `path`, readable by this user alone.
///
/// Whatever sits under the name is removed first and the file is created
/// exclusively, so a symlink planted there is removed itself and never
/// followed.
fn write_frame_file(path: &Path, rgba: &[u8]) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(rgba)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use view_core::model::{LiveFrame, Model, TermCaps};
    use view_core::msg::{Effect, MediaCall, Msg};
    use view_core::native::media_view::MediaStatus;
    use view_core::native::open::MediaMode;
    use view_core::update::update;

    use super::*;

    /// A `width` by `height` terminal whose cell is `cell` pixels, showing
    /// pictures by file or inline, with the media tile open on a video and
    /// a frame of the size its run was asked for: the frame's pixels and
    /// the cells view-surface places it on.
    fn tile(width: u16, height: u16, cell: (u32, u32), files: bool) -> (DecodedImage, (u16, u16)) {
        let mut model = Model::with_term_size(width, height);
        model.caps = TermCaps::default()
            .with_kitty_graphics(true)
            .with_picture_files(files)
            .with_cell_px(Some(cell));
        model.open.media = true;
        model.open.media_mode = MediaMode::Pane;
        model.media_pane_available = true;
        let effects = update(
            &mut model,
            Msg::OpenPaths {
                paths: vec!["talk.mp4".into()],
            },
        );
        let (generation, (w, h)) = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Media(MediaCall::Start { generation, px, .. }) => Some((*generation, *px)),
                _ => None,
            })
            .expect("the video started no run");
        let mut status = MediaStatus::default();
        status.video = true;
        let _ = update(&mut model, Msg::MediaStatus { generation, status });
        let image = DecodedImage {
            id: 4242,
            width: w,
            height: h,
            rgba: Arc::new(vec![0; (w * h * 4) as usize]),
        };
        let frame = LiveFrame::new(4242, 1, Arc::new(image.clone()));
        let _ = update(&mut model, Msg::MediaFrame { generation, frame });
        let surface = view_surface::render(&model);
        let area = surface
            .layers
            .iter()
            .find(|layer| matches!(layer.kind, view_surface::LayerKind::Live(_)))
            .map(|layer| (layer.rect.width, layer.rect.height))
            .expect("the frame is not on screen");
        (image, area)
    }

    /// A frame file is this user's alone, and a symlink planted under its
    /// name is replaced and never written through.
    #[cfg(unix)]
    #[test]
    fn a_frame_file_is_private_and_follows_no_symlink() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = view_test_support::ScratchDir::new("live-frame-file").unwrap();
        let target = scratch.path().join("target");
        std::fs::write(&target, b"kept").unwrap();
        let name = scratch.path().join(frame_file_name(7, 3));
        std::os::unix::fs::symlink(&target, &name).unwrap();
        write_frame_file(&name, &[1, 2, 3, 4]).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");
        let meta = std::fs::symlink_metadata(&name).unwrap();
        assert!(meta.file_type().is_file(), "{meta:?}");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&name).unwrap(), [1, 2, 3, 4]);
    }

    /// On each medium the frame the player draws at the size the model asks
    /// for is sent as it is: no second scale on the terminal side, on a
    /// small tile and on one large enough that the medium's own bound holds
    /// the frame, and with a cell that is not twice as tall as it is wide.
    #[test]
    fn a_media_frame_at_the_size_the_model_asks_for_is_sent_as_it_is() {
        for files in [false, true] {
            for (width, height) in [(80, 24), (300, 90)] {
                for cell in [(9, 19), (10, 20), (8, 17)] {
                    let (image, cells) = tile(width, height, cell, files);
                    let sent = live_size(&image, cells, cell, !files);
                    assert_eq!(
                        sent,
                        (image.width, image.height),
                        "files {files}, {width}x{height}, cell {cell:?}: \
                         a frame of {}x{} on {cells:?} cells was scaled",
                        image.width,
                        image.height
                    );
                }
            }
        }
    }
}
