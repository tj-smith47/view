//! The key registry: every `view.toml` key any crate in this build reads,
//! as plain data.
//!
//! Four mechanisms need the same list -- the file parse, the environment
//! lookup, the flag mapping, and the doctor's provenance row -- and four
//! hand-maintained copies is the drift `[native]` already refuses by
//! resolving against the feature registry rather than against the file.
//! The `[native]` rows here are that same registry walked again, so a
//! feature this build ships can never be missing an environment name.

use std::sync::OnceLock;

use view_core::native::chords;
use view_core::native::geometry::{NativeSurface, SurfaceLayout};
use view_core::native::registry;

/// One config key: where it lives in the file, how a user overrides it,
/// and what an absent value means.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigKey {
    /// The `[table]` the key lives under.
    pub table: &'static str,
    /// The key's own name inside that table.
    pub key: &'static str,
    /// The long flag that overrides this key, when it has one. Most keys
    /// do not: `[native]`'s switches are reached through `--clean` as a
    /// whole table, and a flag per feature is surface with no caller.
    pub flag: Option<&'static str>,
    /// What an absent value resolves to, stated as the text a user would
    /// have written to get the same answer. `None` means the default is
    /// computed outside this crate, and the doctor prints the computed
    /// value beside the word derived.
    pub derived: Option<&'static str>,
}

