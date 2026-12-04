//! Decodes a PNG, JPEG, GIF or WebP file to 8-bit RGBA, off the paint loop.
//!
//! A file over [`MAX_FILE_BYTES`], or a header naming a side over
//! [`MAX_SIDE`] or more pixels than its format's area limit, is refused
//! before the pixels are allocated. A GIF gives its first frame, drawn onto
//! its logical screen, and an animated PNG or WebP gives its first frame
//! too, decoded without the frames after it. A picture larger than [`FIT`]
//! on either side is box-filtered down to fit inside `FIT` x `FIT`.
//!
//! A PNG or a GIF is decoded one row at a time, and a cancel is seen at the
//! next row. The JPEG and WebP decoders cannot be interrupted once started,
//! so the area limits bound both the memory and the time one of them takes.
//!
//! The area limits hold one decode under 512 MiB with a file at
//! [`MAX_FILE_BYTES`] held beside it. The peak resident memory of a decode at
//! its format's limit, with a file of under 2 MiB, measured on Linux:
//!
//! | picture | limit | peak |
//! |---|---|---|
//! | PNG, interlaced or not | [`MAX_AREA`] | 269 MiB |
//! | GIF | [`MAX_AREA`] | 269 MiB |
//! | JPEG, baseline | [`MAX_AREA_JPEG`] | 237 MiB |
//! | JPEG, progressive | [`MAX_AREA_JPEG`] | 397 MiB |
//! | WebP, lossless | [`MAX_AREA`] | 269 MiB |
//! | WebP, lossy | [`MAX_AREA`] | 291 MiB |
//! | WebP, lossy with alpha | [`MAX_AREA_WEBP_LOSSY_ALPHA`] | 423 MiB |
//! | WebP, animated, lossy with alpha | [`MAX_AREA_WEBP_LOSSY_ALPHA`] | 423 MiB |
//! | WebP, animated, lossy or lossless | [`MAX_AREA`] | 291 MiB |

use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use view_core::model::DecodedImage;

mod cache;
pub use cache::PictureCache;

/// The largest file read, in bytes.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// The largest width or height a header may name.
pub const MAX_SIDE: u32 = 16384;
/// The most pixels a header may name: 256 MiB once decoded to RGBA.
pub const MAX_AREA: u64 = 64 * 1024 * 1024;
/// The most pixels a JPEG header may name. A progressive JPEG holds its
/// coefficients beside its pixels. This holds a 50-megapixel camera photo.
pub const MAX_AREA_JPEG: u64 = 56 * 1024 * 1024;
/// The most pixels a lossy WebP with an alpha channel may name. Its alpha
/// plane is decoded through a full-size buffer of its own.
pub const MAX_AREA_WEBP_LOSSY_ALPHA: u64 = 40 * 1024 * 1024;
/// The largest frame a stream hands over, in bytes: the size of a
/// [`MAX_AREA_STREAM`] frame's own RGBA, which no camera or screen JPEG of
/// that area reaches.
pub const MAX_STREAM_FRAME_BYTES: u64 = MAX_AREA_STREAM * 4;
/// The most pixels a stream frame's header may name: 3840 by 2160.
pub const MAX_AREA_STREAM: u64 = 3840 * 2160;
/// The largest width or height a decoded picture is given.
pub const FIT: u32 = 1600;

const READ_CHUNK: usize = 64 * 1024;

/// Why a picture could not be decoded.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DecodeError {
    #[error("the picture is too large to show")]
    TooLarge,
    #[error("not a PNG, JPEG, GIF or WebP picture")]
    Unsupported,
    #[error("the picture is damaged: {0}")]
    Malformed(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("the decode was cancelled")]
    Cancelled,
}

/// Decodes the picture at `path`. `cancelled` is asked between chunks of the
/// file read, between rows of a PNG or a GIF, once before a JPEG or WebP
/// decoder runs, and between rows of the widening to RGBA and of the
/// downscale; once it answers true the decode stops.
///
/// # Errors
///
/// [`DecodeError::TooLarge`] for a file or a header past the limits above,
/// [`DecodeError::Unsupported`] for a file in no format this reads,
/// [`DecodeError::Malformed`] for a damaged one, including one a decoder
/// panicked on, [`DecodeError::Io`] for a path that names no readable
/// regular file, and [`DecodeError::Cancelled`] once `cancelled` answers
/// true.
pub fn decode(path: &Path, cancelled: impl Fn() -> bool) -> Result<DecodedImage, DecodeError> {
    open(path)?.decode(cancelled)
}

/// What a file was read at: its length and modification time and, on unix,
/// its inode and status-change time, all from the one `fstat` of the open
/// file. Two reads of one unchanged file give the same stamp.
///
/// On unix every write moves the status-change time, which no writer can
/// set, so a same-length rewrite that keeps the old modification time
/// (`cp -p`, `touch -r`, `tar -x`) gives a new stamp. Elsewhere such a
/// rewrite, or one inside the file system's modification-time granularity,
/// keeps the old stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            inode: meta.ino(),
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }

    /// Whether the file changed after `other` was read: the status-change
    /// time on unix, which every stamp carries, and the modification time
    /// elsewhere, where a stamp with no time to compare reads as the later
    /// one.
    fn later_than(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.changed > other.changed
        }
        #[cfg(not(unix))]
        {
            match (self.modified, other.modified) {
                (Some(this), Some(that)) => this > that,
                _ => true,
            }
        }
    }

    /// A stamp of `len` bytes changed `at` seconds after the epoch.
    #[cfg(test)]
    fn at(len: u64, at: u64) -> Self {
        Self {
            len,
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at)),
            #[cfg(unix)]
            inode: 1,
            #[cfg(unix)]
            changed: (i64::try_from(at).unwrap_or(i64::MAX), 0),
        }
    }
}

/// A picture file opened for decoding, with the [`Stamp`] it was opened at.
pub struct Opened {
    file: std::fs::File,
    stamp: Stamp,
}

/// Opens the picture at `path` and reads its [`Stamp`] from the open file.
///
/// # Errors
///
/// [`DecodeError::Io`] for a path that names no readable regular file.
pub fn open(path: &Path) -> Result<Opened, DecodeError> {
    let file = crate::picker::preview::open_regular_file(path)?;
    let meta = file.metadata()?;
    Ok(Opened {
        stamp: Stamp::of(&meta),
        file,
    })
}

/// The picture at `path`, from `cache` when the file's [`Stamp`] matches
/// the one it was kept under, and otherwise decoded and kept. `exclusive`
/// is entered after a miss and held through the decode, and the cache is
/// asked again inside it, so a decode another caller finished while this
/// one waited is not repeated.
///
/// # Errors
///
/// As [`decode`].
pub fn decode_cached<G>(
    path: &Path,
    cache: &std::sync::Mutex<PictureCache>,
    exclusive: impl FnOnce() -> G,
    cancelled: impl Fn() -> bool,
) -> Result<Arc<DecodedImage>, DecodeError> {
    let opened = open(path)?;
    let stamp = opened.stamp();
    let kept = || {
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path, stamp)
    };
    if let Some(image) = kept() {
        return Ok(image);
    }
    let _exclusive = exclusive();
    if let Some(image) = kept() {
        return Ok(image);
    }
    let image = Arc::new(opened.decode(cancelled)?);
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .put(path, stamp, Arc::clone(&image));
    Ok(image)
}

