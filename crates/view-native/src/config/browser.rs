//! The `[browser]` table: whether the browser tile opens, which browser it
//! runs, whether that browser keeps its profile, and the page it opens on.

use serde::{Deserialize, Serialize};
use view_core::config::{discarded_file, Source, BOOL_EXPECTED};
use view_core::native::browser_view::{admit_url, BrowserConfig, BLANK};

use super::resolve::{env_read, layer, parse_bool, ResolvedConfig};

/// What a `[browser] binary` value has to be.
const BINARY_EXPECTED: &str = "a program name or path";

/// What a `[browser] profile` value has to be.
const PROFILE_EXPECTED: &str = "ephemeral or persistent";

/// What an unset `[browser] binary` reports: the browser is searched for
/// when the tile opens.
const SEARCHED: &str = "searched";

/// What a `[browser] home` value has to be.
const HOME_EXPECTED: &str = "an http, https or about:blank address";

/// The `[browser]` table's wire shape. A name it does not read is skipped
/// here and reported by the name walk, and each key is optional so a document
/// that spelled the default stays distinguishable from one that left
/// the key out.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct BrowserTable {
    /// Whether the browser tile opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// The browser program, by name or path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// Whether the browser keeps its profile, as the word the document
    /// wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The page the tile opens on, as the document wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
}

/// Whether the browser keeps what a page stores between sessions.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowserProfile {
    /// A fresh profile for each tile, removed when it closes.
    #[default]
    Ephemeral,
    /// One profile kept in view's state folder, logins included.
    Persistent,
}

impl BrowserProfile {
    /// The word a user writes for this profile, and the word a report
    /// prints back.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ephemeral => "ephemeral",
            Self::Persistent => "persistent",
        }
    }

    /// The profile `word` names, or `None` for a word outside the two.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word.trim() {
            "ephemeral" => Some(Self::Ephemeral),
            "persistent" => Some(Self::Persistent),
            _ => None,
        }
    }
}

/// The browser tile's resolved settings.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSettings {
    /// Whether the tile opens.
    pub enabled: bool,
    /// The browser program as named, or `None` to search for one.
    pub binary: Option<String>,
    /// Whether the browser keeps its profile.
    pub profile: BrowserProfile,
    /// The page the tile opens on, already admitted.
    pub home: String,
}

impl Default for BrowserSettings {
    /// On, with a searched-for browser and a fresh profile, opening on the
    /// empty page.
    fn default() -> Self {
        Self {
            enabled: true,
            binary: None,
            profile: BrowserProfile::Ephemeral,
            home: BLANK.to_owned(),
        }
    }
}

/// A binary value, or `None` for an empty one.
fn parse_binary(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_string())
}

/// The `[browser]` table with the environment layered over `file`, and
/// where `enabled`, `binary`, `profile` and `home` came from, in that
/// order. An empty `binary`, a `profile` outside the two words or a `home`
/// [`admit_url`] refuses, in either layer, is set aside with a notice and
/// the layer below answers.
pub(super) fn resolve(
    file: &BrowserTable,
    env: &dyn Fn(&str) -> Option<String>,
    notices: &mut Vec<String>,
) -> (BrowserSettings, [Source; 4]) {
    let derived = BrowserSettings::default();
    let enabled = layer(
        None,
        env_read(
            env,
            "browser",
            "enabled",
            BOOL_EXPECTED,
            parse_bool,
            notices,
        ),
        file.enabled,
        derived.enabled,
    );
    let file_binary = checked(
        file.binary.as_deref(),
        "binary",
        BINARY_EXPECTED,
        notices,
        parse_binary,
    );
    let binary = layer(
        None,
        env_read(
            env,
            "browser",
            "binary",
            BINARY_EXPECTED,
            parse_binary,
            notices,
        )
        .map(Some),
        file_binary.map(Some),
        None,
    );
    let file_profile = checked(
        file.profile.as_deref(),
        "profile",
        PROFILE_EXPECTED,
        notices,
        BrowserProfile::parse,
    );
    let profile = layer(
        None,
        env_read(
            env,
            "browser",
            "profile",
            PROFILE_EXPECTED,
            BrowserProfile::parse,
            notices,
        ),
        file_profile,
        derived.profile,
    );
    let admit = |value: &str| admit_url(value).ok();
    let file_home = checked(file.home.as_deref(), "home", HOME_EXPECTED, notices, admit);
    let env_home = env_read(env, "browser", "home", HOME_EXPECTED, admit, notices);
    let home = layer(None, env_home, file_home, derived.home);
    let settings = BrowserSettings {
        enabled: enabled.value,
        binary: binary.value,
        profile: profile.value,
        home: home.value,
    };
    (
        settings,
        [enabled.source, binary.source, profile.source, home.source],
    )
}

