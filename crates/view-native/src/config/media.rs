//! The `[media]` table: whether audio and video open in the media player,
//! which player that is, and where it plays.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use view_core::config::{discarded_file, Source, BOOL_EXPECTED};
use view_core::native::open::{MediaMode, OpenConfig};

use super::resolve::{env_read, layer, parse_bool, ResolvedConfig};

/// What a `[media] player` value has to be.
const PLAYER_EXPECTED: &str = "a program name or path";

/// What a `[media] mode` value has to be.
const MODE_EXPECTED: &str = "auto, pane or handoff";

/// The `[media]` table's wire shape. Unknown keys are refused, and each key
/// is optional so a document that spelled the default stays
/// distinguishable from one that left the key out.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MediaTable {
    /// Whether audio and video open in the player.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// The player program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player: Option<String>,
    /// Where media plays, as the word the document wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// The media player's resolved settings.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaConfig {
    /// Whether audio and video open in the player.
    pub enabled: bool,
    /// The player program, found on `PATH` when it is a bare name.
    pub player: String,
    /// Where media plays.
    pub mode: MediaMode,
}

impl Default for MediaConfig {
    /// On, playing through `mpv`, in the mode the build picks.
    fn default() -> Self {
        Self {
            enabled: true,
            player: "mpv".to_string(),
            mode: MediaMode::Auto,
        }
    }
}

/// A player value, or `None` for an empty one.
fn parse_player(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_string())
}

/// The `[media]` table with the environment layered over `file`, and where
/// `enabled`, `player` and `mode` came from, in that order. An empty
/// `player` or a `mode` outside the three words in either layer is set
/// aside with a notice and the layer below answers.
pub(super) fn resolve(
    file: &MediaTable,
    env: &dyn Fn(&str) -> Option<String>,
    notices: &mut Vec<String>,
) -> (MediaConfig, [Source; 3]) {
    let enabled = layer(
        None,
        env_read(env, "media", "enabled", BOOL_EXPECTED, parse_bool, notices),
        file.enabled,
        MediaConfig::default().enabled,
    );
    let file_player = file.player.clone().filter(|player| {
        let usable = parse_player(player).is_some();
        if !usable {
            notices.push(discarded_file(
                &format!("{player:?}"),
                PLAYER_EXPECTED,
                "media",
                "player",
            ));
        }
        usable
    });
    let player = layer(
        None,
        env_read(
            env,
            "media",
            "player",
            PLAYER_EXPECTED,
            parse_player,
            notices,
        ),
        file_player,
        MediaConfig::default().player,
    );
    let file_mode = file.mode.as_deref().and_then(|word| {
        let mode = MediaMode::parse(word);
        if mode.is_none() {
            notices.push(discarded_file(
                &format!("{word:?}"),
                MODE_EXPECTED,
                "media",
                "mode",
            ));
        }
        mode
    });
    let mode = layer(
        None,
        env_read(
            env,
            "media",
            "mode",
            MODE_EXPECTED,
            MediaMode::parse,
            notices,
        ),
        file_mode,
        MediaConfig::default().mode,
    );
    let config = MediaConfig {
        enabled: enabled.value,
        player: player.value,
        mode: mode.value,
    };
    (config, [enabled.source, player.source, mode.source])
}

/// One `[media]` key's rendered value and the layer it came from, with
/// `sources` in `enabled`, `player`, `mode` order.
pub(super) fn report(
    key: &str,
    cfg: &MediaConfig,
    sources: [Source; 3],
) -> Option<(String, Source)> {
    let [enabled, player, mode] = sources;
    match key {
        "enabled" => Some((cfg.enabled.to_string(), enabled)),
        "player" => Some((cfg.player.clone(), player)),
        "mode" => Some((cfg.mode.label().to_string(), mode)),
        _ => None,
    }
}