impl Opened {
    /// The [`Stamp`] the file was opened at.
    #[must_use]
    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// Decodes the file, as [`decode`] does.
    ///
    /// # Errors
    ///
    /// As [`decode`].
    pub fn decode(self, cancelled: impl Fn() -> bool) -> Result<DecodedImage, DecodeError> {
        let mut bytes = read_bounded(self.file, self.stamp.len, &cancelled)?;
        let format = sniff(&bytes).ok_or(DecodeError::Unsupported)?;
        finish(next_id(&NEXT_ID), &cancelled, || match format {
            Format::Png => png_rgba(&bytes, &cancelled),
            Format::Jpeg => jpeg_rgba(&bytes, MAX_AREA_JPEG, &cancelled),
            Format::Gif => gif_rgba(&bytes, &cancelled),
            Format::Webp => webp_rgba(&mut bytes, &cancelled),
        })
    }
}

/// Decodes a JPEG held in memory, a frame a stream handed over, as picture
/// `id`, the stream's own (see [`fresh_id`]), within
/// [`MAX_STREAM_FRAME_BYTES`] and [`MAX_AREA_STREAM`]. `cancelled` is asked
/// as [`decode`] asks it.
///
/// # Errors
///
/// [`DecodeError::TooLarge`] for bytes or a header past those limits,
/// [`DecodeError::Malformed`] for a damaged frame, including one the
/// decoder panicked on, [`DecodeError::Unsupported`] for a colour space
/// that cannot be widened to RGBA, and [`DecodeError::Cancelled`] once
/// `cancelled` answers true.
pub fn decode_jpeg_bytes(
    id: u32,
    bytes: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<DecodedImage, DecodeError> {
    if bytes.len() as u64 > MAX_STREAM_FRAME_BYTES {
        return Err(DecodeError::TooLarge);
    }
    finish(id, &cancelled, || {
        jpeg_rgba(bytes, MAX_AREA_STREAM, &cancelled)
    })
}

/// Runs `decoder`, fits what it produced to [`FIT`] and names it `id`. A
/// decoder crate that panics on hostile bytes still gets an answer back to
/// the person waiting for the picture.
fn finish(
    id: u32,
    cancelled: &impl Fn() -> bool,
    decoder: impl FnOnce() -> Result<Pixels, DecodeError>,
) -> Result<DecodedImage, DecodeError> {
    let decoded = {
        let _decoding = Decoding::enter();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(decoder))
    };
    let decoded = decoded.map_err(|_| DecodeError::Malformed("the decoder failed".into()))?;
    let (width, height, rgba) = decoded?;
    let (width, height, rgba) = fit(width, height, rgba, cancelled)?;
    Ok(DecodedImage {
        id,
        width,
        height,
        rgba: Arc::new(rgba),
    })
}

thread_local! {
    /// Set while this thread runs a decoder whose panic [`decode`] catches.
    static DECODING_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Holds [`DECODING_HERE`] set for as long as it lives.
struct Decoding;

impl Decoding {
    fn enter() -> Self {
        DECODING_HERE.set(true);
        Self
    }
}

impl Drop for Decoding {
    fn drop(&mut self) {
        DECODING_HERE.set(false);
    }
}

/// Whether this thread is inside a decoder whose panic [`decode`] catches
/// and answers as [`DecodeError::Malformed`], for a panic hook deciding how
/// to report one.
#[must_use]
pub fn decoding_here() -> bool {
    DECODING_HERE.get()
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// A 24-bit picture id no decode in this process shares, never 0: the id a
/// picture that is replaced in place keeps for as long as it is shown.
#[must_use]
pub fn fresh_id() -> u32 {
    next_id(&NEXT_ID)
}

/// The next 24-bit id off `counter`. The kitty graphics protocol carries an
/// image id in a cell's 24-bit foreground colour, and 0 there means no
/// image.
fn next_id(counter: &AtomicU32) -> u32 {
    loop {
        let id = counter.fetch_add(1, Ordering::Relaxed) & 0xFF_FFFF;
        if id != 0 {
            return id;
        }
    }
}

enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
}

fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP" {
        Some(Format::Webp)
    } else {
        None
    }
}

fn read_bounded(
    file: std::fs::File,
    len: u64,
    cancelled: &impl Fn() -> bool,
) -> Result<Vec<u8>, DecodeError> {
    if len > MAX_FILE_BYTES {
        return Err(DecodeError::TooLarge);
    }
    // the length is read again as the file streams, since it can grow
    // between the check above and the last chunk
    let mut file = file.take(MAX_FILE_BYTES + 1);
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    let mut chunk = vec![0; READ_CHUNK];
    loop {
        if cancelled() {
            return Err(DecodeError::Cancelled);
        }
        let n = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        bytes.extend_from_slice(&chunk[..n]);
    }
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(DecodeError::TooLarge);
    }
    Ok(bytes)
}

fn check_size(width: u32, height: u32, max_area: u64) -> Result<(), DecodeError> {
    if width == 0 || height == 0 {
        return Err(DecodeError::Malformed("the picture has no pixels".into()));
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > max_area {
        return Err(DecodeError::TooLarge);
    }
    Ok(())
}

/// A zeroed RGBA buffer for a `width` x `height` picture, given only once
/// those sides pass [`check_size`] against `max_area`.
fn canvas(width: u32, height: u32, max_area: u64) -> Result<Vec<u8>, DecodeError> {
    check_size(width, height, max_area)?;
    Ok(vec![0; width as usize * height as usize * 4])
}

type Pixels = (u32, u32, Vec<u8>);

fn malformed(e: impl std::fmt::Display) -> DecodeError {
    DecodeError::Malformed(e.to_string())
}

fn png_decoder(bytes: &[u8]) -> png::Decoder<Cursor<&[u8]>> {
    let mut options = png::DecodeOptions::default();
    // png inflates a colour profile or a text chunk whole as it reads the
    // header, and view draws neither
    options.set_ignore_iccp_chunk(true);
    options.set_ignore_text_chunk(true);
    let mut decoder = png::Decoder::new_with_options(Cursor::new(bytes), options);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder
}

fn png_rgba(bytes: &[u8], cancelled: &impl Fn() -> bool) -> Result<Pixels, DecodeError> {
    let mut decoder = png_decoder(bytes);
    let header = decoder.read_header_info().map_err(malformed)?;
    let (width, height) = (header.width, header.height);
    let mut rgba = canvas(width, height, MAX_AREA)?;
    let mut reader = decoder.read_info().map_err(malformed)?;
    let channels = reader.output_color_type().0.samples();
    let line = width as usize * 4;
    let mut wide = Vec::with_capacity(line);
    let mut next_line = 0;
    while let Some(row) = reader.next_interlaced_row().map_err(malformed)? {
        if cancelled() {
            return Err(DecodeError::Cancelled);
        }
        wide.clear();
        widen(row.data(), channels, &mut wide);
        match row.interlace() {
            png::InterlaceInfo::Adam7(pass) => {
                png::expand_interlaced_row(&mut rgba, line, &wide, pass, 32);
            }
            png::InterlaceInfo::Null(_) => {
                let at = next_line * line;
                rgba.get_mut(at..at + wide.len())
                    .ok_or_else(|| DecodeError::Malformed("too many rows".into()))?
                    .copy_from_slice(&wide);
                next_line += 1;
            }
        }
    }
    Ok((width, height, rgba))
}

/// Appends `src`, `channels` bytes per pixel, to `out` as RGBA.
fn widen(src: &[u8], channels: usize, out: &mut Vec<u8>) {
    for px in src.chunks_exact(channels) {
        match *px {
            [g] => out.extend_from_slice(&[g, g, g, 0xFF]),
            [g, a] => out.extend_from_slice(&[g, g, g, a]),
            [r, g, b] => out.extend_from_slice(&[r, g, b, 0xFF]),
            _ => out.extend_from_slice(px),
        }
    }
}

fn jpeg_rgba(
    bytes: &[u8],
    max_area: u64,
    cancelled: &impl Fn() -> bool,
) -> Result<Pixels, DecodeError> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    // the decoder's own side limit is lifted to the format's, so the limits
    // above are the ones that answer
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(Cursor::new(bytes), options);
    decoder.decode_headers().map_err(malformed)?;
    let info = decoder
        .info()
        .ok_or_else(|| DecodeError::Malformed("no header".into()))?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    check_size(width, height, max_area)?;
    if cancelled() {
        return Err(DecodeError::Cancelled);
    }
    let pixels = decoder.decode().map_err(malformed)?;
    if decoder.output_colorspace() != Some(ColorSpace::RGBA) {
        return Err(DecodeError::Unsupported);
    }
    if pixels.len() != width as usize * height as usize * 4 {
        return Err(DecodeError::Malformed("a short image".into()));
    }
    Ok((width, height, pixels))
}

