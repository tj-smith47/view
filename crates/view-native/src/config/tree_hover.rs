//! The `[ui.surfaces.tree]` table, which carries two keys no other surface
//! has: how long the selection rests on a picture before the tree previews
//! it, and how much of the screen that preview takes.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use view_core::config::{discarded_file, Source};
use view_core::native::geometry::{clamp_panel_width, NativeSurface, SurfaceLayout};

use super::resolve::{env_read, layer, ResolvedConfig};
use super::{SurfaceSize, SurfaceTable, ViewConfig};

/// The table both hover keys are written under.
const TABLE: &str = "ui.surfaces.tree";

/// What a `hover_preview_ms` value has to be.
const MS_EXPECTED: &str = "a whole number of milliseconds";

/// What a `hover_preview_size` value has to be.
const SIZE_EXPECTED: &str = "a whole number of percent";

/// How long the selection rests on a picture before it is previewed, when
/// nothing says otherwise.
pub(super) const HOVER_MS_DEFAULT: u64 = 300;

/// The preview's share of the screen when nothing says otherwise: the
/// picture viewer's own float size.
pub(super) const fn hover_size_default() -> u16 {
    SurfaceLayout::default_for(NativeSurface::Image).size
}

/// `[ui.surfaces.tree]`'s wire shape: the keys every surface table carries,
/// and the tree's own two. A table of its own so a hover key written under
/// another surface is reported by the name walk as the unknown key it is
/// there.
#[derive(Debug, Default, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub(super) struct TreeSurfaceTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<SurfaceSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hover_preview_ms: Option<Millis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hover_preview_size: Option<SurfaceSize>,
}

/// A `hover_preview_ms` value as the file wrote it: a whole number of
/// milliseconds, or anything else, kept as written for the notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(super) enum Millis {
    Whole(u64),
    Other(String),
}

impl<'de> Deserialize<'de> for Millis {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = toml::Value::deserialize(deserializer)?;
        Ok(value
            .as_integer()
            .and_then(|ms| u64::try_from(ms).ok())
            .map_or_else(|| Self::Other(value.to_string()), Self::Whole))
    }
}

impl TreeSurfaceTable {
    /// The keys every surface shares, read the way any surface's are.
    pub(super) fn surface(&self) -> SurfaceTable {
        SurfaceTable {
            placement: self.placement.clone(),
            anchor: self.anchor.clone(),
            size: self.size.clone(),
        }
    }
}

/// The tree's picture preview, as every layer resolved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TreeHover {
    pub(super) delay_ms: u64,
    pub(super) size: u16,
    /// Where `hover_preview_ms` and `hover_preview_size` came from.
    pub(super) sources: [Source; 2],
}

fn parse_ms(value: &str) -> Option<u64> {
    value.trim().parse().ok()
}

fn parse_size(value: &str) -> Option<u16> {
    value.trim().parse::<i64>().ok().map(clamp_panel_width)
}

/// Both hover keys with the environment layered over `file`. A value that
/// cannot be read is set aside with a notice and the layer below answers.
pub(super) fn resolve(
    file: &ViewConfig,
    env: &dyn Fn(&str) -> Option<String>,
    notices: &mut Vec<String>,
) -> TreeHover {
    let table = &file.ui.surfaces.tree;
    let file_ms = match &table.hover_preview_ms {
        Some(Millis::Whole(ms)) => Some(*ms),
        Some(Millis::Other(written)) => {
            notices.push(discarded_file(
                written,
                MS_EXPECTED,
                TABLE,
                "hover_preview_ms",
            ));
            None
        }
        None => None,
    };
    let file_size = match &table.hover_preview_size {
        Some(SurfaceSize::Percent(pct)) => Some(clamp_panel_width(*pct)),
        Some(SurfaceSize::Other(written)) => {
            notices.push(discarded_file(
                written,
                SIZE_EXPECTED,
                TABLE,
                "hover_preview_size",
            ));
            None
        }
        None => None,
    };
    let delay = layer(
        None,
        env_read(
            env,
            TABLE,
            "hover_preview_ms",
            MS_EXPECTED,
            parse_ms,
            notices,
        ),
        file_ms,
        HOVER_MS_DEFAULT,
    );
    let size = layer(
        None,
        env_read(
            env,
            TABLE,
            "hover_preview_size",
            SIZE_EXPECTED,
            parse_size,
            notices,
        ),
        file_size,
        hover_size_default(),
    );
    TreeHover {
        delay_ms: delay.value,
        size: size.value,
        sources: [delay.source, size.source],
    }
}

