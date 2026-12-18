//! What an opened path is: text the engine edits, a picture view shows, or
//! media a player runs. The sort reads the extension alone.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The class an opened path is sorted into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenKind {
    /// A file the engine opens as a buffer.
    Text,
    /// A picture view shows in its image viewer.
    Image,
    /// Audio or video handed to the media player.
    Media,
}

/// One path to open, with the line to put the cursor on when there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTarget {
    /// The path as the user named it.
    pub path: PathBuf,
    /// The 1-based line to open at.
    pub line: Option<u64>,
}

/// Which classes an open may sort a path into, and what serves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenConfig {
    /// `[image] enabled`: pictures open in the image viewer.
    pub image: bool,
    /// `[media] enabled`: audio and video open in the player.
    pub media: bool,
    /// `[media] player`, the program media is handed to.
    pub player: PathBuf,
    /// `[media] mode`: where media plays.
    pub media_mode: MediaMode,
    /// `[ui.surfaces.tree] hover_preview_ms`: how long the tree's selection
    /// rests on a picture before it is previewed. Zero turns the preview
    /// off.
    pub tree_hover: Duration,
    /// `[ui.surfaces.tree] hover_preview_size`: the share of the screen, in
    /// percent of each side, the tree's picture preview takes.
    pub tree_hover_size: u16,
}

impl Default for OpenConfig {
    fn default() -> Self {
        Self {
            image: false,
            media: false,
            player: PathBuf::from("mpv"),
            media_mode: MediaMode::Auto,
            tree_hover: Duration::from_millis(300),
            tree_hover_size: super::geometry::SurfaceLayout::default_for(
                super::geometry::NativeSurface::Image,
            )
            .size,
        }
    }
}

/// Where audio and video play: `[media] mode`.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaMode {
    /// In a tile when the in-pane player can run, handed the terminal
    /// otherwise.
    #[default]
    Auto,
    /// In a tile.
    Pane,
    /// The player is handed the whole terminal until it exits.
    Handoff,
}

impl MediaMode {
    /// The word a user writes for this mode, and the word a report prints
    /// back.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Pane => "pane",
            Self::Handoff => "handoff",
        }
    }

    /// The mode `word` names, or `None` for a word outside the three.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word.trim() {
            "auto" => Some(Self::Auto),
            "pane" => Some(Self::Pane),
            "handoff" => Some(Self::Handoff),
            _ => None,
        }
    }

    /// Whether media opened under this mode plays in a tile: `pane_available`
    /// says the in-pane player can run on this host, and `player` is
    /// `[media] player`. `auto` takes the tile only for the default `mpv`,
    /// since the tile is libmpv and another player is asked for by name.
    #[must_use]
    pub fn plays_in_tile(self, pane_available: bool, player: &Path) -> bool {
        match self {
            Self::Pane => pane_available,
            Self::Auto => pane_available && player == Path::new("mpv"),
            Self::Handoff => false,
        }
    }
}

/// The extensions a picture is named by, lowercase. [`classify`] matches
/// them case-insensitively.
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];
/// The extensions audio and video are named by, lowercase. [`classify`]
/// matches them case-insensitively.
pub const MEDIA_EXTS: &[&str] = &[
    "mp4", "mkv", "webm", "mov", "avi", "m4v", "mp3", "flac", "ogg", "opus", "wav", "m4a",
];

/// The class `path` opens as. Matches the extension case-insensitively,
/// with no look at the content. A class `cfg` leaves off sorts as
/// [`OpenKind::Text`].
#[must_use]
pub fn classify(path: &Path, cfg: &OpenConfig) -> OpenKind {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return OpenKind::Text;
    };
    let listed = |exts: &[&str]| exts.iter().any(|known| known.eq_ignore_ascii_case(ext));
    if cfg.image && listed(IMAGE_EXTS) {
        OpenKind::Image
    } else if cfg.media && listed(MEDIA_EXTS) {
        OpenKind::Media
    } else {
        OpenKind::Text
    }
}

/// Whether `program` names a path, which is run as named, and not a bare
/// name a `PATH` search finds.
#[must_use]
pub fn names_a_path(program: &Path) -> bool {
    program.components().count() > 1
}

/// What a person is told when `player`, `[media] player`, is no program a
/// start can run: a path that is not there, or a name no `PATH` search finds.
#[must_use]
pub fn missing_player_notice(player: &Path) -> String {
    if names_a_path(player) {
        format!(
            "The media player {} was not found. Set [media] player.",
            player.display()
        )
    } else {
        format!(
            "The media player {} was not found on PATH. Set [media] player.",
            player.display()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both_on() -> OpenConfig {
        OpenConfig {
            image: true,
            media: true,
            ..OpenConfig::default()
        }
    }

    #[test]
    fn classify_is_case_insensitive_and_extension_only() {
        let cfg = both_on();
        assert_eq!(classify(Path::new("A.PNG"), &cfg), OpenKind::Image);
        assert_eq!(classify(Path::new("clip.MkV"), &cfg), OpenKind::Media);
        assert_eq!(classify(Path::new("png"), &cfg), OpenKind::Text);
        assert_eq!(classify(Path::new(".png"), &cfg), OpenKind::Text);
        assert_eq!(classify(Path::new("notes.md"), &cfg), OpenKind::Text);
    }

    #[test]
    fn media_plays_in_a_tile_only_where_the_mode_and_the_player_allow_it() {
        let mpv = Path::new("mpv");
        let other = Path::new("vlc");
        assert!(MediaMode::Auto.plays_in_tile(true, mpv));
        assert!(!MediaMode::Auto.plays_in_tile(true, other));
        assert!(!MediaMode::Auto.plays_in_tile(false, mpv));
        assert!(MediaMode::Pane.plays_in_tile(true, other));
        assert!(!MediaMode::Pane.plays_in_tile(false, mpv));
        assert!(!MediaMode::Handoff.plays_in_tile(true, mpv));
    }

    #[test]
    fn classify_returns_text_when_the_class_is_disabled() {
        let off = OpenConfig::default();
        assert_eq!(classify(Path::new("a.png"), &off), OpenKind::Text);
        assert_eq!(classify(Path::new("a.mp4"), &off), OpenKind::Text);
        let images_only = OpenConfig {
            image: true,
            ..OpenConfig::default()
        };
        assert_eq!(classify(Path::new("a.png"), &images_only), OpenKind::Image);
        assert_eq!(classify(Path::new("a.mp4"), &images_only), OpenKind::Text);
    }
}
