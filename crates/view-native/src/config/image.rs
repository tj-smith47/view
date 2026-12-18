//! The `[image]` table: whether pictures open in view's picture viewer.

use serde::{Deserialize, Serialize};
use view_core::config::{Source, BOOL_EXPECTED};

use super::resolve::{env_read, layer, parse_bool};

/// The `[image]` table's wire shape. A name it does not read is skipped
/// here and reported by the name walk, and the key is optional so a document
/// that spelled the default stays distinguishable from one that left
/// it out.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ImageTable {
    /// Whether pictures open in the viewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Whether pictures open in the viewer when nothing says otherwise.
pub(super) const ENABLED_DEFAULT: bool = true;

/// `[image] enabled` with the environment layered over `file`, and where
/// it came from.
pub(super) fn resolve(
    file: &ImageTable,
    env: &dyn Fn(&str) -> Option<String>,
    notices: &mut Vec<String>,
) -> (bool, Source) {
    let enabled = layer(
        None,
        env_read(env, "image", "enabled", BOOL_EXPECTED, parse_bool, notices),
        file.enabled,
        ENABLED_DEFAULT,
    );
    (enabled.value, enabled.source)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::Path;

    use view_core::native::open::{classify, OpenKind};

    use crate::config::{resolve_with, Overrides, ResolvedConfig, Source, ViewConfig};

    fn resolved(toml: &str, env: &[(&str, &str)]) -> ResolvedConfig {
        let file = ViewConfig::from_toml_str(toml).unwrap();
        let lookup = |name: &str| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        };
        resolve_with(&file, &Overrides::default(), &lookup)
    }

    fn enabled_row(resolved: &ResolvedConfig) -> (String, Source) {
        resolved
            .rows()
            .into_iter()
            .find(|(key, _, _)| key.table == "image" && key.key == "enabled")
            .map(|(_, value, source)| (value, source))
            .expect("[image] enabled is a reported key")
    }

    #[test]
    fn pictures_open_in_the_viewer_unless_told_otherwise() {
        let absent = resolved("", &[]);
        assert_eq!(enabled_row(&absent), ("true".to_string(), Source::Derived));
        assert_eq!(
            classify(Path::new("a.png"), &absent.open()),
            OpenKind::Image
        );
    }

    #[test]
    fn image_enabled_false_opens_pictures_as_text() {
        let off = resolved("[image]\nenabled = false\n", &[]);
        assert_eq!(enabled_row(&off), ("false".to_string(), Source::File));
        assert_eq!(classify(Path::new("a.png"), &off.open()), OpenKind::Text);
        let env = resolved(
            "[image]\nenabled = false\n",
            &[("VIEW_IMAGE_ENABLED", "true")],
        );
        assert_eq!(enabled_row(&env), ("true".to_string(), Source::Env));
        assert_eq!(classify(Path::new("a.png"), &env.open()), OpenKind::Image);
    }

    #[test]
    fn a_windowed_viewer_takes_half_the_screen_unless_sized() {
        use view_core::native::geometry::NativeSurface;

        let size = |toml: &str| resolved(toml, &[]).surfaces[NativeSurface::Image.index()].size;
        assert_eq!(size(""), 70);
        assert_eq!(size("[ui.surfaces.image]\nplacement = \"windowed\"\n"), 50);
        assert_eq!(
            size("[ui.surfaces.image]\nplacement = \"windowed\"\nsize = 35\n"),
            35
        );
    }
}
