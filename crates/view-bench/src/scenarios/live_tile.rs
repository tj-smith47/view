//! Putting a video playing in a tile into a bench session, and showing it
//! was still playing at the end of the measurement.
//!
//! The live-tile rows measure the boundaries the tile-absent rows do
//! (`taps::sample_input_path`, `taps::sample_output_path`) with a video
//! streaming into a tile beside the editor. The frames come from view's
//! stub producer (`VIEW_LIVE_STUB_FPS`), which sends frames of the tile's
//! size at a fixed rate through the path a playing video uses, so the rows
//! time view's own frame path and no decoder.
//!
//! The session answers the full tier, so the tile is drawn the way a
//! terminal that shows pictures draws it: placeholder cells that name the
//! stream and never change, and each frame's pixels sent after the cells
//! by temporary file. The parsed screen keeps no pixels, so the tile is
//! found by its placeholder cells and the stream is seen moving in the
//! bytes, one transmission per frame. A tile that never opened, or a
//! stream that stopped before the last sample, leaves a row measuring the
//! tile-absent path under a name saying otherwise, so the row fails unless
//! frames are arriving before the first sample and after the last one.

use std::path::Path;
use std::time::Duration;

use crate::scenarios::ai_session::back_to_insert;
use crate::session::BenchSession;
use crate::BenchError;

/// The variable that turns view's stub frame producer on.
pub const STUB_FPS_VAR: &str = "VIEW_LIVE_STUB_FPS";

/// The rate the rows ask the stub for, in frames a second: the cap a
/// terminal reading pictures from files holds a video to, so the stub runs
/// at the rate a playing video reaches on the tier the session answers.
pub const STUB_FPS: u32 = 30;

/// The config the rows append to the fixture copy the view side reads:
/// media plays in the tile, and the tile opens in a window of its own on
/// the right, so the editor keeps the keyboard while the picture plays.
pub const TILE_CONFIG: &str = "\n[media]\nenabled = true\nmode = \"pane\"\n\n\
                               [ui.surfaces.media]\nplacement = \"windowed\"\nanchor = \"right\"\n";

/// The file the rows open. The stub plays no file, so it is empty; its
/// extension is what routes the open to the tile.
const CLIP: &str = "clip.mp4";

/// Leaves insert mode and opens the clip, which nvim hands to view.
const OPEN_CLIP: &[u8] = b"\x1b:silent edit clip.mp4\r";

/// The character a kitty placeholder cell starts with. The marks after it
/// number the cell's row and column in the picture.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The head of a kitty graphics command that sends a picture's pixels.
const TRANSMIT: &[u8] = b"\x1b_Ga=t,";

/// The bytes a row keeps to see frames arrive. One frame's transmission by
/// file is a few hundred bytes, so this holds hours of a stream at its
/// rate beside the editor's own frames.
const OUTPUT_KEPT: usize = 64 << 20;

/// How long the preamble waits for the tile and its first frames.
/// Generous: it covers the tile's window opening and the stub's first
/// frames on a loaded host, and it is paid once per cell.
const TILE_DEADLINE: Duration = Duration::from_secs(60);

/// How long the stream may send nothing after the last sample before it
/// reads as stopped: sixty of the stub's frames at its rate.
const STREAM_STALE: Duration = Duration::from_secs(2);

/// A tile confirmed playing when sampling was allowed to start, and the
/// count of its stream's frames seen so far.
#[derive(Debug)]
pub struct LiveTile {
    transmits: Transmits,
}

/// Opens the clip in the tile, waits for its frames to arrive, and leaves
/// the editor in insert mode with the tile playing beside it, which is the
/// state the sampling loops expect.
///
/// # Errors
///
/// Returns [`BenchError::Desync`] when the clip cannot be written, or no
/// tile or no moving stream appears within `TILE_DEADLINE`, and
/// [`BenchError::Session`] when a key cannot be written.
pub fn start(session: &mut BenchSession, cwd: &Path) -> Result<LiveTile, BenchError> {
    let tile = open_tile(session, cwd, TILE_DEADLINE)?;
    // the tile took the keyboard as it opened: the first Esc gives it back
    // to the window the open came from
    back_to_insert(session)?;
    Ok(tile)
}

/// [`start`] up to the tile playing, waiting at most `deadline` for each
/// of its two conditions: placeholder cells on screen, and two frames of
/// the stream in the bytes.
fn open_tile(
    session: &mut BenchSession,
    cwd: &Path,
    deadline: Duration,
) -> Result<LiveTile, BenchError> {
    std::fs::write(cwd.join(CLIP), b"").map_err(|err| BenchError::Desync {
        context: format!("the clip the tile opens could not be written: {err}"),
    })?;
    session.record_output(OUTPUT_KEPT);
    session.send(OPEN_CLIP)?;
    if !session.wait_screen(deadline, tile_drawn) {
        return Err(BenchError::Desync {
            context: format!(
                "no tile's placeholder cells reached the screen within {deadline:?} of opening \
                 the clip, so this row would have measured an editor with no video playing in \
                 it; screen:\n{}",
                session.screen_text()
            ),
        });
    }
    let mut transmits = Transmits::default();
    if !session.wait_output(deadline, |bytes| transmits.count(bytes) >= 2) {
        return Err(BenchError::Desync {
            context: format!(
                "the tile was drawn and sent {} frames within {deadline:?}, short of the two \
                 that show it moving; screen:\n{}",
                transmits.seen,
                session.screen_text()
            ),
        });
    }
    Ok(LiveTile { transmits })
}