impl ResolvedConfig {
    /// What an open sorts paths into and what plays the media, as every
    /// layer resolved it.
    #[must_use]
    pub fn open(&self) -> OpenConfig {
        let (tree_hover, tree_hover_size) = self.tree_hover_open();
        OpenConfig {
            media: self.media.enabled,
            player: PathBuf::from(&self.media.player),
            media_mode: self.media.mode,
            image: self.image_enabled,
            tree_hover,
            tree_hover_size,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::path::Path;

    use view_core::native::open::{classify, MediaMode, OpenKind};

    use super::*;
    use crate::config::{resolve_with, Overrides, ViewConfig};

    fn resolved(toml: &str, env: &[(&str, &str)]) -> ResolvedConfig {
        let file = ViewConfig::from_toml_str(toml).unwrap();
        let lookup = |name: &str| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        };
        resolve_with(&file, &Overrides::default(), &lookup)
    }

    fn rows(resolved: &ResolvedConfig) -> Vec<(String, String, Source)> {
        resolved
            .rows()
            .into_iter()
            .filter(|(key, _, _)| key.table == "media")
            .map(|(key, value, source)| (key.key.to_string(), value, source))
            .collect()
    }

    fn row(key: &str, value: &str, source: Source) -> (String, String, Source) {
        (key.to_string(), value.to_string(), source)
    }

    #[test]
    fn media_plays_in_mpv_unless_told_otherwise() {
        let absent = resolved("", &[]);
        assert_eq!(
            rows(&absent),
            [
                row("enabled", "true", Source::Derived),
                row("player", "mpv", Source::Derived),
                row("mode", "auto", Source::Derived),
            ]
        );
        assert!(absent.open().media);
        assert_eq!(absent.open().player, Path::new("mpv"));
    }

    #[test]
    fn media_enabled_false_opens_videos_as_text() {
        let off = resolved("[media]\nenabled = false\n", &[]);
        assert_eq!(rows(&off)[0], row("enabled", "false", Source::File));
        assert_eq!(classify(Path::new("clip.mp4"), &off.open()), OpenKind::Text);
        let on = resolved("", &[]);
        assert_eq!(classify(Path::new("clip.mp4"), &on.open()), OpenKind::Media);
    }

    #[test]
    fn env_overrides_the_file_for_media() {
        let both = resolved(
            "[media]\nenabled = false\nplayer = \"/opt/mpv\"\n",
            &[("VIEW_MEDIA_ENABLED", "true"), ("VIEW_MEDIA_PLAYER", "vlc")],
        );
        assert_eq!(
            rows(&both),
            [
                row("enabled", "true", Source::Env),
                row("player", "vlc", Source::Env),
                row("mode", "auto", Source::Derived),
            ]
        );
        let file = resolved("[media]\nplayer = \"/opt/mpv\"\n", &[]);
        assert_eq!(file.open().player, Path::new("/opt/mpv"));
    }

    #[test]
    fn media_mode_auto_is_the_default() {
        let absent = resolved("", &[]);
        assert_eq!(rows(&absent)[2], row("mode", "auto", Source::Derived));
        assert_eq!(absent.open().media_mode, MediaMode::Auto);
        let file = resolved("[media]\nmode = \"handoff\"\n", &[]);
        assert_eq!(rows(&file)[2], row("mode", "handoff", Source::File));
        assert_eq!(file.open().media_mode, MediaMode::Handoff);
        let env = resolved(
            "[media]\nmode = \"handoff\"\n",
            &[("VIEW_MEDIA_MODE", "pane")],
        );
        assert_eq!(rows(&env)[2], row("mode", "pane", Source::Env));
        assert_eq!(env.open().media_mode, MediaMode::Pane);
    }

    #[test]
    fn an_unknown_media_mode_is_set_aside_with_a_notice() {
        let file = resolved("[media]\nmode = \"inline\"\n", &[]);
        assert_eq!(rows(&file)[2], row("mode", "auto", Source::Derived));
        assert!(
            file.notices()
                .iter()
                .any(|n| n.contains("[media] mode") && n.contains("inline")),
            "{:?}",
            file.notices()
        );
        let env = resolved(
            "[media]\nmode = \"pane\"\n",
            &[("VIEW_MEDIA_MODE", "inline")],
        );
        assert_eq!(rows(&env)[2], row("mode", "pane", Source::File));
        assert!(
            env.notices()
                .iter()
                .any(|n| n.contains("VIEW_MEDIA_MODE") && n.contains("inline")),
            "{:?}",
            env.notices()
        );
    }

    #[test]
    fn an_invalid_env_mode_and_an_invalid_file_mode_each_get_a_notice() {
        let both = resolved(
            "[media]\nmode = \"inline\"\n",
            &[("VIEW_MEDIA_MODE", "sideways")],
        );
        assert_eq!(rows(&both)[2], row("mode", "auto", Source::Derived));
        let notices = both.notices();
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(notices
            .iter()
            .any(|n| n.contains("[media] mode") && n.contains("inline")));
        assert!(notices
            .iter()
            .any(|n| n.contains("VIEW_MEDIA_MODE") && n.contains("sideways")));
    }

    #[test]
    fn an_empty_player_is_set_aside_with_a_notice() {
        let empty = resolved("[media]\nplayer = \"\"\n", &[]);
        assert_eq!(rows(&empty)[1], row("player", "mpv", Source::Derived));
        assert!(
            empty.notices().iter().any(|n| n.contains("[media] player")),
            "{:?}",
            empty.notices()
        );
    }
}