/// The two hover keys' registry rows, which follow the tree's shared ones.
pub(super) fn keys() -> [super::ConfigKey; 2] {
    // leaked for the reason the shared `size` row's derived value is
    let ms: &'static str = Box::leak(HOVER_MS_DEFAULT.to_string().into_boxed_str());
    let size: &'static str = Box::leak(hover_size_default().to_string().into_boxed_str());
    [
        super::ConfigKey {
            table: TABLE,
            key: "hover_preview_ms",
            flag: None,
            derived: Some(ms),
        },
        super::ConfigKey {
            table: TABLE,
            key: "hover_preview_size",
            flag: None,
            derived: Some(size),
        },
    ]
}

/// Which of the two hover keys `table` spelled.
pub(super) fn spelled(table: &TreeSurfaceTable, spelled: &mut Vec<(&'static str, &'static str)>) {
    if table.hover_preview_ms.is_some() {
        spelled.push((TABLE, "hover_preview_ms"));
    }
    if table.hover_preview_size.is_some() {
        spelled.push((TABLE, "hover_preview_size"));
    }
}

impl ResolvedConfig {
    /// One hover key's rendered value and the layer it came from.
    pub(super) fn tree_hover_answer(&self, key: &str) -> Option<(String, Source)> {
        let [ms, size] = self.tree_hover.sources;
        match key {
            "hover_preview_ms" => Some((self.tree_hover.delay_ms.to_string(), ms)),
            "hover_preview_size" => Some((self.tree_hover.size.to_string(), size)),
            _ => None,
        }
    }

    /// How long the tree waits on a picture before previewing it, and how
    /// large the preview is.
    pub(super) fn tree_hover_open(&self) -> (Duration, u16) {
        (
            Duration::from_millis(self.tree_hover.delay_ms),
            self.tree_hover.size,
        )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::time::Duration;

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

    fn row(resolved: &ResolvedConfig, key: &str) -> (String, Source) {
        resolved
            .rows()
            .into_iter()
            .find(|(row, _, _)| row.table == "ui.surfaces.tree" && row.key == key)
            .map(|(_, value, source)| (value, source))
            .expect("the hover keys are reported")
    }

    #[test]
    fn the_tree_previews_a_picture_after_300_ms_at_the_viewers_size() {
        let absent = resolved("", &[]);
        assert_eq!(
            row(&absent, "hover_preview_ms"),
            ("300".to_string(), Source::Derived)
        );
        assert_eq!(
            row(&absent, "hover_preview_size"),
            ("70".to_string(), Source::Derived)
        );
        assert_eq!(absent.open().tree_hover, Duration::from_millis(300));
        assert_eq!(absent.open().tree_hover_size, 70);
    }

    #[test]
    fn the_hover_keys_are_read_from_the_file_and_the_environment() {
        let file = resolved(
            "[ui.surfaces.tree]\nhover_preview_ms = 0\nhover_preview_size = 40\n",
            &[],
        );
        assert_eq!(file.open().tree_hover, Duration::ZERO);
        assert_eq!(file.open().tree_hover_size, 40);
        assert_eq!(
            row(&file, "hover_preview_ms"),
            ("0".to_string(), Source::File)
        );
        let env = resolved(
            "[ui.surfaces.tree]\nhover_preview_ms = 0\n",
            &[("VIEW_UI_SURFACES_TREE_HOVER_PREVIEW_MS", "500")],
        );
        assert_eq!(env.open().tree_hover, Duration::from_millis(500));
        assert_eq!(
            row(&env, "hover_preview_ms"),
            ("500".to_string(), Source::Env)
        );
    }

    #[test]
    fn a_hover_value_that_cannot_be_read_notices_and_defaults() {
        let bad = resolved(
            "[ui.surfaces.tree]\nhover_preview_ms = -5\nhover_preview_size = \"big\"\n",
            &[],
        );
        assert_eq!(bad.open().tree_hover, Duration::from_millis(300));
        assert_eq!(bad.open().tree_hover_size, 70);
        let notices = bad.notices();
        assert!(
            notices
                .iter()
                .any(|n| n.contains("The value -5 of [ui.surfaces.tree] hover_preview_ms")),
            "{notices:?}"
        );
        assert!(
            notices
                .iter()
                .any(|n| n.contains("[ui.surfaces.tree] hover_preview_size")),
            "{notices:?}"
        );
    }

    #[test]
    fn a_hover_key_under_another_surface_is_skipped_by_name() {
        let cfg = ViewConfig::from_toml_str("[ui.surfaces.palette]\nhover_preview_ms = 10\n")
            .expect("a wrong name never fails the file");
        assert_eq!(
            cfg.unknown_names()[0].name,
            "[ui.surfaces.palette] hover_preview_ms"
        );
    }
}