fn gif_rgba(bytes: &[u8], cancelled: &impl Fn() -> bool) -> Result<Pixels, DecodeError> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(Cursor::new(bytes)).map_err(malformed)?;
    let (width, height) = (u32::from(decoder.width()), u32::from(decoder.height()));
    let mut screen = canvas(width, height, MAX_AREA)?;
    let frame = decoder
        .next_frame_info()
        .map_err(malformed)?
        .ok_or_else(|| DecodeError::Malformed("no frames".into()))?;
    let (left, top) = (usize::from(frame.left), usize::from(frame.top));
    let (fw, fh) = (frame.width, frame.height);
    let interlaced = frame.interlaced;
    check_size(u32::from(fw), u32::from(fh), MAX_AREA)?;
    let (w, h, fw, fh) = (
        width as usize,
        height as usize,
        usize::from(fw),
        usize::from(fh),
    );
    let mut row = vec![0; fw * 4];
    // a frame may reach past the logical screen or lie wholly off it; only
    // what lies on it is kept
    let cols = fw.min(w.saturating_sub(left));
    // an interlaced frame stores every eighth row from 0, every eighth from
    // 4, every fourth from 2, then every second from 1
    let passes: &[(usize, usize)] = if interlaced {
        &[(0, 8), (4, 8), (2, 4), (1, 2)]
    } else {
        &[(0, 1)]
    };
    for y in passes
        .iter()
        .flat_map(|&(start, step)| (start..fh).step_by(step))
    {
        if cancelled() {
            return Err(DecodeError::Cancelled);
        }
        if !decoder.fill_buffer(&mut row).map_err(malformed)? {
            return Err(DecodeError::Malformed("a short frame".into()));
        }
        if top + y >= h {
            continue;
        }
        let at = ((top + y) * w + left) * 4;
        if let (Some(to), Some(from)) = (screen.get_mut(at..at + cols * 4), row.get(..cols * 4)) {
            to.copy_from_slice(from);
        }
    }
    Ok((width, height, screen))
}

fn webp_rgba(bytes: &mut [u8], cancelled: &impl Fn() -> bool) -> Result<Pixels, DecodeError> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(&*bytes)).map_err(malformed)?;
    let (width, height) = decoder.dimensions();
    if decoder.is_animated() {
        let frame = first_frame(bytes)?;
        let fits = u64::from(frame.x) + u64::from(frame.width) <= u64::from(width)
            && u64::from(frame.y) + u64::from(frame.height) <= u64::from(height);
        if !fits {
            return Err(DecodeError::Malformed("a frame outside its picture".into()));
        }
        let mut rgba = canvas(width, height, webp_area(frame.lossy_alpha))?;
        let still = &mut bytes[frame.still.clone()];
        decode_still(still, &mut rgba, cancelled)?;
        place(&mut rgba, width, &frame.place());
        return Ok((width, height, rgba));
    }
    let lossy_alpha = decoder.is_lossy() && decoder.has_alpha();
    let mut rgba = canvas(width, height, webp_area(lossy_alpha))?;
    decode_still(bytes, &mut rgba, cancelled)?;
    Ok((width, height, rgba))
}

fn webp_area(lossy_alpha: bool) -> u64 {
    if lossy_alpha {
        MAX_AREA_WEBP_LOSSY_ALPHA
    } else {
        MAX_AREA
    }
}

/// Decodes the still WebP in `bytes` to RGBA at the front of `rgba`, which
/// holds at least its pixels.
///
/// An opaque lossless picture is decoded as if it had an alpha channel and
/// its alpha is then set opaque, since its decoder otherwise decodes to a
/// buffer of that size and copies out of it.
fn decode_still(
    bytes: &mut [u8],
    rgba: &mut [u8],
    cancelled: &impl Fn() -> bool,
) -> Result<(), DecodeError> {
    let mut probe = image_webp::WebPDecoder::new(Cursor::new(&*bytes)).map_err(malformed)?;
    let opaque_lossless = !probe.has_alpha() && !probe.is_lossy();
    drop(probe);
    if opaque_lossless {
        mark_alpha(bytes)?;
    }
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(&*bytes)).map_err(malformed)?;
    let (w, h) = decoder.dimensions();
    let (w, h) = (w as usize, h as usize);
    let size = decoder.output_buffer_size().ok_or(DecodeError::TooLarge)?;
    let out = rgba
        .get_mut(..size)
        .ok_or_else(|| DecodeError::Malformed("a frame larger than its picture".into()))?;
    if cancelled() {
        return Err(DecodeError::Cancelled);
    }
    decoder.read_image(out).map_err(malformed)?;
    let rgba = rgba
        .get_mut(..w * h * 4)
        .ok_or_else(|| DecodeError::Malformed("a frame larger than its picture".into()))?;
    if opaque_lossless {
        for row in rgba.chunks_exact_mut(w * 4) {
            if cancelled() {
                return Err(DecodeError::Cancelled);
            }
            row.iter_mut().skip(3).step_by(4).for_each(|a| *a = 0xFF);
        }
    } else if !decoder.has_alpha() {
        rgb_to_rgba_in_place(rgba, w, h, cancelled)?;
    }
    Ok(())
}

/// Sets the alpha flag of the lossless still WebP in `bytes`: the VP8X
/// flag of an extended file, or the lossless header's own of a simple one.
fn mark_alpha(bytes: &mut [u8]) -> Result<(), DecodeError> {
    match bytes.get(12..16) {
        Some(b"VP8X") => bytes.get_mut(20),
        // the alpha bit is bit 28 of the header after the 0x2F signature
        Some(b"VP8L") => bytes.get_mut(24),
        _ => None,
    }
    .map(|flags| *flags |= 0x10)
    .ok_or_else(|| DecodeError::Malformed("a lossless picture with no header".into()))
}