/// Every key a user may set in `view.toml`, grouped by table:
/// `[ui]`, `[ui.surfaces.<surface>]`, `[engine]`, `[native]`, `[keys]`,
/// `[supervision]`, `[dvr]`, `[media]`, `[image]`, `[browser]`, `[ai]`,
/// `[ai.review]`.
///
/// The scope is the shipped example's own: every key that file documents
/// has a row here, and a row here is a key that file documents
/// (`the_registry_and_the_example_document_the_same_keys` compares the two
/// sets, so neither can grow alone).
///
/// The split between the two resolvers is a contract rather than an
/// accident: the rows whose table this crate parses are answered by
/// `super::ResolvedConfig::rows`, and the `[ai]`/`[ai.review]` rows are
/// metadata only -- that table is parsed and resolved by the crate that
/// owns it, and the bin holds the two to each other, because `view-native`
/// and `view-ai` may not name each other's types.
#[must_use]
pub fn keys() -> &'static [ConfigKey] {
    static KEYS: OnceLock<Vec<ConfigKey>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut rows = vec![
            ConfigKey {
                table: "ui",
                key: "tier",
                flag: Some("--tier"),
                derived: Some(super::AUTO),
            },
            ConfigKey {
                table: "ui",
                key: "theme",
                flag: Some("--theme"),
                derived: Some(super::AUTO),
            },
            ConfigKey {
                table: "ui",
                key: "panes",
                flag: Some("--panes"),
                // no text a user could write names the answer this key
                // derives: `auto` is the absence of a choice, and what it
                // resolves to is whatever the session's own environment
                // says, which is the value the report prints beside the
                // marker that decided it
                derived: None,
            },
            ConfigKey {
                table: "ui",
                key: "gaps",
                flag: None,
                derived: Some("true"),
            },
            ConfigKey {
                table: "ui",
                key: "fit_active",
                flag: None,
                derived: Some("false"),
            },
            ConfigKey {
                table: "ui",
                key: "pill_caps",
                flag: None,
                derived: Some(super::AUTO),
            },
            ConfigKey {
                table: "ui",
                key: "tree_icons",
                flag: None,
                derived: Some(super::AUTO),
            },
            ConfigKey {
                table: "ui",
                key: "tile_titles",
                flag: None,
                derived: Some("{}"),
            },
            ConfigKey {
                table: "ui.tokens",
                key: "accent",
                flag: None,
                derived: Some(super::AUTO),
            },
        ];
        // every surface's own placement, anchor and size, walked off
        // `NativeSurface::ALL` and its own default layout, with no
        // hand-written row per surface, so a new surface's rows exist
        // here the moment it exists in `geometry.rs`
        rows.extend(NativeSurface::ALL.into_iter().flat_map(|surface| {
            let default = SurfaceLayout::default_for(surface);
            // leaked, since a stack buffer cannot outlive this: `derived`
            // is `&'static str`, and this table is built once at startup,
            // so the leak is the one-time cost of the same size string the
            // config crate already keeps constant elsewhere
            let size: &'static str = Box::leak(default.size.to_string().into_boxed_str());
            [
                ConfigKey {
                    table: surface.dotted_table(),
                    key: "placement",
                    flag: None,
                    derived: Some(default.placement.label()),
                },
                ConfigKey {
                    table: surface.dotted_table(),
                    key: "anchor",
                    flag: None,
                    derived: Some(default.anchor.label()),
                },
                ConfigKey {
                    table: surface.dotted_table(),
                    key: "size",
                    flag: None,
                    derived: Some(size),
                },
            ]
            .into_iter()
            .chain(
                (surface == NativeSurface::Tree)
                    .then(super::tree_hover::keys)
                    .into_iter()
                    .flatten(),
            )
        }));
        rows.extend([
            ConfigKey {
                table: "engine",
                key: "nvim_bin",
                flag: Some("--nvim-bin"),
                derived: Some(super::BUNDLED),
            },
            ConfigKey {
                table: "engine",
                key: "appname",
                flag: Some("--appname"),
                // no text a user could write means "whatever NVIM_APPNAME
                // already names": an empty string is a profile named "",
                // not the inherited one
                derived: None,
            },
            ConfigKey {
                table: "engine",
                key: "single_grid",
                flag: Some("--single-grid"),
                derived: Some("false"),
            },
            ConfigKey {
                table: "engine",
                key: "detachable",
                flag: Some("--detachable"),
                derived: Some("false"),
            },
        ]);
        // direction `[native]`'s own resolution walks: a feature this build
        // ships is a config key by construction
        rows.extend(registry::features().iter().map(|feature| ConfigKey {
            table: "native",
            key: feature.id,
            flag: None,
            // the pill's switch follows `[ui] panes`, so no text a user
            // could write names its absent answer: what it derives to
            // depends on the look this session resolved
            derived: if feature.id == "tabline" {
                None
            } else {
                Some(if feature.default_on { "true" } else { "false" })
            },
        }));
        rows.extend([
            ConfigKey {
                table: "native",
                key: "tree_width",
                flag: None,
                derived: Some("30"),
            },
            ConfigKey {
                table: "native",
                key: "tabline_shows",
                flag: None,
                derived: Some("tabs"),
            },
            ConfigKey {
                table: "keys",
                key: "sidebar_wider",
                flag: None,
                derived: Some("<S-Right>, <C-w>>"),
            },
            ConfigKey {
                table: "keys",
                key: "sidebar_narrower",
                flag: None,
                derived: Some("<S-Left>, <C-w><lt>"),
            },
            ConfigKey {
                table: "keys",
                key: "composer_newline",
                flag: None,
                derived: Some("<S-CR>, <M-CR>"),
            },
            ConfigKey {
                table: "keys",
                key: "resize_mode",
                flag: None,
                derived: Some("<C-w>m"),
            },
            ConfigKey {
                table: "keys",
                key: "toggle_gaps",
                flag: None,
                derived: Some("<leader>ug"),
            },
            ConfigKey {
                table: "keys",
                key: "cycle_surfaces",
                flag: None,
                derived: Some("<leader>uw"),
            },
            ConfigKey {
                table: "keys",
                key: "key_log",
                flag: None,
                derived: Some("<leader>fk"),
            },
            ConfigKey {
                table: "keys",
                key: "dvr_scrub",
                flag: None,
                derived: Some("<leader>fv"),
            },
            ConfigKey {
                table: "keys",
                key: "profile",
                flag: None,
                // the pill's switch follows `[ui] panes`, for the same
                // reason: what "auto" derives depends on the environment
                // this session resolved, so no fixed text names it
                derived: None,
            },
            ConfigKey {
                table: "keys",
                key: "desktop_modifier",
                flag: None,
                derived: None,
            },
        ]);
        // the 47 `[keys.desktop]` rows, walked from `desktop_chords()` the
        // way `[native]`'s rows are walked from the feature registry: a
        // chord this build ships is a config key by construction, and the
        // default each row derives depends on the modifier this session
        // resolves, which is not text a user could write down
        rows.extend(chords::desktop_chords().iter().map(|chord| ConfigKey {
            table: "keys.desktop",
            key: chord.id,
            flag: None,
            derived: None,
        }));
        rows.extend([
            ConfigKey {
                table: "supervision",
                key: "auto_restart",
                flag: None,
                derived: Some("true"),
            },
            ConfigKey {
                table: "dvr",
                key: "enabled",
                flag: None,
                derived: Some("false"),
            },
            ConfigKey {
                table: "dvr",
                key: "max_mb",
                flag: None,
                derived: Some("64"),
            },
            ConfigKey {
                table: "media",
                key: "enabled",
                flag: None,
                derived: Some("true"),
            },
            ConfigKey {
                table: "media",
                key: "player",
                flag: None,
                derived: Some("mpv"),
            },
            ConfigKey {
                table: "media",
                key: "mode",
                flag: None,
                derived: Some("auto"),
            },
            ConfigKey {
                table: "media",
                key: "audio_output",
                flag: None,
                derived: Some("auto"),
            },
            ConfigKey {
                table: "image",
                key: "enabled",
                flag: None,
                derived: Some("true"),
            },
            ConfigKey {
                table: "browser",
                key: "enabled",
                flag: None,
                derived: Some("true"),
            },
            ConfigKey {
                table: "browser",
                key: "binary",
                flag: None,
                // searched for on `PATH` and in the application folders when
                // the tile opens, so no fixed text names it
                derived: None,
            },
            ConfigKey {
                table: "browser",
                key: "profile",
                flag: None,
                derived: Some("ephemeral"),
            },
            ConfigKey {
                table: "browser",
                key: "home",
                flag: None,
                derived: Some("about:blank"),
            },
            ConfigKey {
                table: "ai",
                key: "enabled",
                flag: None,
                derived: Some("true"),
            },
            ConfigKey {
                table: "ai",
                key: "agent",
                flag: None,
                derived: Some("claude-code"),
            },
            ConfigKey {
                table: "ai",
                key: "panel_width",
                flag: None,
                derived: Some("30"),
            },
            ConfigKey {
                table: "ai",
                key: "fleet",
                flag: None,
                derived: Some("true"),
            },
            ConfigKey {
                table: "ai.review",
                key: "open_target",
                flag: None,
                derived: Some("current"),
            },
        ]);
        rows
    })
}

