//! The `[media]` table: whether audio and video open in the media player,
//! and which player that is.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use view_core::config::{discarded_file, Source, BOOL_EXPECTED};
use view_core::native::open::OpenConfig;

use super::resolve::{env_read, layer, parse_bool, ResolvedConfig};

/// What a `[media] player` value has to be.
const PLAYER_EXPECTED: &str = "a program name or path";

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
}

/// The media player's resolved settings.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaConfig {
    /// Whether audio and video open in the player.
    pub enabled: bool,
    /// The player program, found on `PATH` when it is a bare name.
    pub player: String,
}

impl Default for MediaConfig {
    /// On, playing through `mpv`.
    fn default() -> Self {
        Self {
            enabled: true,
            player: "mpv".to_string(),
        }
    }
}

/// A player value, or `None` for an empty one.
fn parse_player(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_string())
}

/// The `[media]` table with the environment layered over `file`, and where
/// `enabled` and `player` came from. An empty `player` in either layer is
/// set aside with a notice and the layer below answers.
pub(super) fn resolve(
    file: &MediaTable,
    env: &dyn Fn(&str) -> Option<String>,
    notices: &mut Vec<String>,
) -> (MediaConfig, Source, Source) {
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
    let config = MediaConfig {
        enabled: enabled.value,
        player: player.value,
    };
    (config, enabled.source, player.source)
}

/// One `[media]` key's rendered value and the layer it came from, with
/// `sources` in `enabled`, `player` order.
pub(super) fn report(
    key: &str,
    cfg: &MediaConfig,
    sources: [Source; 2],
) -> Option<(String, Source)> {
    let [enabled, player] = sources;
    match key {
        "enabled" => Some((cfg.enabled.to_string(), enabled)),
        "player" => Some((cfg.player.clone(), player)),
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

    use view_core::native::open::{classify, OpenKind};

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
            ]
        );
        let file = resolved("[media]\nplayer = \"/opt/mpv\"\n", &[]);
        assert_eq!(file.open().player, Path::new("/opt/mpv"));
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