/// The first frame of an animated WebP: where it sits on the picture, and
/// the range of the file's bytes that, once [`first_frame`] has written a
/// header over the ones before the frame, is a still WebP of the frame.
struct Frame {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    lossy_alpha: bool,
    still: std::ops::Range<usize>,
}

impl Frame {
    fn place(&self) -> Placement {
        Placement {
            x: self.x as usize,
            y: self.y as usize,
            width: self.width as usize,
            height: self.height as usize,
        }
    }
}

/// A frame's rectangle on its picture.
struct Placement {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// Finds the first frame of the animated WebP in `bytes` and writes the
/// header of a still WebP over the bytes just before the frame's data.
fn first_frame(bytes: &mut [u8]) -> Result<Frame, DecodeError> {
    let short = || DecodeError::Malformed("a short chunk".into());
    let mut at = 12;
    let (anmf, data) = loop {
        let head = bytes
            .get(at..at + 8)
            .ok_or_else(|| DecodeError::Malformed("no frames".into()))?;
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let body = at + 8..at + 8 + size;
        if bytes.get(body.clone()).is_none() {
            return Err(short());
        }
        if &head[..4] == b"ANMF" && size >= 16 {
            break (body.start, body.start + 16..body.end);
        }
        at = body.end + (size & 1);
    };
    let field = |i: usize| {
        let b = &bytes[anmf + i..anmf + i + 3];
        u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16
    };
    let (x, y, width, height) = (field(0) * 2, field(3) * 2, field(6) + 1, field(9) + 1);
    let lossy_alpha = bytes.get(data.start..data.start + 4) == Some(b"ALPH");
    let mut head = b"RIFF\0\0\0\0WEBP".to_vec();
    if lossy_alpha {
        head.extend_from_slice(b"VP8X");
        head.extend_from_slice(&10u32.to_le_bytes());
        head.extend_from_slice(&[0x10, 0, 0, 0]);
        head.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        head.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    }
    let start = data.start.checked_sub(head.len()).ok_or_else(short)?;
    let riff = u32::try_from(data.end - start - 8).map_err(|_| short())?;
    head[4..8].copy_from_slice(&riff.to_le_bytes());
    bytes[start..data.start].copy_from_slice(&head);
    Ok(Frame {
        x,
        y,
        width,
        height,
        lossy_alpha,
        still: start..data.end,
    })
}

/// Moves a frame's RGBA rows from the front of `rgba` to `frame` on a
/// picture `width` pixels wide, and clears everything around it.
///
/// The last row moves first, and no row lands below where it starts, so
/// each row is read before anything is written over it.
fn place(rgba: &mut [u8], width: u32, frame: &Placement) {
    let line = width as usize * 4;
    let frame_line = frame.width * 4;
    for row in (0..frame.height).rev() {
        let from = row * frame_line;
        let to = (frame.y + row) * line + frame.x * 4;
        rgba.copy_within(from..from + frame_line, to);
    }
    for (y, row) in rgba.chunks_exact_mut(line).enumerate() {
        if (frame.y..frame.y + frame.height).contains(&y) {
            row[..frame.x * 4].fill(0);
            row[frame.x * 4 + frame_line..].fill(0);
        } else {
            row.fill(0);
        }
    }
}

/// Widens the packed RGB rows at the front of `buf` to RGBA over the whole
/// of it. The last pixel moves first, so a pixel's bytes are read before
/// anything is written over them.
fn rgb_to_rgba_in_place(
    buf: &mut [u8],
    width: usize,
    height: usize,
    cancelled: &impl Fn() -> bool,
) -> Result<(), DecodeError> {
    for y in (0..height).rev() {
        if cancelled() {
            return Err(DecodeError::Cancelled);
        }
        for i in (y * width..(y + 1) * width).rev() {
            buf.copy_within(i * 3..i * 3 + 3, i * 4);
            buf[i * 4 + 3] = 0xFF;
        }
    }
    Ok(())
}

/// Box-filters `rgba` down to fit inside [`FIT`] x [`FIT`], keeping its
/// aspect. Colour is averaged weighted by alpha, so a transparent pixel
/// lends no colour to its opaque neighbours.
fn fit(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    cancelled: &impl Fn() -> bool,
) -> Result<Pixels, DecodeError> {
    if width <= FIT && height <= FIT {
        return Ok((width, height, rgba));
    }
    let (w, h) = (u64::from(width), u64::from(height));
    let fit = u64::from(FIT);
    let (nw, nh) = if w >= h {
        (fit, ((h * fit + w / 2) / w).max(1))
    } else {
        (((w * fit + h / 2) / h).max(1), fit)
    };
    let mut out = Vec::with_capacity((nw * nh * 4) as usize);
    for oy in 0..nh {
        if cancelled() {
            return Err(DecodeError::Cancelled);
        }
        let y0 = oy * h / nh;
        let y1 = ((oy + 1) * h / nh).max(y0 + 1);
        for ox in 0..nw {
            let x0 = ox * w / nw;
            let x1 = ((ox + 1) * w / nw).max(x0 + 1);
            let mut sum = [0u64; 4];
            for y in y0..y1 {
                let start = ((y * w + x0) * 4) as usize;
                let end = ((y * w + x1) * 4) as usize;
                for &[r, g, b, a] in rgba[start..end].as_chunks::<4>().0 {
                    let a = u64::from(a);
                    sum[0] += u64::from(r) * a;
                    sum[1] += u64::from(g) * a;
                    sum[2] += u64::from(b) * a;
                    sum[3] += a;
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            let px = if sum[3] == 0 {
                [0; 4]
            } else {
                let a = sum[3];
                [
                    ((sum[0] + a / 2) / a) as u8,
                    ((sum[1] + a / 2) / a) as u8,
                    ((sum[2] + a / 2) / a) as u8,
                    ((a + n / 2) / n) as u8,
                ]
            };
            out.extend_from_slice(&px);
        }
    }
    Ok((nw as u32, nh as u32, out))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/image")
            .join(name)
    }

    fn pixel(image: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * image.width + x) * 4) as usize;
        image.rgba[at..at + 4].try_into().expect("four bytes")
    }