/// The environment variable name for a key, derived from its own path so
/// the two can never disagree: `[native] picker` is `VIEW_NATIVE_PICKER`.
///
/// A nested table nests the same way the file spells it, with the dot that
/// separates its segments written as the underscore that separates every
/// other segment of the name: `[ai.review] open_target` is
/// `VIEW_AI_REVIEW_OPEN_TARGET`, exactly as if the table were spelled
/// `[ai_review]`. Nesting deeper adds a segment and nothing else.
///
/// The `VIEW_*` namespace carries members that are not config at all
/// (`VIEW_LOG`, and the harness's own names), so a resolver claims exactly
/// the names this function generates and reads no other.
#[must_use]
pub fn env_name(key: &ConfigKey) -> String {
    format!(
        "VIEW_{}_{}",
        key.table.replace('.', "_").to_uppercase(),
        key.key.to_uppercase()
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::collections::BTreeSet;

    use view_core::native::mappings::Rhs;

    use super::*;

    /// The shipped example, embedded for the reason the loader's own copy
    /// of this constant states: a moved example is a build failure rather
    /// than a runtime read error.
    const EXAMPLE_TOML: &str = include_str!("../../../../view.toml.example");

    /// Every `table.key` pair the shipped example documents, live blocks and
    /// commented-out ones alike -- a key a user is shown is a key a user
    /// will set, whether or not this build reads its table yet.
    ///
    /// A commented line is read exactly like a live one after its leading
    /// `#` comes off, which is what lets the `[ui]`/`[engine]` blocks count.
    /// Prose in the same comment column is told apart by shape rather than
    /// by position: only a line whose whole text before the first `=` is one
    /// bare identifier is a key, so `agent = ["mycli", "--acp"]` inside a
    /// sentence stays prose.
    fn example_keys() -> BTreeSet<(String, String)> {
        let mut table = String::new();
        let mut found = BTreeSet::new();
        for line in EXAMPLE_TOML.lines() {
            let trimmed = line.trim();
            let body = trimmed
                .strip_prefix('#')
                .map_or(trimmed, |rest| rest.trim_start());
            if let Some(name) = body.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
                table = name.to_string();
                continue;
            }
            let Some((key, _)) = body.split_once('=') else {
                continue;
            };
            let key = key.trim();
            if table.is_empty() || key.is_empty() {
                continue;
            }
            if key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                found.insert((table.clone(), key.to_string()));
            }
        }
        found
    }

    /// The registry and the shipped example are the same set of keys, in
    /// both directions and without a count written down anywhere: a key
    /// documented for a user with no row here has no environment name and no
    /// provenance row, and a row here the example never shows is a knob
    /// nobody can find.
    #[test]
    fn the_registry_and_the_example_document_the_same_keys() {
        let registered: BTreeSet<(String, String)> = keys()
            .iter()
            .map(|row| (row.table.to_string(), row.key.to_string()))
            .collect();
        assert_eq!(
            registered,
            example_keys(),
            "the registry and view.toml.example must document the same keys"
        );
    }

    /// The page a person reads the keys from. Read from the manifest
    /// directory so the test sees the file the repository ships.
    const CONFIG_PAGE: &str = "../../docs/config.md";

    /// Every table row of the page as `(table, cells)`, where the table is
    /// the `## [name]` heading above it. The header and separator rows are
    /// not keys and are skipped. A `\|` inside a cell is a pipe of the
    /// cell's own text. A table of rows under any other heading fails.
    fn page_rows(page: &str) -> Vec<(String, Vec<String>)> {
        let mut table = String::new();
        let mut rows = Vec::new();
        for line in page.lines() {
            if line.starts_with('#') {
                table = line
                    .strip_prefix("## [")
                    .and_then(|rest| rest.strip_suffix(']'))
                    .unwrap_or_default()
                    .to_string();
                continue;
            }
            if !line.starts_with('|') {
                continue;
            }
            assert!(
                !table.is_empty(),
                "docs/config.md has a table under a heading that is not `## [name]`: {line}"
            );
            let cells: Vec<String> = line
                .replace("\\|", "\u{1}")
                .trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().replace('\u{1}', "|"))
                .collect();
            let separator = cells
                .iter()
                .all(|c| c.chars().all(|ch| ch == '-' || ch == ':'));
            if separator || cells.first().is_some_and(|c| c == "Key") {
                continue;
            }
            rows.push((table.clone(), cells));
        }
        rows
    }

    /// The words a machine-derived default is written with, per key: what
    /// the page's cell has to say about what the default is read from.
    const DERIVED_WORDS: [(&str, &str, &[&str]); 6] = [
        ("ui", "panes", &["tiles", "tiling window manager", "nvim"]),
        ("engine", "appname", &["NVIM_APPNAME"]),
        ("native", "tabline", &["ui.panes"]),
        ("keys", "profile", &["ssh", "desktop", "editor"]),
        ("keys", "desktop_modifier", &["super", "alt", "kitty"]),
        ("browser", "binary", &["PATH"]),
    ];

    /// `docs/config.md` has one row per registry key, with the key's own
    /// variable, flag and derived default, and no row for anything else.
    /// A default that depends on the machine names what it is read from.
    /// A desktop chord shows its super spelling beside the word super and
    /// its alt spelling beside the word alt, and says what it runs.
    #[test]
    fn the_config_page_lists_every_registry_key_with_its_default() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(CONFIG_PAGE);
        let page = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} cannot be read: {e}", path.display()));
        let rows = page_rows(&page);
        let mut seen = BTreeSet::new();
        for (table, cells) in &rows {
            assert_eq!(
                cells.len(),
                5,
                "[{table}] row has {} cells: {cells:?}",
                cells.len()
            );
            let key = cells[0].trim_matches('`');
            assert!(
                keys()
                    .iter()
                    .any(|row| row.table == table && row.key == key),
                "docs/config.md has a row for [{table}] {key}, which is no registry key"
            );
            assert!(
                seen.insert((table.clone(), key.to_string())),
                "docs/config.md lists [{table}] {key} twice"
            );
        }
        for row in keys() {
            let name = format!("[{}] {}", row.table, row.key);
            let Some((_, cells)) = rows
                .iter()
                .find(|(t, c)| t == row.table && c[0] == format!("`{}`", row.key))
            else {
                panic!("docs/config.md has no row for {name}");
            };
            assert_eq!(
                cells[1],
                row.flag.map_or("none".to_string(), |f| format!("`{f}`")),
                "{name}: the flag cell differs from the registry"
            );
            assert_eq!(
                cells[2],
                format!("`{}`", env_name(row)),
                "{name}: the variable cell differs from the registry"
            );
            match row.derived {
                Some(default) => assert_eq!(
                    cells[3],
                    format!("`{default}`"),
                    "{name}: the default cell differs from the registry's derived default"
                ),
                None if row.table == "keys.desktop" => {
                    let chord = chords::desktop_chords()
                        .iter()
                        .find(|c| c.id == row.key)
                        .expect("a keys.desktop row names a chord");
                    assert_eq!(
                        cells[3],
                        format!(
                            "`{}` with super, `{}` with alt",
                            chord.with_super, chord.with_alt
                        ),
                        "{name}: the default cell pairs the spellings with the wrong modifier"
                    );
                    let runs = match chord.rhs {
                        Rhs::Keys(keys) => format!("Sends `{keys}` to nvim."),
                        _ => format!("Runs `:View {} {}`.", chord.feature, chord.verb),
                    };
                    assert_eq!(
                        cells[4], runs,
                        "{name}: the cell does not say what the chord runs"
                    );
                }
                None => {
                    let words = DERIVED_WORDS
                        .iter()
                        .find(|(t, k, _)| *t == row.table && *k == row.key)
                        .unwrap_or_else(|| {
                            panic!("{name}: no phrases say what its default is read from")
                        })
                        .2;
                    for word in words {
                        assert!(
                            cells[3].contains(word),
                            "{name}: the default cell does not mention {word:?}: {}",
                            cells[3]
                        );
                    }
                }
            }
            assert!(
                !cells[4].is_empty(),
                "{name}: says nothing about leaving it out"
            );
        }
    }

    /// The example ships with its live lines uncommented, so it is parsed
    /// as shipped. It resolves with no environment and no flags to the
    /// answer an empty file gives, and with no notice from any layer, so a
    /// live line holding a value view cannot use fails here. The `[ai]`
    /// rows, which another crate resolves, are compared to the registry's
    /// stated default.
    ///
    /// The example ships `native.tabline`, `native.tree_width`,
    /// `browser.binary`, `engine.appname`, the `size` of the agent,
    /// notifications, image, media and browser surfaces and all 47
    /// `[keys.desktop]` chords as commented lines. The test says nothing
    /// about those.
    #[test]
    fn the_shipped_example_resolves_to_every_derived_default() {
        use super::super::{resolve_with, Overrides, ViewConfig};
        let file = ViewConfig::from_toml_str(EXAMPLE_TOML).expect("the example parses");
        let shipped = resolve_with(&file, &Overrides::default(), &|_| None);
        let empty = resolve_with(&ViewConfig::defaults(), &Overrides::default(), &|_| None);
        assert!(
            shipped.notices().is_empty(),
            "the example holds a value view reports: {:?}",
            shipped.notices()
        );
        assert!(
            shipped.tables.keys.notices().is_empty(),
            "the example holds a key view reports: {:?}",
            shipped.tables.keys.notices()
        );
        assert_eq!(shipped.tables.native.tree_width_notice(), None);
        assert_eq!(shipped.tables.native.tabline_shows_notice(), None);
        let derived = empty.rows();
        for (key, value, _) in shipped.rows() {
            let (_, want, _) = derived
                .iter()
                .find(|(k, _, _)| k.table == key.table && k.key == key.key)
                .expect("both resolutions answer the same keys");
            assert_eq!(
                &value, want,
                "[{}] {}: the example resolves to {value:?}, the derived default is {want:?}",
                key.table, key.key
            );
        }
        let doc: toml::Table = EXAMPLE_TOML.parse().expect("the example is toml");
        for key in keys().iter().filter(|k| k.table.starts_with("ai")) {
            let table = key
                .table
                .split('.')
                .try_fold(&doc, |t, part| t.get(part)?.as_table())
                .expect("the example has the table");
            let written = match table.get(key.key) {
                Some(toml::Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => panic!("[{}] {} is not in the example", key.table, key.key),
            };
            assert_eq!(
                Some(written.as_str()),
                key.derived,
                "[{}] {}: the example writes {written:?}",
                key.table,
                key.key
            );
        }
    }

    #[test]
    fn the_rows_are_grouped_by_table() {
        let mut tables: Vec<&str> = keys().iter().map(|row| row.table).collect();
        tables.dedup();
        let mut once = tables.clone();
        once.sort_unstable();
        once.dedup();
        assert_eq!(
            tables.len(),
            once.len(),
            "a table's rows must be contiguous: {tables:?}"
        );
        assert_eq!(
            tables,
            vec![
                "ui",
                "ui.tokens",
                "ui.surfaces.tree",
                "ui.surfaces.agent",
                "ui.surfaces.palette",
                "ui.surfaces.notifications",
                "ui.surfaces.image",
                "ui.surfaces.media",
                "ui.surfaces.browser",
                "engine",
                "native",
                "keys",
                "keys.desktop",
                "supervision",
                "dvr",
                "media",
                "image",
                "browser",
                "ai",
                "ai.review"
            ],
            "the flag-bearing tables lead, then the file's own, then the sibling crate's"
        );
    }

    #[test]
    fn the_native_rows_are_the_feature_registry_itself() {
        let registered: Vec<&str> = keys()
            .iter()
            .filter(|row| row.table == "native")
            .map(|row| row.key)
            .collect();
        // the switches walked from the registry, then the `[native]` keys
        // that are not switches -- so a feature this build ships is a
        // config key by construction, and nothing else can slip in beside
        // them unnoticed
        let mut expected: Vec<&str> = registry::features().iter().map(|f| f.id).collect();
        expected.extend(["tree_width", "tabline_shows"]);
        assert_eq!(
            registered, expected,
            "a feature this build ships is a config key, in the registry's own order"
        );
    }

    #[test]
    fn env_name_is_derived_from_the_key_path() {
        let mut names = BTreeSet::new();
        for row in keys() {
            let name = env_name(row);
            assert!(
                names.insert(name.clone()),
                "{name} names two different keys"
            );
            assert!(name.starts_with("VIEW_"), "{name} is outside the namespace");
            assert!(
                name.contains(&row.table.replace('.', "_").to_uppercase())
                    && name.contains(&row.key.to_uppercase()),
                "{name} does not spell {}.{}",
                row.table,
                row.key
            );
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()),
                "{name} is not an environment variable name"
            );
        }
        // the names spelled out elsewhere -- the plan's three, and the
        // nested table, whose dot is the one part of the derivation a shape
        // check cannot pin
        let spelled: Vec<String> = keys().iter().map(env_name).collect();
        for expected in [
            "VIEW_UI_TIER",
            "VIEW_NATIVE_PICKER",
            "VIEW_NATIVE_TREE_WIDTH",
            "VIEW_KEYS_SIDEBAR_WIDER",
            "VIEW_SUPERVISION_AUTO_RESTART",
            "VIEW_AI_PANEL_WIDTH",
            "VIEW_AI_REVIEW_OPEN_TARGET",
        ] {
            assert!(
                spelled.iter().any(|name| name == expected),
                "{expected} is not generated by any row: {spelled:?}"
            );
        }
    }

    #[test]
    fn only_the_keys_a_user_reaches_for_mid_session_carry_a_flag() {
        let flagged: Vec<Option<&str>> = keys().iter().map(|row| row.flag).collect();
        assert_eq!(
            flagged.iter().filter(|flag| flag.is_some()).count(),
            7,
            "seven flags, and a row without one is a stated state: {flagged:?}"
        );
        for row in keys().iter().filter(|row| row.flag.is_some()) {
            assert!(
                row.table == "ui" || row.table == "engine",
                "[{}] {} carries a flag; `--clean` is [native]'s whole-table flag",
                row.table,
                row.key
            );
        }
    }

    /// Theme switchers rewrite `[ui] theme` and `[ui.tokens] accent` in a
    /// user's `view.toml` with a text edit, so the two key paths are fixed:
    /// the registry still carries them and a file spelling them still loads
    /// and resolves to what it says.
    #[test]
    fn theme_switcher_key_paths_are_frozen() {
        const BROKEN: &str =
            "renaming or moving this key breaks theme switchers that edit view.toml";
        for (table, key) in [("ui", "theme"), ("ui.tokens", "accent")] {
            assert!(
                keys()
                    .iter()
                    .any(|row| row.table == table && row.key == key),
                "[{table}] {key} is gone from the registry: {BROKEN}"
            );
        }

        let scratch = view_test_support::ScratchDir::new("theme-switcher-keys").expect("scratch");
        let path = scratch.join("view.toml");
        std::fs::write(
            &path,
            "[ui]\ntheme = \"blue\"\n\n[ui.tokens]\naccent = \"#112233\"\n",
        )
        .expect("write view.toml");
        let file = super::super::ViewConfig::load(Some(&path))
            .unwrap_or_else(|e| panic!("the switcher's view.toml no longer loads ({e}): {BROKEN}"));
        let resolved =
            super::super::resolve_with(&file, &super::super::Overrides::default(), &|_| None);

        assert_eq!(
            (resolved.ui.theme.value.as_deref(), resolved.ui.theme.source),
            (Some("blue"), view_core::config::Source::File),
            "[ui] theme no longer resolves from view.toml: {BROKEN}"
        );
        assert_eq!(
            (resolved.ui.tokens.value.accent, resolved.ui.tokens.source),
            (Some(0x0011_2233), view_core::config::Source::File),
            "[ui.tokens] accent no longer resolves from view.toml: {BROKEN}"
        );
    }
}