/// The file's `key` parsed by `parse`, or `None`, with a notice, for a value
/// it refuses.
fn checked<T>(
    value: Option<&str>,
    key: &str,
    expected: &str,
    notices: &mut Vec<String>,
    mut parse: impl FnMut(&str) -> Option<T>,
) -> Option<T> {
    let value = value?;
    let parsed = parse(value);
    if parsed.is_none() {
        notices.push(discarded_file(
            &format!("{value:?}"),
            expected,
            "browser",
            key,
        ));
    }
    parsed
}

/// One `[browser]` key's rendered value and the layer it came from, with
/// `sources` in `enabled`, `binary`, `profile`, `home` order. An unset
/// `binary` reads as [`SEARCHED`].
pub(super) fn report(
    key: &str,
    cfg: &BrowserSettings,
    sources: [Source; 4],
) -> Option<(String, Source)> {
    let [enabled, binary, profile, home] = sources;
    match key {
        "enabled" => Some((cfg.enabled.to_string(), enabled)),
        "binary" => Some((
            cfg.binary.clone().unwrap_or_else(|| SEARCHED.to_owned()),
            binary,
        )),
        "profile" => Some((cfg.profile.label().to_string(), profile)),
        "home" => Some((cfg.home.clone(), home)),
        _ => None,
    }
}

impl ResolvedConfig {
    /// The `[browser]` settings the browser tile reads in the pure core.
    #[must_use]
    pub fn browser_config(&self) -> BrowserConfig {
        BrowserConfig::new(self.browser.enabled, self.browser.home.clone())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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
            .filter(|(key, _, _)| key.table == "browser")
            .map(|(key, value, source)| (key.key.to_string(), value, source))
            .collect()
    }

    fn row(key: &str, value: &str, source: Source) -> (String, String, Source) {
        (key.to_string(), value.to_string(), source)
    }

    #[test]
    fn the_browser_is_on_ephemeral_and_opens_on_the_empty_page_by_default() {
        let absent = resolved("", &[]);
        assert_eq!(
            rows(&absent),
            [
                row("enabled", "true", Source::Derived),
                row("binary", "searched", Source::Derived),
                row("profile", "ephemeral", Source::Derived),
                row("home", "about:blank", Source::Derived),
            ]
        );
        assert_eq!(absent.browser, BrowserSettings::default());
        assert_eq!(absent.browser_config(), BrowserConfig::default());
    }

    #[test]
    fn every_browser_key_is_read_from_the_file_and_the_environment() {
        let file = resolved(
            "[browser]\nenabled = false\nbinary = \"/opt/chromium\"\nprofile = \
             \"persistent\"\nhome = \"docs.rs\"\n",
            &[],
        );
        assert_eq!(
            rows(&file),
            [
                row("enabled", "false", Source::File),
                row("binary", "/opt/chromium", Source::File),
                row("profile", "persistent", Source::File),
                row("home", "https://docs.rs", Source::File),
            ]
        );
        assert!(!file.browser_config().enabled);
        let env = resolved(
            "[browser]\nhome = \"docs.rs\"\n",
            &[("VIEW_BROWSER_HOME", "https://example.org")],
        );
        assert_eq!(
            rows(&env)[3],
            row("home", "https://example.org", Source::Env)
        );
    }

    #[test]
    fn a_home_the_tile_refuses_is_set_aside_with_its_reason() {
        let file = resolved("[browser]\nhome = \"file:///etc/passwd\"\n", &[]);
        assert_eq!(rows(&file)[3], row("home", "about:blank", Source::Derived));
        let notices = file.notices();
        assert!(
            notices
                .iter()
                .any(|n| n.contains("[browser] home") && n.contains("file:///etc/passwd")),
            "{notices:?}"
        );
        let env = resolved(
            "[browser]\nhome = \"docs.rs\"\n",
            &[("VIEW_BROWSER_HOME", "javascript:alert(1)")],
        );
        assert_eq!(rows(&env)[3], row("home", "https://docs.rs", Source::File));
        assert!(env
            .notices()
            .iter()
            .any(|n| n.contains("VIEW_BROWSER_HOME")));
    }

    #[test]
    fn an_unknown_profile_and_an_empty_binary_are_set_aside_with_a_notice() {
        let file = resolved("[browser]\nprofile = \"forever\"\nbinary = \"\"\n", &[]);
        assert_eq!(
            rows(&file)[1..3],
            [
                row("binary", "searched", Source::Derived),
                row("profile", "ephemeral", Source::Derived),
            ]
        );
        let notices = file.notices();
        assert!(
            notices
                .iter()
                .any(|n| n.contains("[browser] profile") && n.contains("forever")),
            "{notices:?}"
        );
        assert!(
            notices.iter().any(|n| n.contains("[browser] binary")),
            "{notices:?}"
        );
    }
}