    fn near(got: [u8; 4], want: [u8; 4]) -> bool {
        got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 8)
    }

    #[test]
    fn fresh_ids_never_repeat_the_decoders_ids() {
        let decoded = decode(&fixture("photo.jpg"), || false).unwrap().id;
        let fresh = fresh_id();
        let again = decode(&fixture("photo.jpg"), || false).unwrap().id;
        assert!(fresh != 0 && fresh <= 0xFF_FFFF, "{fresh}");
        assert_ne!(fresh, decoded);
        assert_ne!(fresh, again);
        assert_ne!(fresh, fresh_id());
    }

    #[test]
    fn decode_jpeg_bytes_matches_a_file_decode() {
        for name in ["photo.jpg", "gray.jpg"] {
            let bytes = std::fs::read(fixture(name)).unwrap();
            let from_file = decode(&fixture(name), || false).unwrap();
            let from_bytes = decode_jpeg_bytes(0x00AB_CDEF, &bytes, || false).unwrap();
            assert_eq!(
                (from_bytes.width, from_bytes.height),
                (from_file.width, from_file.height),
                "{name}"
            );
            assert_eq!(from_bytes.rgba, from_file.rgba, "{name}");
            assert_eq!(from_bytes.id, 0x00AB_CDEF, "{name}: the caller's id");
        }
        let photo = std::fs::read(fixture("photo.jpg")).unwrap();
        assert!(matches!(
            decode_jpeg_bytes(7, &photo, || true),
            Err(DecodeError::Cancelled)
        ));
        assert!(matches!(
            decode_jpeg_bytes(7, &photo[..photo.len() / 2], || false),
            Err(DecodeError::Malformed(_))
        ));
        assert!(matches!(
            decode_jpeg_bytes(7, &jpeg_naming(16384, 16384), || false),
            Err(DecodeError::TooLarge)
        ));
    }

    #[test]
    fn a_stream_frame_past_4k_is_too_large_and_one_at_4k_is_not() {
        let at_4k = jpeg_naming(3840, 2160);
        assert!(
            !matches!(
                decode_jpeg_bytes(7, &at_4k, || false),
                Err(DecodeError::TooLarge)
            ),
            "a 3840x2160 frame is within the stream's limit"
        );
        for (width, height) in [(3841, 2160), (3840, 2161), (8000, 6000)] {
            assert!(
                matches!(
                    decode_jpeg_bytes(7, &jpeg_naming(width, height), || false),
                    Err(DecodeError::TooLarge)
                ),
                "a {width}x{height} frame decoded under a file's limit"
            );
        }
    }

    #[test]
    fn a_stream_frame_past_its_byte_limit_is_refused_before_it_is_read() {
        let mut bytes = std::fs::read(fixture("photo.jpg")).unwrap();
        let limit = usize::try_from(MAX_STREAM_FRAME_BYTES).unwrap();
        bytes.resize(limit, 0);
        assert!(
            !matches!(
                decode_jpeg_bytes(7, &bytes, || false),
                Err(DecodeError::TooLarge)
            ),
            "a frame at the limit is read"
        );
        bytes.push(0);
        assert!(matches!(
            decode_jpeg_bytes(7, &bytes, || false),
            Err(DecodeError::TooLarge)
        ));
    }

    #[test]
    fn a_decoder_that_panics_on_a_frame_answers_malformed() {
        let decoded = finish(7, &|| false, || -> Result<Pixels, DecodeError> {
            std::panic::resume_unwind(Box::new("a hostile frame"))
        });
        assert!(
            matches!(decoded, Err(DecodeError::Malformed(_))),
            "{decoded:?}"
        );
    }

    /// Writes `bytes` to a file of its own and decodes it.
    fn decode_bytes(name: &str, bytes: &[u8]) -> Result<DecodedImage, DecodeError> {
        let scratch = view_test_support::ScratchDir::new("image-probe").expect("scratch");
        let path = scratch.path().join(name);
        std::fs::write(&path, bytes).expect("write");
        decode(&path, || false)
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    /// A PNG signature and an 8-bit RGBA header naming `width` x `height`,
    /// with `chunks` after it and no pixels.
    fn png_header(width: u32, height: u32, chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        png_chunk(&mut out, b"IHDR", &ihdr);
        for (kind, data) in chunks {
            png_chunk(&mut out, kind, data);
        }
        png_chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A 1x1 gray PNG carrying an iCCP chunk whose profile inflates from
    /// about 2 KiB to 2 MiB. The zlib stream is lifted from png's own
    /// encoding of a blank picture.
    fn png_with_a_profile_bomb() -> Vec<u8> {
        let mut blank = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut blank, 2047, 1024);
            encoder.set_color(png::ColorType::Grayscale);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&vec![0; 2047 * 1024]).unwrap();
        }
        let mut zlib = Vec::new();
        let mut at = 8;
        while at < blank.len() {
            let len = u32::from_be_bytes(blank[at..at + 4].try_into().unwrap()) as usize;
            if &blank[at + 4..at + 8] == b"IDAT" {
                zlib.extend_from_slice(&blank[at + 8..at + 8 + len]);
            }
            at += 12 + len;
        }
        let mut iccp = b"bomb\0\0".to_vec();
        iccp.extend_from_slice(&zlib);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        png_chunk(&mut out, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0]);
        png_chunk(&mut out, b"iCCP", &iccp);
        let mut pixels = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut pixels, 1, 1);
            encoder.set_color(png::ColorType::Grayscale);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[0x80])
                .unwrap();
        }
        let idat = pixels.windows(4).position(|w| w == b"IDAT").unwrap();
        let len = u32::from_be_bytes(pixels[idat - 4..idat].try_into().unwrap()) as usize;
        png_chunk(&mut out, b"IDAT", &pixels[idat + 4..idat + 4 + len]);
        png_chunk(&mut out, b"IEND", &[]);
        out
    }

    /// Indices with a 3-bit code: a clear code before every pixel keeps the
    /// table, and so the code width, from growing.
    fn lzw(pixels: &[u8]) -> Vec<u8> {
        let mut codes: Vec<u32> = pixels.iter().flat_map(|&p| [4, u32::from(p)]).collect();
        codes.push(5);
        let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
        for code in codes {
            acc |= code << bits;
            bits += 3;
            while bits >= 8 {
                out.push(acc as u8);
                acc >>= 8;
                bits -= 8;
            }
        }
        if bits > 0 {
            out.push(acc as u8);
        }
        out
    }

    /// A GIF with a red and blue palette, a `screen`, and one frame at
    /// `(left, top, width, height)` holding `pixels` (none for a file with
    /// no frame at all).
    fn gif(
        screen: (u16, u16),
        frame: Option<(u16, u16, u16, u16, bool)>,
        pixels: &[u8],
    ) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend_from_slice(&screen.0.to_le_bytes());
        out.extend_from_slice(&screen.1.to_le_bytes());
        out.extend_from_slice(&[0x80, 0, 0, 255, 0, 0, 0, 0, 255]);
        // a graphic control block ahead of the frame, or ahead of the
        // trailer in a file with none
        out.extend_from_slice(&[0x21, 0xF9, 4, 0, 0, 0, 0, 0]);
        if let Some((left, top, width, height, interlaced)) = frame {
            out.push(0x2C);
            for v in [left, top, width, height] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.push(if interlaced { 0x40 } else { 0 });
            out.push(2);
            for block in lzw(pixels).chunks(255) {
                out.push(block.len() as u8);
                out.extend_from_slice(block);
            }
            out.push(0);
        }
        out.push(0x3B);
        out
    }

    /// A WebP holding a VP8X header naming `width` x `height` and an empty
    /// lossless image chunk.
    fn webp_header(width: u32, height: u32, flags: u8) -> Vec<u8> {
        let mut vp8x = vec![flags, 0, 0, 0];
        vp8x.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        vp8x.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(4 + 8 + 10 + 8u32).to_le_bytes());
        out.extend_from_slice(b"WEBPVP8X");
        out.extend_from_slice(&10u32.to_le_bytes());
        out.extend_from_slice(&vp8x);
        out.extend_from_slice(b"VP8L");
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    /// The extended WebP fixture `name` with its VP8X header naming `width`
    /// x `height`.
    fn webp_naming(name: &str, width: u32, height: u32) -> Vec<u8> {
        let mut bytes = std::fs::read(fixture(name)).unwrap();
        bytes[24..27].copy_from_slice(&(width - 1).to_le_bytes()[..3]);
        bytes[27..30].copy_from_slice(&(height - 1).to_le_bytes()[..3]);
        bytes
    }

    /// `photo.jpg` with its frame header naming `width` x `height`.
    fn jpeg_naming(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = std::fs::read(fixture("photo.jpg")).unwrap();
        let sof = bytes.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        bytes[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
        bytes[sof + 7..sof + 9].copy_from_slice(&width.to_be_bytes());
        bytes
    }

    /// Each fixture is red on its left half and blue on its right. An
    /// animated PNG or WebP turns green on its second frame.
    #[test]
    fn decodes_png_jpeg_gif_and_webp_to_rgba() {
        for (name, w, h) in [
            ("rgba.png", 4, 3),
            ("photo.jpg", 4, 3),
            ("lossless.webp", 4, 3),
            ("lossy.webp", 32, 16),
            ("animated.png", 4, 3),
            ("animated.webp", 4, 3),
        ] {
            let image = decode(&fixture(name), || false).expect(name);
            assert_eq!((image.width, image.height), (w, h), "{name}");
            assert_eq!(image.rgba.len(), (w * h * 4) as usize, "{name}");
            let (left, right) = (pixel(&image, 0, 0), pixel(&image, w - 1, h - 1));
            assert!(near(left, [255, 0, 0, 255]), "{name} left {left:?}");
            assert!(near(right, [0, 0, 255, 255]), "{name} right {right:?}");
        }
        let gif = decode(&fixture("two-frames.gif"), || false).expect("gif");
        assert_eq!(pixel(&gif, 1, 1), [255, 0, 0, 255]);
        // red on the left, transparent on the right
        let alpha = decode(&fixture("alpha.webp"), || false).expect("alpha");
        assert_eq!(pixel(&alpha, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&alpha, 3, 2)[3], 0);
    }

    /// Red on the left half and blue at half alpha on the right; the
    /// animated one turns green on its second frame.
    #[test]
    fn a_lossy_webp_with_alpha_decodes_still_or_animated() {
        for name in ["lossy-alpha.webp", "animated-lossy-alpha.webp"] {
            let image = decode(&fixture(name), || false).expect(name);
            assert_eq!((image.width, image.height), (4, 3), "{name}");
            let (left, right) = (pixel(&image, 0, 0), pixel(&image, 3, 2));
            assert!(near(left, [255, 0, 0, 255]), "{name} left {left:?}");
            assert!(near(right, [0, 0, 255, 128]), "{name} right {right:?}");
        }
    }

    /// `lossless.webp`'s 4x3 picture as the only frame of an animation on
    /// an 8x6 canvas, at (2, 2).
    #[test]
    fn an_animated_webp_frame_is_placed_on_a_clear_canvas() {
        let still = std::fs::read(fixture("lossless.webp")).unwrap();
        let mut anmf = vec![1, 0, 0, 1, 0, 0, 3, 0, 0, 2, 0, 0, 100, 0, 0, 0];
        anmf.extend_from_slice(&still[12..]);
        let mut chunks = Vec::new();
        for (kind, data) in [
            (b"VP8X", vec![0x02, 0, 0, 0, 7, 0, 0, 5, 0, 0]),
            (b"ANIM", vec![0, 0, 0, 0, 0, 0]),
            (b"ANMF", anmf),
        ] {
            chunks.extend_from_slice(kind);
            chunks.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
            chunks.extend_from_slice(&data);
            if data.len() % 2 == 1 {
                chunks.push(0);
            }
        }
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&u32::try_from(chunks.len() + 4).unwrap().to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(&chunks);
        let image = decode_bytes("placed.webp", &bytes).expect("placed");
        assert_eq!((image.width, image.height), (8, 6));
        assert!(near(pixel(&image, 2, 2), [255, 0, 0, 255]));
        assert!(near(pixel(&image, 5, 4), [0, 0, 255, 255]));
        for (x, y) in [(0, 0), (1, 3), (6, 3), (3, 1), (3, 5), (7, 5)] {
            assert_eq!(pixel(&image, x, y), [0; 4], "({x}, {y})");
        }
    }

    /// Each is gray 0x40 on its left half and 0xC0 on its right, and the
    /// gray-alpha one is transparent on its right.
    #[test]
    fn a_gray_picture_widens_to_rgba() {
        for (name, w, h, right_alpha) in [
            ("gray.png", 4, 3, 255),
            ("gray-alpha.png", 4, 3, 0),
            ("gray.jpg", 16, 8, 255),
        ] {
            let image = decode(&fixture(name), || false).expect(name);
            assert_eq!((image.width, image.height), (w, h), "{name}");
            let (left, right) = (pixel(&image, 0, 0), pixel(&image, w - 1, h - 1));
            assert!(near(left, [0x40, 0x40, 0x40, 255]), "{name} left {left:?}");
            assert!(
                near(right, [0xC0, 0xC0, 0xC0, right_alpha]),
                "{name} right {right:?}"
            );
        }
    }

    /// The first frame is a red 2x2 at (1,1) on a 4x4 screen; the second
    /// paints the whole screen blue.
    #[test]
    fn a_gif_decodes_its_first_frame_only() {
        let image = decode(&fixture("two-frames.gif"), || false).expect("gif");
        assert_eq!((image.width, image.height), (4, 4));
        assert_eq!(pixel(&image, 0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(&image, 1, 1), [255, 0, 0, 255]);
        assert_eq!(pixel(&image, 2, 2), [255, 0, 0, 255]);
        assert_eq!(pixel(&image, 3, 3), [0, 0, 0, 0]);
    }

    /// A frame reaching past the screen keeps the part on it, and a frame
    /// wholly off it leaves the screen blank.
    #[test]
    fn a_gif_frame_off_its_screen_is_clipped() {
        let past = gif((4, 4), Some((3, 3, 2, 2, false)), &[0, 1, 1, 1]);
        let image = decode_bytes("past.gif", &past).expect("past");
        assert_eq!(pixel(&image, 3, 3), [255, 0, 0, 255]);
        assert_eq!(pixel(&image, 2, 3), [0, 0, 0, 0]);
        for (left, top) in [(1000, 0), (0, 1000), (4, 4)] {
            let off = gif((4, 4), Some((left, top, 1, 1, false)), &[0]);
            let image = decode_bytes("off.gif", &off).expect("off");
            assert!(image.rgba.iter().all(|&b| b == 0), "({left}, {top})");
        }
    }

    /// The even rows are red and the odd ones blue, stored in interlaced
    /// order.
    #[test]
    fn an_interlaced_gif_puts_each_row_in_place() {
        let rows = gif((1, 8), Some((0, 0, 1, 8, true)), &[0, 0, 0, 0, 1, 1, 1, 1]);
        let image = decode_bytes("interlaced.gif", &rows).expect("interlaced");
        for y in 0..8 {
            let want = if y % 2 == 0 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            assert_eq!(pixel(&image, 0, y), want, "row {y}");
        }
    }

    /// `adam7.png` is `odd.png`, 13x11 with no two pixels alike in a row,
    /// stored interlaced, so a pass row put in the wrong place or a pass
    /// row a partial block short shows as a pixel that differs.
    #[test]
    fn an_interlaced_png_decodes_to_the_same_pixels_as_its_plain_twin() {
        let plain = decode(&fixture("odd.png"), || false).expect("plain");
        let interlaced = decode(&fixture("adam7.png"), || false).expect("interlaced");
        assert_eq!((plain.width, plain.height), (13, 11));
        assert_eq!(
            (interlaced.width, interlaced.height),
            (plain.width, plain.height)
        );
        assert!(interlaced.rgba == plain.rgba, "the pixels differ");
    }

    /// A panic inside a decode answers `Malformed`. The panic here is the
    /// cancel check's own, at its third call, inside the PNG row loop.
    #[test]
    fn a_panic_inside_a_decode_answers_malformed() {
        let asked = std::cell::Cell::new(0);
        let got = decode(&fixture("rgba.png"), || {
            asked.set(asked.get() + 1);
            assert!(asked.get() < 3, "a decoder fails");
            false
        });
        assert!(
            matches!(&got, Err(DecodeError::Malformed(m)) if m == "the decoder failed"),
            "{got:?}"
        );
        assert!(!decoding_here(), "a caught panic left the decode flag set");
        let got = decode(&fixture("rgba.png"), || false);
        assert!(got.is_ok(), "{got:?}");
        assert!(!decoding_here(), "a decode left the decode flag set");
    }

    #[test]
    fn a_damaged_picture_is_malformed_not_a_panic() {
        let got = decode(&fixture("truncated.png"), || false);
        assert!(matches!(got, Err(DecodeError::Malformed(_))), "{got:?}");
        for (bytes, why) in [
            (
                gif((0, 0), Some((0, 0, 1, 1, false)), &[0]),
                "the picture has no pixels",
            ),
            (gif((4, 4), None, &[]), "no frames"),
            (
                gif((4, 4), Some((0, 0, 2, 2, false)), &[0]),
                "a short frame",
            ),
            // an animated WebP with no frame in it
            (webp_header(4, 4, 0x02), "An expected chunk was missing"),
        ] {
            let got = decode_bytes("damaged", &bytes);
            assert!(
                matches!(&got, Err(DecodeError::Malformed(m)) if m == why),
                "{why}: {got:?}"
            );
        }
    }

    #[test]
    fn a_file_in_no_picture_format_is_unsupported() {
        let got = decode_bytes("notes.txt", b"just some words\n");
        assert!(matches!(got, Err(DecodeError::Unsupported)), "{got:?}");
    }

    #[test]
    fn a_missing_file_is_an_io_error() {
        let got = decode(&fixture("missing.png"), || false);
        assert!(
            matches!(&got, Err(DecodeError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound),
            "{got:?}"
        );
    }

    /// Each header names a side past [`MAX_SIDE`] or more pixels than
    /// [`MAX_AREA`]. Checked after its buffer was allocated, the largest PNG
    /// header overflows the buffer's size and the largest JPEG one finds no
    /// pixels and answers `Malformed`; the GIF and WebP decoders allocate
    /// only through [`canvas`], which checks first. The WebP decoder takes
    /// no canvas over 2^32 pixels, so its largest is 2^24 x 255.
    #[test]
    fn an_oversized_header_is_refused_before_allocation() {
        for name in ["too-wide.png", "too-tall.jpg", "too-wide.gif"] {
            let got = decode(&fixture(name), || false);
            assert!(matches!(got, Err(DecodeError::TooLarge)), "{name}: {got:?}");
        }
        for (name, bytes) in [
            ("largest png", png_header(0x7FFF_FFFF, 0x7FFF_FFFF, &[])),
            ("largest webp", webp_header(1 << 24, 255, 0)),
            ("webp side", webp_header(MAX_SIDE + 1, 1, 0)),
            ("largest jpeg", jpeg_naming(u16::MAX, u16::MAX)),
            (
                "largest gif",
                gif((u16::MAX, u16::MAX), Some((0, 0, 1, 1, false)), &[0]),
            ),
            ("png area", png_header(16384, 16384, &[])),
            ("webp area", webp_header(16384, 16384, 0)),
            ("jpeg area", jpeg_naming(16384, 16384)),
            ("jpeg area at the jpeg limit", jpeg_naming(8192, 8192)),
            (
                "lossy webp with alpha area",
                webp_naming("lossy-alpha.webp", 8192, 8192),
            ),
            (
                "animated lossy webp with alpha area",
                webp_naming("animated-lossy-alpha.webp", 8192, 8192),
            ),
            (
                "gif area",
                gif((16384, 16384), Some((0, 0, 1, 1, false)), &[0]),
            ),
            (
                "gif frame",
                gif((1, 1), Some((0, 0, u16::MAX, 8000, false)), &[0]),
            ),
        ] {
            let got = decode_bytes("oversized", &bytes);
            assert!(matches!(got, Err(DecodeError::TooLarge)), "{name}: {got:?}");
        }
    }

    /// The largest picture the limits admit, by side and by area.
    #[test]
    fn the_limits_admit_a_large_camera_photo() {
        assert!(check_size(MAX_SIDE, 4096, MAX_AREA).is_ok());
        assert!(check_size(8192, 8192, MAX_AREA).is_ok());
        assert!(
            check_size(8660, 5773, MAX_AREA_JPEG).is_ok(),
            "a 50-megapixel photo"
        );
        assert!(matches!(
            check_size(8192, 8193, MAX_AREA),
            Err(DecodeError::TooLarge)
        ));
    }

    /// The profile is skipped unread, and the picture decodes.
    #[test]
    fn a_png_colour_profile_is_never_inflated() {
        let bomb = png_with_a_profile_bomb();
        let reader = png_decoder(&bomb).read_info().expect("info");
        assert!(
            reader.info().icc_profile.is_none(),
            "the profile was inflated"
        );
        let image = decode_bytes("bomb.png", &bomb).expect("bomb");
        assert_eq!((image.width, image.height), (1, 1));
        assert_eq!(pixel(&image, 0, 0), [0x80, 0x80, 0x80, 255]);
    }

    /// A file at the size limit when its length is read, grown past it
    /// while it streams.
    #[test]
    fn a_file_that_grows_past_the_limit_as_it_is_read_is_refused() {
        let scratch = view_test_support::ScratchDir::new("image-grows").expect("scratch");
        let path = scratch.path().join("grows.png");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").expect("write");
        let grown = std::cell::Cell::new(false);
        let got = decode(&path, || {
            if !grown.replace(true) {
                let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                file.set_len(MAX_FILE_BYTES + 1).unwrap();
            }
            false
        });
        assert!(matches!(got, Err(DecodeError::TooLarge)), "{got:?}");
    }

    /// A file one byte past the size limit is refused before a byte of it
    /// is read.
    #[test]
    fn an_oversized_file_is_refused_unread() {
        let scratch = view_test_support::ScratchDir::new("image-too-big").expect("scratch");
        let big = scratch.path().join("big.png");
        let file = std::fs::File::create(&big).expect("create");
        file.set_len(MAX_FILE_BYTES + 1).expect("grow");
        let read = std::cell::Cell::new(false);
        let got = decode(&big, || {
            read.set(true);
            false
        });
        assert!(matches!(got, Err(DecodeError::TooLarge)), "{got:?}");
        assert!(!read.get(), "the file was read before its size was checked");
    }

    /// 4000x500, red on the left half and blue on the right.
    #[test]
    fn a_large_image_is_downscaled_to_fit() {
        let image = decode(&fixture("wide.png"), || false).expect("wide");
        assert_eq!((image.width, image.height), (1600, 200));
        assert_eq!(image.rgba.len(), 1600 * 200 * 4);
        assert_eq!(pixel(&image, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&image, 1599, 199), [0, 0, 255, 255]);
    }

    /// A decode asks once per chunk of the file read and once more at its
    /// end, once per row of a PNG or a GIF frame, once before a JPEG or
    /// WebP decoder runs, once per row an opaque WebP is widened by, and
    /// once per row of a downscale. Cancelled at its first, second, middle
    /// or last check, it stops there and answers `Cancelled`.
    #[test]
    fn cancellation_stops_a_decode() {
        for (name, checks) in [
            ("rgba.png", 2 + 3),
            ("photo.jpg", 2 + 1),
            ("two-frames.gif", 2 + 2),
            ("lossless.webp", 2 + 1 + 3),
            ("wide.png", 2 + 500 + 200),
        ] {
            let asked = std::cell::Cell::new(0);
            decode(&fixture(name), || {
                asked.set(asked.get() + 1);
                false
            })
            .expect(name);
            assert_eq!(asked.get(), checks, "{name}");
            for stop_at in [1, 2, checks / 2, checks] {
                let n = std::cell::Cell::new(0);
                let got = decode(&fixture(name), || {
                    n.set(n.get() + 1);
                    n.get() >= stop_at
                });
                assert!(
                    matches!(got, Err(DecodeError::Cancelled)),
                    "{name} cancelled at check {stop_at}: {got:?}"
                );
                assert_eq!(n.get(), stop_at, "{name} asked again after cancelling");
            }
        }
    }

    #[test]
    fn ids_skip_zero_and_stay_within_24_bits_as_they_wrap() {
        let counter = AtomicU32::new(0xFF_FFFE);
        let ids: Vec<u32> = (0..3).map(|_| next_id(&counter)).collect();
        assert_eq!(ids, [0xFF_FFFE, 0xFF_FFFF, 1]);

        let mut seen = std::collections::HashSet::new();
        for _ in 0..10_000 {
            let id = next_id(&NEXT_ID);
            assert!((1..=0xFF_FFFF).contains(&id), "id {id:#x}");
            assert!(seen.insert(id), "id {id:#x} repeated");
        }
    }

    #[test]
    fn a_large_image_keeps_its_aspect_and_averages_by_alpha() {
        // 3200 x 2: an opaque red column beside a transparent green one, so
        // each output pixel averages one of each
        let mut rgba = Vec::new();
        for _ in 0..2 {
            for x in 0..3200 {
                rgba.extend_from_slice(if x % 2 == 0 {
                    &[255, 0, 0, 255]
                } else {
                    &[0, 255, 0, 0]
                });
            }
        }
        let (w, h, out) = fit(3200, 2, rgba, &|| false).expect("fit");
        assert_eq!((w, h), (1600, 1));
        assert_eq!(out.len(), 1600 * 4);
        assert_eq!(out[..4], [255, 0, 0, 128]);
    }

    /// A tall picture fits by its height, and a block with no opaque pixel
    /// in it stays fully transparent.
    #[test]
    fn a_tall_transparent_image_fits_by_height() {
        let (w, h, out) = fit(4, 3200, vec![0; 4 * 3200 * 4], &|| false).expect("fit");
        assert_eq!((w, h), (2, 1600));
        assert!(out.iter().all(|&b| b == 0));
    }

    /// An unchanged file is answered with the picture already decoded from
    /// it; a new length or a new modification time decodes it afresh.
    #[test]
    fn a_cached_picture_follows_its_file_on_disk() {
        let scratch = view_test_support::ScratchDir::new("image-cache").expect("scratch");
        let path = scratch.path().join("a.png");
        std::fs::copy(fixture("rgba.png"), &path).expect("copy");
        let cache = std::sync::Mutex::new(PictureCache::default());
        let decodes = std::cell::Cell::new(0);
        let get = || {
            decode_cached(&path, &cache, || decodes.set(decodes.get() + 1), || false)
                .expect("decode")
        };
        let first = get();
        let again = get();
        assert!(
            Arc::ptr_eq(&first, &again),
            "an unchanged file was decoded again"
        );
        assert_eq!(decodes.get(), 1);

        std::fs::copy(fixture("wide.png"), &path).expect("copy");
        let grown = get();
        assert_ne!(
            grown.id, first.id,
            "a file of a new length kept its old picture"
        );
        assert_eq!((grown.width, grown.height), {
            let fresh = decode(&fixture("wide.png"), || false).expect("decode");
            (fresh.width, fresh.height)
        });

        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        file.set_modified(later).expect("touch");
        drop(file);
        let touched = get();
        assert_ne!(
            touched.id, grown.id,
            "a file of a new mtime kept its old picture"
        );
        assert_eq!(decodes.get(), 3);
    }

    /// A same-length rewrite that puts the old modification time back, as
    /// `cp -p` or `touch -r` does, still decodes the file again.
    #[cfg(unix)]
    #[test]
    fn a_same_length_rewrite_that_keeps_its_mtime_decodes_again() {
        let scratch = view_test_support::ScratchDir::new("image-cache-mtime").expect("scratch");
        let path = scratch.path().join("a.png");
        std::fs::copy(fixture("rgba.png"), &path).expect("copy");
        let cache = std::sync::Mutex::new(PictureCache::default());
        let decodes = std::cell::Cell::new(0);
        let get = || {
            decode_cached(&path, &cache, || decodes.set(decodes.get() + 1), || false)
                .expect("decode")
        };
        let first = get();
        let mtime = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .expect("mtime");
        std::fs::write(&path, std::fs::read(fixture("rgba.png")).expect("read")).expect("write");
        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        file.set_times(std::fs::FileTimes::new().set_modified(mtime))
            .expect("touch -r");
        drop(file);
        let rewritten = get();
        assert_ne!(
            rewritten.id, first.id,
            "a same-length rewrite at the old mtime kept its old picture"
        );
        assert_eq!(decodes.get(), 2);
    }

    /// A picture another caller kept while this one waited for the decode
    /// lock is answered, and this one decodes nothing.
    #[test]
    fn a_picture_kept_while_waiting_for_the_lock_is_not_decoded_again() {
        let scratch = view_test_support::ScratchDir::new("image-cache-race").expect("scratch");
        let path = scratch.path().join("a.png");
        std::fs::copy(fixture("rgba.png"), &path).expect("copy");
        let stamp = open(&path).expect("open").stamp();
        let theirs = Arc::new(decode(&path, || false).expect("decode"));
        let cache = std::sync::Mutex::new(PictureCache::default());
        let cancel_checks = std::cell::Cell::new(0);
        let answer = decode_cached(
            &path,
            &cache,
            || {
                cache
                    .lock()
                    .expect("cache")
                    .put(&path, stamp, Arc::clone(&theirs));
            },
            || {
                cancel_checks.set(cancel_checks.get() + 1);
                false
            },
        )
        .expect("decode");
        assert!(
            Arc::ptr_eq(&answer, &theirs),
            "the picture kept while this caller waited was decoded again"
        );
        assert_eq!(cancel_checks.get(), 0, "a decode ran");
    }
}
