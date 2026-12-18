//! The media tile: the files one open named, what the player last said
//! about them, and the picture it drew last.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::LiveFrame;
use crate::native::text::{cut_with_mark, text_width};
use crate::native::views::{Span, StyleRole};

/// Process-wide, so an answer for a run a closed tile started never matches
/// the generation of the tile opened after it.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// What the player last said about the run it is playing.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaStatus {
    /// The file's own title, from its tags, or empty where it has none.
    pub title: String,
    /// How far into the file playback is.
    pub position_ms: u64,
    /// How long the file is, or `None` while that is not known.
    pub duration_ms: Option<u64>,
    /// Whether playback is paused.
    pub paused: bool,
    /// The volume, in percent.
    pub volume: u32,
    /// Whether the sound is muted.
    pub muted: bool,
    /// The file's place in the run's list, counted from zero.
    pub index: usize,
    /// How many files the run's list holds.
    pub count: usize,
    /// Whether the file playing has a picture to show: a video, or a
    /// song's cover art.
    pub video: bool,
    /// Whether the player found no sound device and plays without sound.
    pub silent: bool,
}

/// The media tile's state on the overlay stack, in both placements.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct MediaViewState {
    generation: u64,
    paths: Vec<PathBuf>,
    status: Option<MediaStatus>,
    frame: Option<LiveFrame>,
    px: (u32, u32),
    fps: u32,
    /// Whether the run has said that it plays without sound.
    told_silent: bool,
}

impl MediaViewState {
    /// A tile for a run over `paths` that has said nothing yet, or `None`
    /// for an empty list.
    #[must_use]
    pub fn open(paths: Vec<PathBuf>) -> Option<Self> {
        if paths.is_empty() {
            return None;
        }
        Some(Self {
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            paths,
            status: None,
            frame: None,
            px: (0, 0),
            fps: 0,
            told_silent: false,
        })
    }

    /// The generation of the run this tile shows.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The files the run plays, in the order they were opened.
    #[must_use]
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// What the player last said, or `None` before it has said anything.
    #[must_use]
    pub fn status(&self) -> Option<&MediaStatus> {
        self.status.as_ref()
    }

    /// The picture the player drew last, or `None` before it has drawn one.
    #[must_use]
    pub fn frame(&self) -> Option<&LiveFrame> {
        self.frame.as_ref()
    }

    /// Takes the player's report when it is for this tile's run. `false`
    /// for a stale one, which changes nothing.
    pub fn take_status(&mut self, generation: u64, status: MediaStatus) -> bool {
        if generation != self.generation {
            return false;
        }
        if !status.video {
            self.frame = None;
        }
        self.status = Some(status);
        true
    }

    /// Whether the player said the run plays without sound, the first time
    /// it says so.
    pub fn first_silent(&mut self) -> bool {
        let silent = self.status.as_ref().is_some_and(|status| status.silent);
        silent && !std::mem::replace(&mut self.told_silent, true)
    }

    /// Takes a picture the player drew when it is for this tile's run.
    /// `false` for a stale one, and for one that arrives after the player
    /// said the file playing has no picture, which change nothing.
    pub fn take_frame(&mut self, generation: u64, frame: LiveFrame) -> bool {
        let pictureless = self.status.as_ref().is_some_and(|status| !status.video);
        if generation != self.generation || pictureless {
            return false;
        }
        self.frame = Some(frame);
        true
    }

    /// Notes that the run was told the tile is `px` pixels wide and high
    /// and its frames are held to `fps` a second. `false` when that is what
    /// it was last told, which changes nothing.
    pub fn note_video(&mut self, px: (u32, u32), fps: u32) -> bool {
        let moved = std::mem::replace(&mut self.px, px) != px;
        std::mem::replace(&mut self.fps, fps) != fps || moved
    }

    /// The path of the file playing: the one the player names, or the first
    /// before it has named one.
    #[must_use]
    pub fn path(&self) -> &Path {
        let index = self.status.as_ref().map_or(0, |status| status.index);
        self.paths
            .get(index)
            .or_else(|| self.paths.first())
            .map_or(Path::new(""), PathBuf::as_path)
    }

    /// Appends the tile's title to `out`: the playing file's name.
    pub fn write_title(&self, out: &mut String) {
        match self.path().file_name() {
            Some(name) => out.push_str(&name.to_string_lossy()),
            None => out.push_str(&self.path().to_string_lossy()),
        }
    }

    /// The tile's status as groups of spans for a frame edge with `budget`
    /// cells to spare, one blank cell between groups.
    ///
    /// Read left to right: paused or playing with the position and the
    /// length, the title, the volume, and the place in the list. Before the
    /// player has said anything it is the file name alone. When the room
    /// runs short the place in the list goes first, then the volume; the
    /// title is then cut with a mark and goes after that; the position and
    /// length go last, leaving the paused or playing mark. Nothing comes
    /// back wider than `budget`.
    #[must_use]
    pub fn edge_groups(&self, budget: u16) -> Vec<Vec<Span>> {
        let mut name = String::new();
        self.write_title(&mut name);
        let Some(status) = &self.status else {
            return fit(&name, budget)
                .map(|name| vec![Span::new(name, StyleRole::File)])
                .into_iter()
                .collect();
        };
        let mark = if status.paused { "⏸" } else { "▶" };
        let mut time = format!("{mark} {}", clock(status.position_ms));
        if let Some(duration) = status.duration_ms {
            time.push_str(" / ");
            time.push_str(&clock(duration));
        }
        let Some(rest) = budget.checked_sub(text_width(&time)) else {
            return (text_width(mark) <= budget)
                .then(|| vec![Span::new(mark, StyleRole::Ruler)])
                .into_iter()
                .collect();
        };
        let title = if status.title.is_empty() {
            name
        } else {
            status.title.clone()
        };
        let volume = if status.muted {
            format!("vol {}% muted", status.volume)
        } else {
            format!("vol {}%", status.volume)
        };
        let place = (status.count > 1)
            .then(|| format!("{}/{}", status.index.saturating_add(1), status.count));
        // each group after the first costs its cells and the blank before it
        let cost = |text: &str| text_width(text).saturating_add(1);
        let with_volume = cost(&title).saturating_add(cost(&volume));
        let with_place = place
            .as_deref()
            .map(|place| with_volume.saturating_add(cost(place)))
            .filter(|cells| *cells <= rest);
        let mut groups = vec![vec![Span::new(time, StyleRole::Ruler)]];
        if with_volume > rest {
            groups.extend(
                fit(&title, rest.saturating_sub(1))
                    .map(|title| vec![Span::new(title, StyleRole::File)]),
            );
            return groups;
        }
        groups.push(vec![Span::new(title, StyleRole::File)]);
        groups.push(vec![Span::new(volume, StyleRole::Ruler)]);
        if let (Some(place), Some(_)) = (place, with_place) {
            groups.push(vec![Span::new(place, StyleRole::Ruler)]);
        }
        groups
    }
}

/// `text` whole when it fits in `budget` cells, else cut with
/// [`TRUNCATION_MARK`](super::text::TRUNCATION_MARK) to fit, or `None` when
/// not one cell of it fits.
fn fit(text: &str, budget: u16) -> Option<String> {
    let cells = text_width(text);
    if cells <= budget {
        return (cells > 0).then(|| text.to_owned());
    }
    let kept = cut_with_mark(text, budget);
    (!kept.is_empty()).then_some(kept)
}

/// `ms` as a clock reads it: minutes and seconds, with the hours in front
/// from the first hour on.
fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests;