impl LiveTile {
    /// Confirms the stream is still sending frames at the end of the
    /// sampling it bracketed, read while the session is still up.
    ///
    /// # Errors
    ///
    /// Returns [`BenchError::Desync`] when no frame of the stream arrives
    /// within `STREAM_STALE`, a stream that ended partway through a run
    /// whose whole subject is what a playing video costs.
    pub fn still_streaming(&mut self, session: &mut BenchSession) -> Result<(), BenchError> {
        self.streaming_within(session, STREAM_STALE)
    }

    fn streaming_within(
        &mut self,
        session: &mut BenchSession,
        stale: Duration,
    ) -> Result<(), BenchError> {
        let transmits = &mut self.transmits;
        let before = transmits.count(session.output());
        if session.wait_output(stale, |bytes| transmits.count(bytes) > before) {
            return Ok(());
        }
        let kept = session.output().len();
        let full = if kept >= OUTPUT_KEPT {
            format!(", and the {OUTPUT_KEPT} bytes the row keeps ran out")
        } else {
            String::new()
        };
        Err(BenchError::Desync {
            context: format!(
                "the tile sent no frame within {stale:?} of the last sample{full}, so the \
                 samples were not all taken with a video playing; screen:\n{}",
                session.screen_text()
            ),
        })
    }
}

/// Whether `screen` shows a picture as placeholder cells.
///
/// The cell's picture id rides in its foreground colour, which the parsed
/// screen loses: the underline colour written after it is a code the
/// parser reads as a reset. So the cells say a tile is drawn, and the
/// frames are counted from the bytes.
#[must_use]
pub fn tile_drawn(screen: &vt100::Screen) -> bool {
    let (rows, cols) = screen.size();
    (0..rows)
        .flat_map(|row| (0..cols).map(move |col| (row, col)))
        .filter_map(|(row, col)| screen.cell(row, col))
        .any(|cell| cell.contents().starts_with(PLACEHOLDER))
}

/// The pictures' transmissions found in a session's kept bytes, counted
/// as the bytes grow. The tile is the only picture a live-tile row puts
/// on screen, so each one is a frame of its stream.
#[derive(Debug, Default)]
pub struct Transmits {
    /// Where the next count starts reading.
    scanned: usize,
    seen: usize,
}

impl Transmits {
    /// How many transmissions `bytes` holds, given that it grew from the
    /// bytes the last call read. A command cut off at the end of `bytes`
    /// is counted by the call that sees the rest of its head.
    pub fn count(&mut self, bytes: &[u8]) -> usize {
        let mut at = self.scanned;
        while let Some(found) = find(&bytes[at.min(bytes.len())..], TRANSMIT) {
            at += found + TRANSMIT.len();
            self.seen += 1;
        }
        self.scanned = at.max(bytes.len().saturating_sub(TRANSMIT.len() - 1));
        self.seen
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// A frame's transmission by file, as the full tier sends it.
    fn by_file(stream: u32) -> String {
        format!("\x1b[?2026h\x1b_Ga=t,f=32,s=8,v=4,i={stream},t=t,q=2;L3RtcC92aWV3\x1b\\\x1b_Ga=p,U=1,i={stream},p=1,c=4,r=2,q=2\x1b\\\x1b[?2026l")
    }

    /// Counting finds each transmission once however the bytes arrive, and
    /// none in bytes that hold only cells and placements.
    #[test]
    fn transmissions_are_counted_once_per_frame() {
        let bytes = format!("{}\x1b[1;1Hcells{}", by_file(7), by_file(7)).into_bytes();
        assert_eq!(Transmits::default().count(&bytes), 2);
        let mut grown = Transmits::default();
        for end in 1..=bytes.len() {
            grown.count(&bytes[..end]);
        }
        assert_eq!(grown.seen, 2, "a command split across reads");
        assert_eq!(grown.count(&bytes), 2, "a second look counts nothing again");
        let stalled = [bytes.clone(), b"\x1b[2;1Hmore cells".to_vec()].concat();
        assert_eq!(grown.count(&stalled), 2, "cells alone are no frame");
    }

    /// A tile that never opened, or a stream that stopped, fails the row:
    /// the driver run against a terminal that draws no tile, and against
    /// one that drew a tile and two frames and then went quiet.
    #[test]
    fn a_session_with_no_tile_or_a_stalled_stream_fails_the_row() {
        let scratch = view_test_support::ScratchDir::new("live-tile").unwrap();
        let spawn = |shown: &str| {
            BenchSession::spawn(&crate::session::SpawnSpec {
                program: "sh".into(),
                args: vec![
                    "-c".into(),
                    "printf '%s' \"$SHOWN\"; exec cat >/dev/null".into(),
                ],
                env: vec![("SHOWN".into(), shown.into())],
                cwd: Some(scratch.path().to_path_buf()),
                measured_program: None,
            })
            .unwrap()
        };
        let bound = Duration::from_millis(500);

        let mut absent = spawn("an editor and no tile");
        let err = open_tile(&mut absent, scratch.path(), bound).unwrap_err();
        assert!(
            err.to_string().contains("no tile's placeholder cells"),
            "{err}"
        );

        let cell = "\u{10EEEE}\u{305}\u{305}";
        let mut stalled = spawn(&format!(
            "\x1b[38;2;0;0;7m{cell}{cell}\x1b[0m{}{}",
            by_file(7),
            by_file(7)
        ));
        let deadline = view_test_support::host_deadline(Duration::from_secs(10));
        let mut tile = open_tile(&mut stalled, scratch.path(), deadline).unwrap();
        assert_eq!(tile.transmits.seen, 2);
        let err = tile.streaming_within(&mut stalled, bound).unwrap_err();
        assert!(err.to_string().contains("sent no frame"), "{err}");
    }
}
