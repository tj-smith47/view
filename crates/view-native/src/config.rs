//! Config: the key registry, the file this build parses, and the
//! precedence chain that turns the two into one answer per key.
//!
//! Three parts, in the order a value travels them. `keys` is the
//! registry -- every key a user may set, as plain data, which is what the
//! environment names, the flag mapping and the doctor's provenance rows are
//! all generated from rather than transcribed. This file is the parse: the
//! tables of `view.toml` this build reads, `[native]` for the native
//! features a user has turned off, `[keys]` for which keys resize the
//! sidebars, and `[supervision]` for how far view may go on its own to
//! recover a failed engine. `resolve` is the chain, which layers a flag
//! over an environment variable over that parse over view's own answer, and
//! carries the layer each answer came from.
//!
//! An absent or empty file is every feature at its registry default, so
//! every resolution path that finds nothing to read answers
//! [`NativeConfig::defaults`] rather than failing.
//! The key set of `[native]` is the feature registry itself, never a second
//! list written out here, so a feature can never exist in the table and be
//! unspellable in config.

mod browser;
mod dvr;
mod image;
mod keys;
mod media;
pub mod profile;
mod resolve;
mod surfaces;
mod tree_hover;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

pub use browser::{BrowserProfile, BrowserSettings, BrowserTable};
pub use dvr::{DvrConfig, DvrTable};
pub use image::ImageTable;
pub use keys::{env_name, keys, ConfigKey};
pub use media::{MediaConfig, MediaTable};
pub use resolve::{
    profile_report_value, resolve, resolve_with, Overrides, Resolved, ResolvedConfig,
    ResolvedEngine, ResolvedUi, Source, TierChoice,
};
use serde::{Deserialize, Serialize};
pub use surfaces::surfaces;
use view_core::model::{Panes, TileTitles};
use view_core::native::chords;
use view_core::native::devicons::TreeIcons;
use view_core::native::ext::{self, Ext};
use view_core::native::geometry;
use view_core::native::geometry::NativeSurface;
use view_core::native::keys::{Action, Direction, KeyBindings};
use view_core::native::mappings;
use view_core::native::pill::{PillCaps, TablineShows};
use view_core::native::registry;

/// A resolved on/off answer for every feature in the registry.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeConfig {
    disabled: Vec<&'static str>,
    tree_width: u16,
    tree_width_notice: Option<&'static str>,
    tabline_shows: TablineShows,
    tabline_shows_notice: Option<&'static str>,
}

/// The shape of `view.toml` this crate reads. Unknown top-level tables are
/// ignored rather than rejected: `[ui]`, `[engine]` and `[ai]` belong to
/// other subsystems, and a loader that failed on a sibling's table would
/// make every new table a breaking change here.
///
/// The flip side of ignoring them is that a table nothing reads yet parses
/// exactly like a table nobody will ever read, so the shipped example is
/// what tells a user which is which. This struct is the machine-readable
/// half of that: `loaded_tables` in the tests renders it and takes the key
/// set, so adding a field here *is* the event the example pin fires on.
///
/// `Serialize` is derived for exactly that reason and for no runtime
/// purpose. Round-tripping a `Default` through `toml::Value` is the only
/// way this crate can enumerate its own table names without a second list
/// beside the struct, free to drift from it.
///
/// A field naming a `[table]` this loader reads must stay non-`Option` --
/// a `#[serde(default)]` concrete value, as `native` already is -- for the
/// derived pin to see it at all. `toml`'s serializer emits no key for a
/// `None`, so an `Option`-typed table would round-trip through
/// `toml::Value::try_from(ViewFile::default())` as an absent key: present in
/// the struct, invisible to `loaded_tables`, and free to drift from
/// `EXAMPLE_TOML` without either direction of this file's tests noticing.
#[derive(Debug, Default, Deserialize, Serialize)]
struct ViewFile {
    #[serde(default)]
    native: NativeTable,
    #[serde(default)]
    supervision: SupervisionTable,
    #[serde(default)]
    dvr: DvrTable,
    #[serde(default)]
    media: MediaTable,
    #[serde(default)]
    image: ImageTable,
    #[serde(default)]
    browser: BrowserTable,
    #[serde(default)]
    keys: KeysTable,
    #[serde(default)]
    engine: EngineTable,
    #[serde(default)]
    ui: UiTable,
}

/// The `[ui]` table's wire shape: which rendering tier a session paints at,
/// which colorscheme it runs, how window layout is drawn, and the colours a
/// user names for themselves. Unknown keys are refused, for the reason
/// `[supervision]`'s own check states.
///
/// `tier`, `theme` and `panes` stay `String`-typed here, for the reason
/// [`EngineTable`]'s own do: each vocabulary includes a word that means *no
/// choice* (`"auto"`), which resolution answers, and the same word has to
/// read the same way when it arrives through the environment or a flag.
/// `gaps` has no such word: it is the boolean it looks like.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UiTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    panes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gaps: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fit_active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pill_caps: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tree_icons: Option<String>,
    // a `toml::Value` for `[native] tree_width`'s reason: a map written in
    // the wrong shape is a notice, and the rest of the file still loads
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tile_titles: Option<toml::Value>,
    #[serde(default)]
    tokens: UiTokensTable,
    #[serde(default)]
    surfaces: SurfacesTable,
}

/// The `[ui.surfaces]` tables' wire shape: one table per surface view can
/// draw beside the buffer.
///
/// Non-`Option` for the reason [`UiTable`]'s own fields are: a table this
/// loader reads has to render through `loaded_tables` for the example pin
/// to see it. One field per [`NativeSurface`], read through
/// [`SurfacesTable::get`] so a new surface fails to compile here before
/// it can go unread anywhere else.
#[derive(Debug, Default, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SurfacesTable {
    #[serde(default)]
    tree: tree_hover::TreeSurfaceTable,
    #[serde(default)]
    agent: SurfaceTable,
    #[serde(default)]
    palette: SurfaceTable,
    #[serde(default)]
    notifications: SurfaceTable,
    #[serde(default)]
    image: SurfaceTable,
    #[serde(default)]
    media: SurfaceTable,
    #[serde(default)]
    browser: SurfaceTable,
}

impl SurfacesTable {
    /// `surface`'s own table.
    ///
    /// `NativeSurface` is `#[non_exhaustive]` (it is read from another
    /// crate), so a match here would need a catch-all arm a new surface
    /// falls through silently. The array is typed by
    /// [`NativeSurface::COUNT`] instead, so a new surface fails to compile
    /// here until it has a field of its own.
    fn get(&self, surface: NativeSurface) -> SurfaceTable {
        let tree = self.tree.surface();
        let tables: [&SurfaceTable; NativeSurface::COUNT] = [
            &tree,
            &self.agent,
            &self.palette,
            &self.notifications,
            &self.image,
            &self.media,
            &self.browser,
        ];
        tables
            .get(surface.index())
            .map_or_else(|| tree.clone(), |table| (*table).clone())
    }
}

/// One `[ui.surfaces.<id>]` table: where a surface sits and how much room
/// it takes.
///
/// `placement` and `anchor` stay `String`-typed for the reason
/// [`UiTable`]'s own words do: the vocabulary is view's, a word outside it
/// is a notice and the file still loads, and the same word has to read
/// the same way wherever it was written. `size` is a `toml::Value` for
/// `[native] tree_width`'s reason: a percentage written as `30.0` names a
/// width a person meant, and refusing the document over it would revert
/// every other key in the file for the run.
#[derive(Debug, Default, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SurfaceTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<SurfaceSize>,
}

/// A `size` as the file wrote it: the whole number of percent it names, or
/// the text it wrote instead, which owes a notice.
///
/// Read off a `toml::Value` for `[native] tree_width`'s reason: refusing
/// the document over a width written `30.0` would revert every other key in
/// the file for the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
enum SurfaceSize {
    /// A whole number of percent, before clamping.
    Percent(i64),
    /// Anything else, as the file spelled it.
    Other(String),
}

impl<'de> Deserialize<'de> for SurfaceSize {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = toml::Value::deserialize(deserializer)?;
        Ok(value
            .as_integer()
            .map_or_else(|| Self::Other(value.to_string()), Self::Percent))
    }
}

/// The `[ui.tokens]` table's wire shape: a colour a user names for a role
/// view would otherwise resolve for itself.
///
/// Non-`Option` in [`UiTable`] for the reason [`ViewFile`]'s own table
/// fields are: a table this loader reads has to render through
/// `loaded_tables` for the example pin to see it.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UiTokensTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accent: Option<String>,
}

/// The `[ui.tokens]` table: a colour a user names for a role view resolves
/// for itself otherwise.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiTokens {
    /// The colour marking the active tile, as `0x00RRGGBB`, or `None` to
    /// resolve it from the colorscheme.
    pub accent: Option<u32>,
}

/// The `[ui]` table's resolved answers, as the file gave them.
///
/// Doubly optional on both keys, and the two `None`s say different things:
/// the outer one is the file naming nothing this layer can answer with (an
/// absent key, or a value view could not read -- see [`KeysConfig::notices`]), and
/// the inner one is the file naming `auto`, which is a choice the user did
/// make and which resolves to view deciding. A single `Option` would
/// collapse those, and the collapse is visible: a mistyped tier would
/// resolve as the file's own `auto` and the doctor would print `config file`
/// beside a layer that chose nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct UiFile {
    tier: Option<Option<TierChoice>>,
    theme: Option<Option<String>>,
    /// `Some(None)` is the word `auto`, the same double meaning `tier`
    /// carries.
    panes: Option<Option<Panes>>,
    gaps: Option<bool>,
    fit_active: Option<bool>,
    /// `Some(None)` is the word `auto`, the same double meaning `tier`
    /// carries.
    pill_caps: Option<Option<PillCaps>>,
    /// `Some(None)` is the word `auto`, the same double meaning `tier`
    /// carries.
    tree_icons: Option<Option<TreeIcons>>,
    tile_titles: Option<TileTitles>,
    tokens: Option<UiTokens>,
    /// The `[ui.surfaces]` tables as the file wrote them. Unparsed here:
    /// the words are read by [`surfaces::surfaces`], whose notices reach
    /// the user through the session that asks for the layouts.
    surfaces: SurfacesTable,
    /// What each value this build could not read owes the user, on the same
    /// terms `[native] tree_width` answers under: never a reason to refuse
    /// the file, never a silent fall-through either.
    notices: Vec<String>,
}

/// The word that names view deciding for itself, and therefore the absence
/// of a choice, on every `[ui]` key.
const AUTO: &str = "auto";

/// A tier a user named, `Some(None)` for the word that names the absence of
/// a choice, and `None` for text that names no tier at all -- which falls
/// through to the layer below, for the reason [`resolve::parse_bool`] states.
///
/// Shared by the file, environment and flag layers so one word cannot mean
/// two things depending on where it was written. Surrounding space goes the
/// way the environment layer already drops it.
fn parse_tier(value: &str) -> Option<Option<TierChoice>> {
    match value.trim().to_ascii_lowercase().as_str() {
        AUTO => Some(None),
        "full" => Some(Some(TierChoice::Full)),
        "standard" => Some(Some(TierChoice::Standard)),
        "basic" => Some(Some(TierChoice::Basic)),
        _ => None,
    }
}

/// The colorscheme a value names, or `None` for the word that names the
/// absence of a choice. Any other text is a colorscheme name: nvim owns the
/// vocabulary, and a name this build has never heard of is answered by the
/// engine that has.
///
/// There is no text that means "derive it" beyond `auto` itself, so an empty
/// value names no colorscheme rather than one called "" -- the same rule
/// [`parse_appname`] holds one table over.
fn parse_theme(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && value != AUTO).then(|| value.to_string())
}

/// A look mode a user named, `Some(None)` for the word that names the
/// absence of a choice, and `None` for text that names no mode at all --
/// which falls through to the layer below, the way [`parse_tier`] does.
fn parse_panes(value: &str) -> Option<Option<Panes>> {
    match value.trim().to_ascii_lowercase().as_str() {
        AUTO => Some(None),
        "tiles" => Some(Some(Panes::Tiles)),
        "nvim" => Some(Some(Panes::Nvim)),
        _ => None,
    }
}

/// A pill end a user named, `Some(None)` for the word that names the
/// absence of a choice, and `None` for text that names no end at all, which
/// falls through to the layer below the way [`parse_tier`] does.
fn parse_pill_caps(value: &str) -> Option<Option<PillCaps>> {
    let word = value.trim().to_ascii_lowercase();
    if word == AUTO {
        return Some(None);
    }
    PillCaps::parse(&word).map(Some)
}

/// A tree glyph set a user named, `Some(None)` for the word that names the
/// absence of a choice, and `None` for text that names no set at all, which
/// falls through to the layer below the way [`parse_tier`] does.
fn parse_tree_icons(value: &str) -> Option<Option<TreeIcons>> {
    let word = value.trim().to_ascii_lowercase();
    if word == AUTO {
        return Some(None);
    }
    TreeIcons::parse(&word).map(Some)
}

/// The colour a value names as `0x00RRGGBB`, `Some(None)` for the word that
/// names the absence of a choice, and `None` for text that names no colour
/// at all -- which falls through to the layer below, the way
/// [`parse_tier`] does.
///
/// Only the six-digit hex form nvim's own `guifg` takes, with or without
/// the `#`: a highlight group name would be a second vocabulary resolved
/// against an engine this parse cannot reach.
fn parse_color(value: &str) -> Option<Option<u32>> {
    let value = value.trim();
    if value.eq_ignore_ascii_case(AUTO) {
        return Some(None);
    }
    let digits = value.strip_prefix('#').unwrap_or(value);
    (digits.len() == 6 && digits.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(digits, 16).ok())
        .flatten()
        .map(Some)
}

/// The titles an inline table such as `{ outline = "symbols" }` maps each
/// filetype to, or `None` for text that is no such table, which falls
/// through to the layer below the way [`parse_tier`] does.
fn parse_tile_titles(value: &str) -> Option<TileTitles> {
    let document: toml::Table = format!("titles = {value}").parse().ok()?;
    tile_titles_of(document.get("titles")?)
}

/// The titles a parsed TOML value maps each filetype to, or `None` where
/// it is no table or one of its values is no string.
fn tile_titles_of(value: &toml::Value) -> Option<TileTitles> {
    value
        .as_table()?
        .iter()
        .map(|(filetype, title)| Some((filetype.clone(), title.as_str()?.to_string())))
        .collect()
}

/// `titles` written back as the inline table a user would write to get
/// them, `{}` for none, so the doctor's row reads as the file's own text.
fn render_tile_titles(titles: &TileTitles) -> String {
    if titles.is_empty() {
        return "{}".to_string();
    }
    let entries: Vec<String> = titles
        .iter()
        .map(|(filetype, title)| {
            let bare = filetype
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            let key = if bare && !filetype.is_empty() {
                filetype.clone()
            } else {
                toml::Value::String(filetype.clone()).to_string()
            };
            format!("{key} = {}", toml::Value::String(title.clone()))
        })
        .collect();
    format!("{{ {} }}", entries.join(", "))
}

/// The `[ui]` table's answers with each key's own vocabulary applied, and
/// the notice a value neither vocabulary accepts owes the user.
fn resolve_ui(table: &UiTable) -> UiFile {
    let mut notices = Vec::new();
    let tier = read_key(
        table.tier.as_deref(),
        ("ui", "tier"),
        view_core::config::TIER_EXPECTED,
        parse_tier,
        &mut notices,
    );
    let panes = read_key(
        table.panes.as_deref(),
        ("ui", "panes"),
        view_core::config::PANES_EXPECTED,
        parse_panes,
        &mut notices,
    );
    let pill_caps = read_key(
        table.pill_caps.as_deref(),
        ("ui", "pill_caps"),
        view_core::config::PILL_CAPS_EXPECTED,
        parse_pill_caps,
        &mut notices,
    );
    let tree_icons = read_key(
        table.tree_icons.as_deref(),
        ("ui", "tree_icons"),
        view_core::config::TREE_ICONS_EXPECTED,
        parse_tree_icons,
        &mut notices,
    );
    let tile_titles = table.tile_titles.as_ref().and_then(|value| {
        let titles = tile_titles_of(value);
        if titles.is_none() {
            notices.push(view_core::config::discarded_file(
                &value.to_string(),
                view_core::config::TILE_TITLES_EXPECTED,
                "ui",
                "tile_titles",
            ));
        }
        titles
    });
    let accent = read_key(
        table.tokens.accent.as_deref(),
        ("ui.tokens", "accent"),
        view_core::config::COLOR_EXPECTED,
        parse_color,
        &mut notices,
    );
    UiFile {
        tier,
        theme: table.theme.as_deref().map(parse_theme),
        panes,
        gaps: table.gaps,
        fit_active: table.fit_active,
        pill_caps,
        tree_icons,
        tile_titles,
        // the outer `Some` is the file naming the key at all, which is what
        // keeps a value this build could not read from reading as the file
        // declining the role
        tokens: accent.map(|accent| UiTokens { accent }),
        surfaces: table.surfaces.clone(),
        notices,
    }
}

/// One `[ui]` key read through its own vocabulary, with the notice a value
/// that vocabulary refuses owes the user.
///
/// A refused value never fails the session and never falls through in
/// silence either, the terms every other key already answers on.
fn read_key<T>(
    raw: Option<&str>,
    (table, key): (&str, &str),
    expected: &str,
    parse: impl Fn(&str) -> Option<T>,
    notices: &mut Vec<String>,
) -> Option<T> {
    let raw = raw?;
    let parsed = parse(raw);
    if parsed.is_none() {
        notices.push(view_core::config::discarded_file(raw, expected, table, key));
    }
    parsed
}

/// The `[engine]` table's wire shape: which editor a session spawns, which
/// profile it runs under, and whether it attaches without `ext_multigrid`.
/// Unknown keys are refused rather than ignored, for the reason
/// `[supervision]`'s own check states.
///
/// The first two fields stay `String`-typed here rather than parsed by
/// serde. The vocabulary each accepts includes a word that means *no
/// choice* (`"bundled"`, and the empty profile), which is a resolution
/// answer rather than a type, and the same word has to read the same way
/// when it arrives through the environment instead. `single_grid` has no
/// such word: it is the boolean it looks like.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EngineTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nvim_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    appname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    single_grid: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detachable: Option<bool>,
}

/// The `[engine]` table's resolved answers, as the file gave them.
///
/// `None` is the absence of a choice on every key, and which absence
/// differs per key: an unnamed `nvim_bin` is the bundled layout beside this
/// executable, which only a caller that can look beside its own executable
/// resolves to a path, an unnamed `appname` is whatever profile the
/// process already carries, and an unnamed `single_grid` is the shipped
/// multigrid attach. Whether the file said so at all is
/// [`ViewConfig::spells`]'s answer rather than a third state here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EngineFile {
    nvim_bin: Option<PathBuf>,
    appname: Option<String>,
    single_grid: Option<bool>,
    detachable: Option<bool>,
}

/// The word that names the engine shipped beside this executable, and
/// therefore the absence of a named editor.
const BUNDLED: &str = "bundled";

/// The editor a value names, or `None` for the word that names the layout
/// beside this executable -- which is the same absence-of-a-choice the
/// `[ui]` keys spell `auto`.
///
/// Shared by the file and environment layers so one word cannot mean two
/// things depending on where it was written. Surrounding space goes the way
/// the environment layer already drops it: a name a shell left padded is
/// the name, and an entirely blank one names nothing at all.
fn parse_nvim_bin(value: &str) -> Option<PathBuf> {
    let value = value.trim();
    (!value.is_empty() && value != BUNDLED).then(|| PathBuf::from(value))
}

/// The profile a value names, or `None` when it names none.
///
/// There is no text that means "inherit": leaving the key out is how a user
/// says it, so an empty value is no value rather than a profile named "".
fn parse_appname(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// The `[native]` table's wire shape: the feature switches, whose key set is
/// the registry itself, plus the one key in that table that is not a
/// feature.
///
/// [`Deserialize`] is hand-written rather than derived, and the reason is
/// the error a user reads. A derive would need `#[serde(flatten)]` to hold
/// a key set the registry owns, and `flatten` buffers the whole table
/// through serde's `Content` before typing any value -- which costs every
/// switch in the table its line and column: `notifications = "off"` stops
/// pointing at the value and starts pointing at the `[native]` header,
/// leaving a user to bisect their own file. Reading the map key by key
/// hands each value straight to `toml`'s own deserializer, which spans it.
///
/// `deny_unknown_fields` has no equivalent here and needs none: a key that
/// spells no feature is refused by [`NativeConfig::from_parsed`]'s registry
/// check (bool-valued) or by the visitor below (anything else), and both
/// name the key.
#[derive(Debug, Default, Serialize)]
struct NativeTable {
    /// Optional rather than defaulted, for the reason
    /// [`SupervisionTable`]'s own field states: a document that spelled the
    /// default and one that left the key out resolve to the same width, and
    /// only one of them is the *file's* answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tree_width: Option<u16>,
    /// Never part of the file's own shape -- a resolution detail this
    /// struct carries to its reader -- so it stays out of the rendered
    /// TOML the example's drift guard reads.
    #[serde(skip_serializing)]
    tree_width_notice: Option<&'static str>,
    /// Optional for [`NativeTable::tree_width`]'s reason, and never
    /// serialized because the type it holds is this crate's reading of the
    /// word.
    #[serde(skip_serializing)]
    tabline_shows: Option<TablineShows>,
    #[serde(skip_serializing)]
    tabline_shows_notice: Option<&'static str>,
    #[serde(flatten)]
    features: BTreeMap<String, bool>,
}

/// The `[native]` keys that are not feature switches.
const TREE_WIDTH_KEY: &str = "tree_width";
const TABLINE_SHOWS_KEY: &str = "tabline_shows";

/// What a `tabline_shows` naming neither thing is answered with.
const TABLINE_SHOWS_NOTICE: &str =
    "view: [native] tabline_shows must be \"tabs\" or \"buffers\". The pill names your \
     tabpages this run";

/// What a `tree_width` that is not a whole number is answered with.
const TREE_WIDTH_NOTICE: &str = "view: [native] tree_width must be a whole number of percent. \
     The file tree opens at its default width this run";

/// The width the tree opens at, and the notice a value that is not a whole
/// number owes the user.
///
/// A width never fails the table, for the reason `[ai] panel_width`'s own
/// resolution states: a broken `[native]` reverts every feature switch in
/// the file to its default for the run, which is far more than a mistyped
/// percentage asked for. An integer resolves clamped however far outside
/// the range it is written; anything else opens at the default and says
/// so.
fn resolve_tree_width(value: &toml::Value) -> (u16, Option<&'static str>) {
    match value.as_integer() {
        Some(pct) => (geometry::clamp_panel_width(pct), None),
        None => (geometry::DEFAULT_PANEL_WIDTH_PCT, Some(TREE_WIDTH_NOTICE)),
    }
}

/// What the pill names, and the notice a word neither answer spells owes
/// the user.
///
/// A word never fails the table, for the reason [`resolve_tree_width`]
/// states: one mistyped value in `[native]` would otherwise revert every
/// feature switch in the file for the run.
fn resolve_tabline_shows(value: &toml::Value) -> (TablineShows, Option<&'static str>) {
    match value.as_str().and_then(TablineShows::parse) {
        Some(shows) => (shows, None),
        None => (TablineShows::default(), Some(TABLINE_SHOWS_NOTICE)),
    }
}

impl<'de> Deserialize<'de> for NativeTable {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(NativeTableVisitor)
    }
}

struct NativeTableVisitor;

impl<'de> serde::de::Visitor<'de> for NativeTableVisitor {
    type Value = NativeTable;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "a table of feature switches, each a boolean, optionally with tree_width and \
             tabline_shows",
        )
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut table = NativeTable::default();
        while let Some(key) = map.next_key::<String>()? {
            if key == TREE_WIDTH_KEY {
                let (width, notice) = resolve_tree_width(&map.next_value::<toml::Value>()?);
                table.tree_width = Some(width);
                table.tree_width_notice = notice;
                continue;
            }
            if key == TABLINE_SHOWS_KEY {
                let (shows, notice) = resolve_tabline_shows(&map.next_value::<toml::Value>()?);
                table.tabline_shows = Some(shows);
                table.tabline_shows_notice = notice;
                continue;
            }
            match map.next_value::<bool>() {
                Ok(on) => {
                    table.features.insert(key, on);
                }
                // A registry name given something other than a switch keeps
                // serde's own error, spanned to the offending value.
                Err(e) if registry::is_feature(&key) => return Err(e),
                // A name the registry never heard of is a spelling mistake,
                // not a type mistake, and its value's span points at the
                // half the user did not get wrong -- so this one names the
                // key instead, the way the bool-valued case already does
                // through `from_parsed`. `tree_widht = 30` is the shape
                // this exists for.
                Err(_) => {
                    return Err(serde::de::Error::custom(format!(
                        "[native] {key} names no feature and is neither {TREE_WIDTH_KEY} \
                         nor {TABLINE_SHOWS_KEY}; expected a boolean for one of: {}",
                        known_ids()
                    )))
                }
            }
        }
        Ok(table)
    }
}

/// The `[supervision]` table's wire shape. Unknown keys are refused rather
/// than ignored, for the reason `[native]`'s key check states: a misspelled
/// switch that parses as "leave the default alone" reads to a user exactly
/// like a switch that worked.
///
/// The one field is optional rather than defaulted, so a document that
/// spelled the default and one that left the key out stay distinguishable
/// past the parse: they resolve to the same answer, and only one of them
/// is the *file's* answer (see [`ViewConfig::spells`]).
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SupervisionTable {
    // `skip_serializing_if` is not cosmetic here: `toml`'s serializer
    // refuses a `None`, and `loaded_tables` renders this struct to take
    // the table names this crate reads
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_restart: Option<bool>,
}

/// What `[supervision] auto_restart` answers when nothing names it.
const AUTO_RESTART_DEFAULT: bool = true;

/// How far view may go on its own to recover a failed engine.
///
/// One field, because it is the one genuine choice here: whether a
/// connection observed dead is respawned without asking. The thresholds and
/// the probe cadence behind the detection are internal constants, not knobs
/// -- a number the tool has already sized correctly is not a decision to
/// hand a user.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisionConfig {
    /// `false` surfaces a dead engine and waits for the busy modal's own
    /// `Restart`; the manual choice works either way.
    pub auto_restart: bool,
}

impl Default for SupervisionConfig {
    /// Automatic recovery on: the config-absent default, and what `--clean`
    /// resolves to.
    fn default() -> Self {
        Self {
            auto_restart: AUTO_RESTART_DEFAULT,
        }
    }
}

/// The `[keys]` table's wire shape: one entry per rebindable action, each
/// either a key notation or a list of them. Unknown keys are refused rather
/// than ignored, for the reason `[supervision]`'s own check states.
///
/// The values stay untyped because a spelling this build cannot match must
/// not fail the table (see [`resolve_key_bindings`]), and a typed field
/// would make one a parse error instead.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct KeysTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sidebar_wider: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sidebar_narrower: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    composer_newline: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resize_mode: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    toggle_gaps: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cycle_surfaces: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_log: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dvr_scrub: Option<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    desktop_modifier: Option<String>,
    /// One entry per `[keys.desktop]` row the file spells, keyed by
    /// [`view_core::native::chords::DesktopChord::id`]. Untyped for the
    /// reason the other four fields stay `toml::Value`: a serde map cannot
    /// refuse a key it has never heard of, so an id naming no chord reaches
    /// [`resolve::resolve_with`] as data and the table still loads.
    ///
    /// Non-`Option`, unlike its five siblings above: `[keys.desktop]` is its
    /// own table header, and only a field that always renders
    /// (`UiTokensTable`'s own pattern) reaches `loaded_tables`'s reflection
    /// walk, which is how the example pin knows this table is read.
    #[serde(default)]
    desktop: BTreeMap<String, String>,
}

/// What a `sidebar_wider` naming no key this build can match is answered
/// with; `sidebar_narrower` has its own so the notice names the action the
/// user has to go fix.
const SIDEBAR_WIDER_NOTICE: &str =
    "view: [keys] sidebar_wider must be key notations spelled as nvim spells them, case \
     included (\"<C-w>>\", \"<S-Right>\"), at most two keys each. The sidebars widen \
     on their default keys this run";

/// The narrowing half of [`SIDEBAR_WIDER_NOTICE`].
const SIDEBAR_NARROWER_NOTICE: &str =
    "view: [keys] sidebar_narrower must be key notations spelled as nvim spells them, case \
     included (\"<C-w><\", \"<S-Left>\"), at most two keys each. The sidebars narrow \
     on their default keys this run";

/// The composer's own, on the same terms as [`SIDEBAR_WIDER_NOTICE`].
const COMPOSER_NEWLINE_NOTICE: &str =
    "view: [keys] composer_newline must be key notations spelled as nvim spells them, case \
     included (\"<S-CR>\", \"<M-CR>\"), at most two keys each. The composer breaks a \
     line on its default keys this run";

/// The resize mode's own, on the same terms as [`SIDEBAR_WIDER_NOTICE`].
const RESIZE_MODE_NOTICE: &str =
    "view: [keys] resize_mode must be key notations spelled as nvim spells them, case \
     included (\"<C-w>m\"), at most two keys each. The resize mode opens on its \
     default key this run";

/// What `[keys] toggle_gaps` naming no key this build can register is
/// answered with: unlike the raw intercept the other three actions still
/// resolve through, this key is a real nvim mapping (the claimed-mapping
/// path, `Msg::FeatureInvoke { feature: "ui", verb: "gaps" }`), so its
/// value is one notation, and any nvim left-hand side view can
/// register is well-formed here -- there is no two-raw-keystroke ceiling
/// to fail against.
const TOGGLE_GAPS_NOTICE: &str =
    "view: [keys] toggle_gaps must be one key notation, spelled as nvim spells it \
     (\"<leader>ug\"), with no quote or newline in it. Gaps toggle on the default key \
     this run";

/// The placement cycle's own, on the same terms as [`TOGGLE_GAPS_NOTICE`].
const CYCLE_SURFACES_NOTICE: &str =
    "view: [keys] cycle_surfaces must be one key notation, spelled as nvim spells it \
     (\"<leader>uw\"), with no quote or newline in it. The placement cycle answers on \
     the default key this run";

/// The key log's own, on the same terms as [`TOGGLE_GAPS_NOTICE`].
const KEY_LOG_NOTICE: &str =
    "view: [keys] key_log must be one key notation, spelled as nvim spells it \
     (\"<leader>fk\"), with no quote or newline in it. The key log opens on the default \
     key this run";

/// The DVR scrub's own, on the same terms as [`TOGGLE_GAPS_NOTICE`].
const DVR_SCRUB_NOTICE: &str =
    "view: [keys] dvr_scrub must be one key notation, spelled as nvim spells it \
     (\"<leader>fv\"), with no quote or newline in it. The DVR scrub opens on the \
     default key this run";

/// A `[keys]` action that names one nvim left-hand side: the key the file
/// spells it under, the feature and verb its mapping invokes, and what a
/// value that is no key is answered with.
#[derive(Debug, Clone, Copy)]
pub struct UiKey {
    /// The key under `[keys]`.
    pub key: &'static str,
    /// The feature the mapping invokes.
    pub feature: &'static str,
    /// The verb the mapping invokes.
    pub verb: &'static str,
    notice: &'static str,
}

/// Every single-notation `[keys]` action, in the order
/// `KeysTable::ui_values` and [`KeysConfig::lhs`] hold them.
pub const UI_KEYS: [UiKey; 4] = [
    UiKey {
        key: "toggle_gaps",
        feature: "ui",
        verb: "gaps",
        notice: TOGGLE_GAPS_NOTICE,
    },
    UiKey {
        key: "cycle_surfaces",
        feature: "ui",
        verb: "cycle_surfaces",
        notice: CYCLE_SURFACES_NOTICE,
    },
    UiKey {
        key: "key_log",
        feature: "keys",
        verb: "log",
        notice: KEY_LOG_NOTICE,
    },
    UiKey {
        key: "dvr_scrub",
        feature: "dvr",
        verb: "scrub",
        notice: DVR_SCRUB_NOTICE,
    },
];

impl KeysTable {
    /// The file's value for each of [`UI_KEYS`], in its order.
    fn ui_values(&self) -> [&Option<toml::Value>; UI_KEYS.len()] {
        [
            &self.toggle_gaps,
            &self.cycle_surfaces,
            &self.key_log,
            &self.dvr_scrub,
        ]
    }
}

/// Every `[keys]` entry that rebinds a [`KeyBindings`] action, and the
/// action, in the order `resolve_key_bindings` reads them.
pub const KEY_ACTIONS: [(&str, Action); 4] = [
    ("sidebar_wider", Action::Resize(Direction::Wider)),
    ("sidebar_narrower", Action::Resize(Direction::Narrower)),
    ("composer_newline", Action::ComposerNewline),
    ("resize_mode", Action::ResizeMode),
];

/// The bindings every rebindable action answers to, and the notice each
/// action whose value could not be read owes the user.
///
/// A key never fails the table, for the reason `[native] tree_width`'s own
/// resolution states, and each action falls back on its own: a mistyped
/// `sidebar_wider` leaves a good `sidebar_narrower` as the user wrote it.
fn resolve_key_bindings(table: &KeysTable) -> (KeyBindings, Vec<&'static str>, Vec<&'static str>) {
    let mut keys = KeyBindings::default();
    let mut notices = Vec::new();
    let mut refused = Vec::new();
    let entries: [_; KEY_ACTIONS.len()] = [
        (&table.sidebar_wider, SIDEBAR_WIDER_NOTICE),
        (&table.sidebar_narrower, SIDEBAR_NARROWER_NOTICE),
        (&table.composer_newline, COMPOSER_NEWLINE_NOTICE),
        (&table.resize_mode, RESIZE_MODE_NOTICE),
    ];
    for ((value, notice), (key, action)) in entries.into_iter().zip(KEY_ACTIONS) {
        let Some(value) = value.as_ref() else {
            continue;
        };
        let spellings = match value {
            toml::Value::String(one) => Some(vec![one.clone()]),
            toml::Value::Array(many) => many
                .iter()
                .map(|entry| entry.as_str().map(str::to_string))
                .collect::<Option<Vec<String>>>(),
            _ => None,
        };
        if !spellings.is_some_and(|spellings| keys.rebind(action, &spellings)) {
            notices.push(notice);
            refused.push(key);
        }
    }
    (keys, notices, refused)
}

/// `[keys] toggle_gaps`/`cycle_surfaces`: the lhs replaces the default
/// map's lhs for that feature and verb (`ui gaps`, `ui cycle_surfaces`).
///
/// The key is an nvim mapping, so it may carry any number of keystrokes,
/// and [`view_core::native::mappings::lhs_is_spellable`] is the whole of
/// what a value must pass.
fn resolve_ui_lhs(
    value: &Option<toml::Value>,
    default: &'static str,
    notice: &'static str,
) -> (String, Option<&'static str>) {
    match value {
        None => (default.to_string(), None),
        Some(toml::Value::String(lhs)) if mappings::lhs_is_spellable(lhs) => (lhs.clone(), None),
        Some(_) => (default.to_string(), Some(notice)),
    }
}

/// The `[keys] toggle_gaps`/`cycle_surfaces`/`key_log` value the file named
/// no override for: `default_maps()`'s own row for that feature and verb,
/// read back so the two can never drift apart.
fn default_lhs(feature: &str, verb: &str) -> &'static str {
    view_core::native::mappings::default_maps()
        .iter()
        .find(|spec| spec.feature == feature && spec.verb == verb)
        .map_or("", |spec| spec.lhs.as_ref())
}

/// Which keys perform which action.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysConfig {
    bindings: KeyBindings,
    notices: Vec<&'static str>,
    /// Each `[keys]` key whose value the file layer refused, which holds
    /// its default.
    refused: Vec<&'static str>,
    /// The left-hand side each of [`UI_KEYS`] registers under, in its
    /// order.
    ui_lhs: [String; UI_KEYS.len()],
    /// `[keys] profile`'s raw file answer, carried for
    /// [`resolve::resolve_with`] to layer an environment value and a
    /// derivation over. Its vocabulary (`auto`/`desktop`/`editor`) is
    /// resolved at that layer, since the "auto" answer needs the
    /// environment this struct is not handed.
    profile: Option<String>,
    /// [`Self::profile`]'s own for `[keys] desktop_modifier`.
    desktop_modifier: Option<String>,
    /// `[keys.desktop]` as the file wrote it, unvalidated: which ids exist
    /// and which values are spellable keys are both
    /// [`resolve::resolve_with`]'s own check, since a 47-row map answers
    /// through the same env/file/derived chain every other key does.
    desktop: BTreeMap<String, String>,
}

impl Default for KeysConfig {
    fn default() -> Self {
        Self {
            bindings: KeyBindings::default(),
            notices: Vec::new(),
            refused: Vec::new(),
            ui_lhs: UI_KEYS.map(|ui| default_lhs(ui.feature, ui.verb).to_string()),
            profile: None,
            desktop_modifier: None,
            desktop: BTreeMap::new(),
        }
    }
}

impl KeysConfig {
    /// The keys each action answers to, defaults included for every action
    /// `[keys]` left alone.
    #[must_use]
    pub fn bindings(&self) -> &KeyBindings {
        &self.bindings
    }

    /// One notice per action whose value named no key, or empty when the
    /// table was absent or usable. See `resolve_key_bindings` for why such
    /// a value is a notice rather than the parse error it looks like.
    #[must_use]
    pub fn notices(&self) -> &[&'static str] {
        &self.notices
    }

    /// Whether the file layer refused `[keys] key`'s value, leaving it on
    /// its default.
    pub(crate) fn refused(&self, key: &str) -> bool {
        self.refused.contains(&key)
    }

    /// The left-hand side `ui gaps` registers under: `[keys] toggle_gaps`'s
    /// override, or `default_maps()`'s own row.
    #[must_use]
    pub fn gaps_lhs(&self) -> &str {
        self.lhs("toggle_gaps")
    }

    /// [`Self::gaps_lhs`]'s own for `ui cycle_surfaces`.
    #[must_use]
    pub fn cycle_lhs(&self) -> &str {
        self.lhs("cycle_surfaces")
    }

    /// [`Self::gaps_lhs`]'s own for `keys log`.
    #[must_use]
    pub fn key_log_lhs(&self) -> &str {
        self.lhs("key_log")
    }

    /// [`Self::gaps_lhs`]'s own for `dvr scrub`.
    #[must_use]
    pub fn dvr_lhs(&self) -> &str {
        self.lhs("dvr_scrub")
    }

    /// The left-hand side each of [`UI_KEYS`] registers under, in its
    /// order.
    #[must_use]
    pub fn ui_lhs(&self) -> &[String; UI_KEYS.len()] {
        &self.ui_lhs
    }

    /// The left-hand side the [`UI_KEYS`] row spelled `key` registers
    /// under, or an empty string for a key no row names.
    #[must_use]
    pub fn lhs(&self, key: &str) -> &str {
        UI_KEYS
            .iter()
            .position(|ui| ui.key == key)
            .and_then(|at| self.ui_lhs.get(at))
            .map_or("", String::as_str)
    }

    /// `[keys] profile` exactly as the file wrote it, or `None` for a
    /// silent key -- `"auto"` included, since collapsing it here would lose
    /// the difference between a file that spelled `"auto"` and one that
    /// said nothing.
    #[must_use]
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }

    /// [`Self::profile`]'s own for `[keys] desktop_modifier`.
    #[must_use]
    pub fn desktop_modifier(&self) -> Option<&str> {
        self.desktop_modifier.as_deref()
    }

    /// `[keys.desktop]` exactly as the file wrote it, id to key notation,
    /// ids the registry does not recognize included.
    #[must_use]
    pub fn desktop(&self) -> &BTreeMap<String, String> {
        &self.desktop
    }
}

/// Everything `view.toml` resolves to for this build, parsed in one pass.
///
/// One read and one parse, not one per table: two loaders over the same file
/// would each own an error path for the same unreadable file, and a caller
/// would have to decide which of the two answers to believe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewConfig {
    /// The `[native]` table's resolved answers.
    pub native: NativeConfig,
    /// The `[supervision]` table's resolved answers.
    pub supervision: SupervisionConfig,
    /// The `[dvr]` table's answers. Read from the document alone, this is
    /// the file layer; the resolver's tables carry the environment over it.
    pub dvr: DvrConfig,
    /// The `[dvr]` table as the document wrote it, which the resolver
    /// layers the environment over and range-checks.
    dvr_file: DvrTable,
    /// The `[media]` table as the document wrote it.
    media_file: MediaTable,
    /// The `[image]` table as the document wrote it.
    image_file: ImageTable,
    /// The `[browser]` table as the document wrote it.
    browser_file: BrowserTable,
    /// The `[keys]` table's resolved answers.
    pub keys: KeysConfig,
    /// The `[engine]` table's answers. Crate-private, unlike its
    /// neighbours: no consumer reads the file's engine answers directly --
    /// they read the resolved ones, where a flag and the environment have
    /// already had their say over which editor a session actually spawns.
    engine: EngineFile,
    /// The `[ui]` table's answers. Crate-private for the reason
    /// [`Self::engine`] is: no consumer reads the file's `[ui]` answers
    /// directly -- they read the resolved ones, where a flag and the
    /// environment have already had their say over the tier a session paints
    /// at and the colorscheme it runs.
    ui: UiFile,
    /// Which `table.key` pairs the document spelled at all. A key written
    /// at the value it already defaults to resolves the same either way,
    /// and only one of the two is the file's own answer -- which is the
    /// difference between "your config turned this off" and "view did".
    spelled: Vec<(&'static str, &'static str)>,
}

impl ViewConfig {
    /// Every default: the config-absent answer for every table.
    #[must_use]
    pub fn defaults() -> Self {
        Self {
            native: NativeConfig::defaults(),
            supervision: SupervisionConfig::default(),
            dvr: DvrConfig::default(),
            dvr_file: DvrTable::default(),
            media_file: MediaTable::default(),
            image_file: ImageTable::default(),
            browser_file: BrowserTable::default(),
            keys: KeysConfig::default(),
            engine: EngineFile::default(),
            ui: UiFile::default(),
            spelled: Vec::new(),
        }
    }

    /// Whether the document spelled `table.key` at all, as opposed to
    /// leaving it to its default. The resolver reads this to tell a file
    /// that agreed with the default from a file that said nothing: both
    /// answer the same value, and only the first came from the file.
    pub(crate) fn spells(&self, table: &str, key: &str) -> bool {
        self.spelled
            .iter()
            .any(|(spelled_table, spelled_key)| *spelled_table == table && *spelled_key == key)
    }

    /// Parses every table this build reads out of one TOML document.
    ///
    /// # Errors
    ///
    /// Returns [`NativeConfigError`] on invalid TOML, a `[native]` key that
    /// names no feature, or an unknown key inside `[supervision]`.
    pub fn from_toml_str(s: &str) -> Result<Self, NativeConfigError> {
        // boxed: `toml::de::Error` is 128+ bytes on the msvc ABI, which
        // makes every `Result<_, NativeConfigError>` in this module a
        // large-error return there (`clippy::result_large_err`)
        let file: ViewFile = toml::from_str(s).map_err(|e| NativeConfigError::Toml(Box::new(e)))?;
        let (bindings, mut notices, mut refused) = resolve_key_bindings(&file.keys);
        let mut ui_lhs: [String; UI_KEYS.len()] = Default::default();
        for ((slot, ui), value) in ui_lhs.iter_mut().zip(UI_KEYS).zip(file.keys.ui_values()) {
            let (lhs, notice) = resolve_ui_lhs(value, default_lhs(ui.feature, ui.verb), ui.notice);
            *slot = lhs;
            refused.extend(notice.map(|_| ui.key));
            notices.extend(notice);
        }
        Ok(Self {
            native: NativeConfig::from_parsed(&file)?,
            supervision: SupervisionConfig {
                auto_restart: file
                    .supervision
                    .auto_restart
                    .unwrap_or(AUTO_RESTART_DEFAULT),
            },
            dvr: dvr::resolve(&file.dvr, &|_| None, &mut Vec::new()).0,
            dvr_file: file.dvr.clone(),
            media_file: file.media.clone(),
            image_file: file.image.clone(),
            browser_file: file.browser.clone(),
            keys: KeysConfig {
                bindings,
                notices,
                refused,
                ui_lhs,
                profile: file.keys.profile.clone(),
                desktop_modifier: file.keys.desktop_modifier.clone(),
                desktop: file.keys.desktop.clone(),
            },
            engine: EngineFile {
                nvim_bin: file.engine.nvim_bin.as_deref().and_then(parse_nvim_bin),
                appname: file.engine.appname.as_deref().and_then(parse_appname),
                single_grid: file.engine.single_grid,
                detachable: file.engine.detachable,
            },
            ui: resolve_ui(&file.ui),
            spelled: spelled_keys(&file),
        })
    }

    /// Reads `view.toml` from `config_path`, or every default when there is
    /// no path to read or no file at it.
    ///
    /// # Errors
    ///
    /// Returns [`NativeConfigError`] when the file exists but cannot be read
    /// or parsed; the error names the path in both cases.
    pub fn load(config_path: Option<&Path>) -> Result<Self, NativeConfigError> {
        let Some(path) = config_path else {
            return Ok(Self::defaults());
        };
        match std::fs::read_to_string(path) {
            // a parse failure that came from a file names that file: a bare
            // line/column is not actionable when a user has more than one
            // config in play, and the read failure one arm below already
            // answers with the path
            Ok(s) => Self::from_toml_str(&s).map_err(|e| match e {
                NativeConfigError::Toml(source) => NativeConfigError::ParseFile {
                    path: path.to_path_buf(),
                    source,
                },
                other => other,
            }),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Self::defaults()),
            Err(source) => Err(NativeConfigError::Read {
                path: path.to_path_buf(),
                source,
            }),
        }
    }
}

impl NativeConfig {
    /// Every feature on, whatever its registry default: the shape a caller
    /// that means "every takeover live" asks for.
    ///
    /// Not the config-absent answer -- that is [`Self::defaults`], which
    /// resolves each feature to its own `default_on`. The two differ from
    /// the moment the registry carries one default-off row, and a caller
    /// that wants the answer a user with no `view.toml` gets wants the
    /// other one.
    pub fn all_enabled() -> Self {
        Self {
            disabled: Vec::new(),
            tree_width: geometry::DEFAULT_PANEL_WIDTH_PCT,
            tree_width_notice: None,
            tabline_shows: TablineShows::default(),
            tabline_shows_notice: None,
        }
    }

    /// Every feature at its registry default: the config-absent answer, and
    /// what `--clean` resolves to.
    pub fn defaults() -> Self {
        Self {
            disabled: registry::features()
                .iter()
                .filter(|f| !f.default_on)
                .map(|f| f.id)
                .collect(),
            tree_width: geometry::DEFAULT_PANEL_WIDTH_PCT,
            tree_width_notice: None,
            tabline_shows: TablineShows::default(),
            tabline_shows_notice: None,
        }
    }

    /// Parses a `[native]` table. Unknown keys are an error, not a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`NativeConfigError`] on invalid TOML or a key that names no
    /// feature in the registry.
    pub fn from_toml_str(s: &str) -> Result<Self, NativeConfigError> {
        ViewConfig::from_toml_str(s).map(|cfg| cfg.native)
    }

    /// The `[native]` half of an already-parsed document.
    fn from_parsed(file: &ViewFile) -> Result<Self, NativeConfigError> {
        // serde's `deny_unknown_fields` cannot express this key set: the
        // legal keys are the registry's rows, and a struct field per
        // feature would be a second copy of the table free to drift from
        // it. Cross-checking the parsed keys against the registry keeps one
        // source of truth and still refuses a typo instead of reading it as
        // "that feature stays on".
        for key in file.native.features.keys() {
            if !registry::is_feature(key) {
                return Err(NativeConfigError::UnknownFeature {
                    key: key.clone(),
                    known: known_ids(),
                });
            }
        }
        // resolution walks the registry, not the file, so an absent key
        // resolves to that feature's own default by construction
        let disabled = registry::features()
            .iter()
            .filter(|f| {
                !file
                    .native
                    .features
                    .get(f.id)
                    .copied()
                    .unwrap_or(f.default_on)
            })
            .map(|f| f.id)
            .collect();
        Ok(Self {
            disabled,
            // already resolved and clamped where the value was read, so the
            // number here is the number the tree opens at
            tree_width: file
                .native
                .tree_width
                .unwrap_or(geometry::DEFAULT_PANEL_WIDTH_PCT),
            tree_width_notice: file.native.tree_width_notice,
            tabline_shows: file.native.tabline_shows.unwrap_or_default(),
            tabline_shows_notice: file.native.tabline_shows_notice,
        })
    }

    /// Reads `view.toml` from `config_path`, or [`NativeConfig::defaults`]
    /// when there is no path to read or no file at it. An absent file is
    /// every feature at its registry default; an unparseable one is an
    /// error the CLI reports.
    ///
    /// # Errors
    ///
    /// Returns [`NativeConfigError`] when the file exists but cannot be read
    /// or parsed; the error names the path in both cases.
    pub fn load(config_path: Option<&Path>) -> Result<Self, NativeConfigError> {
        ViewConfig::load(config_path).map(|cfg| cfg.native)
    }

    /// Whether the feature named `id` is enabled. An id that names no
    /// feature, and is not
    /// [`view_core::native::mappings::is_reachable_feature`]'s one other
    /// case -- a feature whose own enabled state lives outside `[native]`
    /// entirely, so `disabled` structurally can never carry a switch for it
    /// -- either is not enabled: nothing in the build can act on it.
    ///
    /// The second case matters for `register_plan` ([`crate::mappings`]):
    /// such a feature's default key must still be registered from here, or
    /// `is_feature` alone would read the structural absence of a `[native]`
    /// switch as "disabled" and silently drop a key `default_maps` and
    /// `:View`'s own completion both still advertise as live. Whether that
    /// feature's key is *itself* also gated on its own real enabled bit is a
    /// question this method has no way to answer -- it knows only that
    /// `[native]` is not where that bit lives.
    #[must_use]
    pub fn enabled(&self, id: &str) -> bool {
        view_core::native::mappings::is_reachable_feature(id) && !self.disabled.contains(&id)
    }

    /// The share of the terminal width the tree sidebar opens at, in
    /// percent, already clamped to the range the resize keys work in
    /// ([`geometry::clamp_panel_width`]) -- a `view.toml` asking for 5, 95
    /// or -5 opens at the nearest end rather than refusing to start the
    /// editor.
    #[must_use]
    pub fn tree_width(&self) -> u16 {
        self.tree_width
    }

    /// What a `tree_width` that is not a whole number owes the user, or
    /// `None` when the key was absent or usable. See `resolve_tree_width`
    /// for why such a value is a notice rather than the parse error it
    /// looks like.
    #[must_use]
    pub fn tree_width_notice(&self) -> Option<&'static str> {
        self.tree_width_notice
    }

    /// What the pill names while one tabpage is open. A second tabpage is
    /// named whatever this says, which [`TablineShows::Buffers`] states.
    #[must_use]
    pub fn tabline_shows(&self) -> TablineShows {
        self.tabline_shows
    }

    /// What a `tabline_shows` naming neither answer owes the user, or
    /// `None` when the key was absent or usable.
    #[must_use]
    pub fn tabline_shows_notice(&self) -> Option<&'static str> {
        self.tabline_shows_notice
    }
}

/// The `ext_*` options a session running `cfg` requests at
/// `nvim_ui_attach`, in attach order: the surfaces `[native]` leaves
/// externalized, then [`Ext::Multigrid`] unless `[engine] single_grid`
/// asked for the fallback.
///
/// The surface half is what makes "turning a native feature off returns
/// that surface to your plugins" literally true rather than merely true of
/// view's own rendering: a plugin that inspects the attached UI's `ext_*`
/// flags and stands down (or refuses to run) sees a UI it supports.
///
/// Written as a filter over [`ext::ALL`] rather than as a list built up
/// switch by switch, and the gate is each surface's own
/// [`Ext::feature`], so a surface this build learns to externalize is
/// attached unconditionally until it names the switch that decides it --
/// the same direction `[native]` resolution itself walks, where an absent
/// answer is the feature's own default.
///
/// Takes the whole resolved document rather than one table's slice of it
/// because the set answers to two tables: `[native]` decides the surfaces
/// and `[engine]` decides the addressing.
#[must_use]
pub fn ext_surfaces(cfg: &ResolvedConfig) -> Vec<Ext> {
    let native = &cfg.tables.native;
    let mut set = ext::attached_under(|id| native.enabled(id));
    // multigrid is the shipped mode; the knob exists because this is the
    // protocol's roughest corner and a user needs one line to get out
    if !cfg.engine.single_grid.value {
        set.push(Ext::Multigrid);
    }
    set
}

/// Which `table.key` pairs a parsed document actually spelled.
///
/// Only keys the registry carries: a `[native]` key that names no feature
/// has already failed the parse by the time this runs, and a table this
/// crate does not read has no key to attribute. Every key of every table
/// this crate *does* read owes an entry here --
/// `every_key_this_crate_parses_records_whether_the_file_spelled_it` walks
/// the registry against [`ViewFile`]'s own rendered shape, so a table
/// gaining a loader gains this obligation mechanically rather than by
/// somebody remembering.
fn spelled_keys(file: &ViewFile) -> Vec<(&'static str, &'static str)> {
    let mut spelled: Vec<(&'static str, &'static str)> = registry::features()
        .iter()
        .filter(|feature| file.native.features.contains_key(feature.id))
        .map(|feature| ("native", feature.id))
        .collect();
    if file.native.tree_width.is_some() {
        spelled.push(("native", TREE_WIDTH_KEY));
    }
    if file.native.tabline_shows.is_some() {
        spelled.push(("native", TABLINE_SHOWS_KEY));
    }
    for (key, value) in [
        ("sidebar_wider", &file.keys.sidebar_wider),
        ("sidebar_narrower", &file.keys.sidebar_narrower),
        ("composer_newline", &file.keys.composer_newline),
        ("resize_mode", &file.keys.resize_mode),
    ]
    .into_iter()
    .chain(UI_KEYS.iter().map(|ui| ui.key).zip(file.keys.ui_values()))
    {
        if value.is_some() {
            spelled.push(("keys", key));
        }
    }
    if file.keys.profile.is_some() {
        spelled.push(("keys", "profile"));
    }
    if file.keys.desktop_modifier.is_some() {
        spelled.push(("keys", "desktop_modifier"));
    }
    for chord in chords::desktop_chords() {
        if file.keys.desktop.contains_key(chord.id) {
            spelled.push(("keys.desktop", chord.id));
        }
    }
    let set = [
        (
            "supervision",
            "auto_restart",
            file.supervision.auto_restart.is_some(),
        ),
        ("dvr", "enabled", file.dvr.enabled.is_some()),
        ("dvr", "max_mb", file.dvr.max_mb.is_some()),
        ("media", "enabled", file.media.enabled.is_some()),
        ("media", "player", file.media.player.is_some()),
        ("media", "mode", file.media.mode.is_some()),
        ("image", "enabled", file.image.enabled.is_some()),
        ("browser", "enabled", file.browser.enabled.is_some()),
        ("browser", "binary", file.browser.binary.is_some()),
        ("browser", "profile", file.browser.profile.is_some()),
        ("browser", "home", file.browser.home.is_some()),
        // the wire value's presence, not the resolved one's: `nvim_bin =
        // "bundled"` resolves to the same absent path a missing key does, and
        // only one of the two is the file's own answer
        ("engine", "nvim_bin", file.engine.nvim_bin.is_some()),
        ("engine", "appname", file.engine.appname.is_some()),
        ("engine", "single_grid", file.engine.single_grid.is_some()),
        ("engine", "detachable", file.engine.detachable.is_some()),
    ];
    spelled.extend(
        set.into_iter()
            .filter(|&(.., set)| set)
            .map(|(table, key, _)| (table, key)),
    );
    if file.ui.tier.is_some() {
        spelled.push(("ui", "tier"));
    }
    if file.ui.theme.is_some() {
        spelled.push(("ui", "theme"));
    }
    if file.ui.panes.is_some() {
        spelled.push(("ui", "panes"));
    }
    if file.ui.gaps.is_some() {
        spelled.push(("ui", "gaps"));
    }
    if file.ui.fit_active.is_some() {
        spelled.push(("ui", "fit_active"));
    }
    if file.ui.pill_caps.is_some() {
        spelled.push(("ui", "pill_caps"));
    }
    if file.ui.tree_icons.is_some() {
        spelled.push(("ui", "tree_icons"));
    }
    if file.ui.tile_titles.is_some() {
        spelled.push(("ui", "tile_titles"));
    }
    if file.ui.tokens.accent.is_some() {
        spelled.push(("ui.tokens", "accent"));
    }
    for surface in NativeSurface::ALL {
        let table = file.ui.surfaces.get(surface);
        for (key, spelled_here) in [
            ("placement", table.placement.is_some()),
            ("anchor", table.anchor.is_some()),
            ("size", table.size.is_some()),
        ] {
            if spelled_here {
                spelled.push((surface.dotted_table(), key));
            }
        }
    }
    tree_hover::spelled(&file.ui.surfaces.tree, &mut spelled);
    spelled
}

/// Every registry id, comma separated, for an error message that shows a
/// user what they could have written instead.
fn known_ids() -> String {
    registry::features()
        .iter()
        .map(|f| f.id)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Everything that can go wrong resolving the `[native]` table.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum NativeConfigError {
    /// The config file exists but could not be read.
    #[error("could not read config file {path}: {source}")]
    Read {
        /// The path that failed to read.
        path: PathBuf,
        /// The underlying filesystem error.
        source: std::io::Error,
    },
    /// A config file exists and was read, but is not valid TOML, or a
    /// `[native]` value in it is not a boolean.
    #[error("could not parse config file {path}: {source}")]
    ParseFile {
        /// The path whose contents failed to parse.
        path: PathBuf,
        /// The underlying TOML error, with its line and column.
        source: Box<toml::de::Error>,
    },
    /// TOML given directly as a string is not valid, or a `[native]` value
    /// in it is not a boolean. No path: there is no file behind it.
    #[error(transparent)]
    Toml(#[from] Box<toml::de::Error>),
    /// A key inside `[native]` names no feature in the registry.
    #[error("unknown key `{key}` in [native]: no such native feature (known: {known})")]
    UnknownFeature {
        /// The key as the user spelled it.
        key: String,
        /// Every id the registry does know, comma separated.
        known: String,
    },
}

/// Every `Result` in this module carries `NativeConfigError` by value, so a
/// variant growing past `clippy::result_large_err`'s 128-byte threshold is a
/// lint failure rather than a review note -- and it fires per target ABI, so
/// the first host to see it can be one nobody builds on daily (msvc reads
/// `toml::de::Error` as 128+ bytes where linux-gnu does not).
const _: () = assert!(std::mem::size_of::<NativeConfigError>() <= 128);

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::collections::BTreeSet;

    use super::*;
    use view_core::native::keys::Resolved;

    /// One document resolved against an empty environment and no flags,
    /// which is the shape the ext set now answers to. The environment is
    /// suppressed rather than read: a host exporting `VIEW_ENGINE_*` must
    /// not be able to answer for the layer these legs are about.
    fn resolved(toml: &str) -> ResolvedConfig {
        let file = ViewConfig::from_toml_str(toml).unwrap();
        resolve_with(&file, &Overrides::default(), &|_| None)
    }

    #[test]
    fn an_absent_config_attaches_the_shipped_set() {
        assert_eq!(
            ext_surfaces(&resolved("[ui]\npanes = \"nvim\"\n")),
            ext::shipped_multigrid(),
            "a session with nothing to narrow it externalizes every surface whose \
             feature ships on, under the addressing it ships"
        );
        assert_eq!(
            ext_surfaces(&resolved("[ui]\npanes = \"tiles\"\n")),
            ext::ALL_MULTIGRID,
            "the tiled look draws the top row itself, which is the one surface \
             the registry defaults off"
        );
    }

    /// The weld between the shipped attach and every stand-in for it: a
    /// `Model` nothing has told about an attach answers `owns` from its own
    /// default, and a default narrower than what a config-less session
    /// actually sends answers for a session view does not ship. Nothing but
    /// this comparison holds the two together -- `view-core` cannot see
    /// this function, and the doc claims on either side are prose.
    #[test]
    fn the_shipped_attach_is_what_an_unattached_model_answers_for() {
        assert_eq!(
            ext_surfaces(&resolved("[ui]\npanes = \"nvim\"\n")),
            view_core::model::Model::new().attached_surfaces(),
            "the model's default set and the set a config-less session attaches \
             must be the same set"
        );
        // the tiled look attaches one surface wider, and the model claiming
        // narrower than the session sends is the safe direction of the two:
        // view leaves a row to nvim until the attach it recorded says the
        // row is its own
        for surface in view_core::model::Model::new().attached_surfaces() {
            assert!(
                ext_surfaces(&resolved("[ui]\npanes = \"tiles\"\n")).contains(surface),
                "{surface:?} is claimed by an unattached model and attached by no session"
            );
        }
    }

    /// The flip itself. Stated separately from the set-equality leg above
    /// so a change that reorders or extends the surfaces cannot take this
    /// claim down with it.
    #[test]
    fn the_default_attaches_multigrid() {
        assert!(
            ext_surfaces(&resolved("")).contains(&Ext::Multigrid),
            "view composites nvim's windows itself unless asked not to"
        );
    }

    #[test]
    fn single_grid_true_attaches_no_multigrid_ext() {
        let surfaces = ext_surfaces(&resolved("[engine]\nsingle_grid = true\n"));
        assert!(
            !surfaces.contains(&Ext::Multigrid),
            "the escape hatch must reach the attach: {surfaces:?}"
        );
        assert_eq!(
            surfaces,
            ext::shipped(),
            "and must cost the session no surface: {surfaces:?}"
        );
    }

    #[test]
    fn palette_off_attaches_no_cmdline_ext() {
        let surfaces = ext_surfaces(&resolved("[native]\npalette = false\n"));
        assert!(
            !surfaces.contains(&Ext::Cmdline) && !surfaces.contains(&Ext::Popupmenu),
            "the cmdline and its completion popup go back to nvim together: {surfaces:?}"
        );
        assert!(
            surfaces.contains(&Ext::Messages),
            "one switch must not take a surface the other owns: {surfaces:?}"
        );
    }

    #[test]
    fn notifications_off_attaches_no_messages_ext() {
        let surfaces = ext_surfaces(&resolved("[native]\nnotifications = false\n"));
        assert!(
            !surfaces.contains(&Ext::Messages),
            "messages go back to nvim: {surfaces:?}"
        );
        assert!(
            surfaces.contains(&Ext::Cmdline) && surfaces.contains(&Ext::Popupmenu),
            "one switch must not take a surface the other owns: {surfaces:?}"
        );
    }

    /// `ext_linegrid` is the grid protocol rather than a surface, so no
    /// `[native]` answer may drop it. Walks every switch rather than the
    /// ones that own a surface today: a feature wired to a surface it does
    /// not own would otherwise ship silently.
    #[test]
    fn no_native_switch_detaches_the_grid_protocol() {
        for feature in registry::features() {
            let surfaces = ext_surfaces(&resolved(&format!("[native]\n{} = false\n", feature.id)));
            assert!(
                surfaces.contains(&Ext::LineGrid),
                "{} = false detached the grid protocol itself: {surfaces:?}",
                feature.id
            );
        }
    }

    /// The tab row follows `[native] tabline` and nothing else, in both
    /// directions: off means nvim keeps drawing the user's own tabline into
    /// grid 1, and no sibling switch may take the row with it.
    #[test]
    fn the_tabline_surface_follows_its_own_switch() {
        assert!(
            !ext_surfaces(&resolved("[ui]\npanes = \"nvim\"\n")).contains(&Ext::Tabline),
            "nvim mode leaves the tab row to nvim"
        );
        assert!(!ext_surfaces(&resolved("[native]\ntabline = false\n")).contains(&Ext::Tabline));
        assert!(ext_surfaces(&resolved("[native]\ntabline = true\n")).contains(&Ext::Tabline));
        for feature in registry::features().iter().filter(|f| f.id != "tabline") {
            let surfaces = ext_surfaces(&resolved(&format!(
                "[native]\ntabline = true\n{} = false\n",
                feature.id
            )));
            assert!(
                surfaces.contains(&Ext::Tabline),
                "{} = false took the tab row with it: {surfaces:?}",
                feature.id
            );
        }
    }

    /// The shipped example config, embedded at compile time rather than read
    /// through a `../..` walk from `CARGO_MANIFEST_DIR`: a moved or renamed
    /// example is then a build failure at the one site that names it,
    /// instead of a runtime read error in whichever test happened to run
    /// first.
    const EXAMPLE_TOML: &str = include_str!("../../../view.toml.example");

    /// Every top-level table spec section 11 specifies `view.toml` to carry,
    /// in the order `view.toml.example` shows them.
    ///
    /// Hand-written, and unavoidably so: it is a transcription of the spec,
    /// which no build artifact carries. What is *not* hand-written is which
    /// of them this build reads -- see [`loaded_tables`].
    static SPECIFIED_TABLES: [&str; 21] = [
        "native",
        "keys",
        "keys.desktop",
        "supervision",
        "dvr",
        "media",
        "image",
        "browser",
        "engine",
        "ui",
        "ui.tokens",
        "ui.surfaces",
        "ui.surfaces.tree",
        "ui.surfaces.agent",
        "ui.surfaces.palette",
        "ui.surfaces.notifications",
        "ui.surfaces.image",
        "ui.surfaces.media",
        "ui.surfaces.browser",
        "ai",
        "ai.review",
    ];

    /// Tables `SPECIFIED_TABLES` names that this crate's own `ViewFile`
    /// never reads, by design, but that a sibling crate's own loader does.
    /// `every_specified_table_is_documented_in_the_example` folds this into
    /// `reads_it` so the shipped example can honestly go live the moment a
    /// real reader exists anywhere in the workspace, not only inside this
    /// crate. Without it, `reads_it` silently means "read by view-native"
    /// rather than "read by this build". A table lands here in the same
    /// commit that gives it a sibling reader, never a step ahead of that
    /// reader landing -- the same atomicity the fs capability flags are
    /// held to.
    static SIBLING_READ_TABLES: [&str; 2] = ["ai", "ai.review"];

    /// Every top-level table **this crate's** loader reads, taken from
    /// [`ViewFile`]'s own rendered shape rather than restated.
    ///
    /// Derived, so that adding a field to `ViewFile` is itself the event
    /// that makes `every_specified_table_is_documented_in_the_example` demand
    /// a live block in the example. A hand-maintained flag beside the struct
    /// would only fire when somebody remembered to flip it, which is not a
    /// forcing function at all.
    ///
    /// The reach is this crate and no further. A `[ui]` or `[ai]` table read
    /// by another crate's own struct is invisible from here, because nothing
    /// in the workspace enumerates config loaders across crate boundaries;
    /// such a loader landing without its example block going live is caught
    /// by review, not by this test.
    fn loaded_tables() -> BTreeSet<String> {
        let rendered = toml::Value::try_from(ViewFile::default())
            .expect("the loader's own shape must render as TOML");
        let Some(top) = rendered.as_table() else {
            return BTreeSet::new();
        };
        let mut names = BTreeSet::new();
        for (name, value) in top {
            names.insert(name.clone());
            // a nested table is a table this crate reads too, and its own
            // header is what the example owes: `[ui.tokens]` is invisible
            // to a walk that only reads the top level
            for nested in value.as_table().into_iter().flatten() {
                if !nested.1.is_table() {
                    continue;
                }
                let nested_name = format!("{name}.{}", nested.0);
                for deeper in nested.1.as_table().into_iter().flatten() {
                    if deeper.1.is_table() {
                        names.insert(format!("{nested_name}.{}", deeper.0));
                    }
                }
                names.insert(nested_name);
            }
        }
        names
    }

    /// Every `[table]` header in `EXAMPLE_TOML`, as `(name, commented)`.
    /// Lines are trimmed of an optional leading `#` so a documented-only
    /// table and a live one are found by the same pass.
    fn example_headers() -> Vec<(String, bool)> {
        EXAMPLE_TOML
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                let (body, commented) = trimmed
                    .strip_prefix('#')
                    .map_or((trimmed, false), |rest| (rest.trim(), true));
                let name = body.strip_prefix('[')?.strip_suffix(']')?;
                Some((name.to_string(), commented))
            })
            .collect()
    }

    /// Every `[native]` switch the example shows, live or commented out.
    /// A key with no fixed default is shown commented, and it is still a
    /// key the example documents.
    fn example_native_switches() -> BTreeMap<String, (usize, String)> {
        native_switches(EXAMPLE_TOML)
    }

    /// [`example_native_switches`] over any text, so the shape a key is
    /// written in can be pinned without editing the shipped example.
    ///
    /// Indentation is dropped before anything else is read: TOML takes an
    /// indented key, and a scrape that skipped one would report a switch
    /// the example documents as missing.
    ///
    /// Each key carries the 1-based line it was read off and that line's
    /// own text, because a comment line reading `# word = true` is a key
    /// by every text rule there is, and a failure has to show the reader
    /// the line to tell the two apart.
    fn native_switches(toml: &str) -> BTreeMap<String, (usize, String)> {
        let mut in_native = false;
        let mut keys = BTreeMap::new();
        for (at, line) in toml.lines().enumerate() {
            let trimmed = line.trim();
            let body = trimmed.strip_prefix("# ").unwrap_or(trimmed);
            if body.starts_with('[') {
                in_native = body.starts_with("[native]");
                continue;
            }
            if !in_native {
                continue;
            }
            let Some((key, value)) = body.split_once('=') else {
                continue;
            };
            let key = key.trim();
            // a wrapped line of the comment beside the key above it is
            // prose, and prose carrying an `=` is not a key
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                continue;
            }
            if matches!(
                value.split('#').next().map(str::trim),
                Some("true" | "false")
            ) {
                keys.insert(key.to_string(), (at + 1, trimmed.to_string()));
            }
        }
        keys
    }

    /// What [`the_example_config_keys_are_exactly_the_registry_ids`] fails
    /// with: the keys on either side that the other has not got, each
    /// scraped one with the line it came from.
    fn key_mismatch_report(
        scraped: &BTreeMap<String, (usize, String)>,
        registry: &BTreeSet<&str>,
    ) -> String {
        let mut report =
            String::from("the example's [native] keys and the registry's ids must be the same set");
        for (key, (at, text)) in scraped {
            if !registry.contains(key.as_str()) {
                report.push_str(&format!(
                    "\n  the registry has no `{key}`, read off line {at}: {text}\n    \
                     (a wrapped comment ending in a word and `= true` reads as a key)"
                ));
            }
        }
        for id in registry {
            if !scraped.contains_key(*id) {
                report.push_str(&format!("\n  the example shows no `{id}`"));
            }
        }
        report
    }

    /// The scrape reads the key and not the column it starts in: TOML
    /// takes an indented key, and a user who indents the block would have
    /// their switch read as absent.
    #[test]
    fn an_indented_native_key_is_still_scraped() {
        let indented = "[native]\n    picker = true\n    # tabline = true   # a wrapped\n      # note = with an equals sign in it\n";
        assert_eq!(
            native_switches(indented)
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["picker", "tabline"],
            "the scrape read {:?}",
            native_switches(indented)
        );
    }

    /// The other half of dropping the indentation skip: prose that wraps
    /// onto its own comment line and ends in one word and `= true` is a
    /// key by text alone, so the failure names the line.
    #[test]
    fn a_wrapped_comment_read_as_a_key_is_named_by_its_line() {
        let planted = "[native]\n# the switch above and the one below it\n# and = true\n";
        let report = key_mismatch_report(&native_switches(planted), &BTreeSet::new());
        for expected in ["line 3", "# and = true", "wrapped comment"] {
            assert!(
                report.contains(expected),
                "the failure must name {expected:?}, and it read:\n{report}"
            );
        }
    }

    #[test]
    fn the_example_config_keys_are_exactly_the_registry_ids() {
        let shown = example_native_switches();
        let in_example: BTreeSet<&str> = shown.keys().map(String::as_str).collect();
        let in_registry: BTreeSet<&str> = registry::features().iter().map(|f| f.id).collect();
        assert_eq!(
            in_example,
            in_registry,
            "{}",
            key_mismatch_report(&shown, &in_registry)
        );
    }

    #[test]
    fn every_specified_table_is_documented_in_the_example() {
        let headers = example_headers();
        let loaded = loaded_tables();
        for name in SPECIFIED_TABLES {
            let reads_it = loaded.contains(name) || SIBLING_READ_TABLES.contains(&name);
            // one comparison for both failure modes: `None` is a table the
            // example never mentions, `Some(other)` is one whose block is
            // live when this build cannot read it, or commented out when it
            // can
            let commented = headers
                .iter()
                .find(|(header, _)| header == name)
                .map(|(_, commented)| *commented);
            assert_eq!(
                commented,
                Some(!reads_it),
                "[{name}] is {} by this build, so view.toml.example owes it a {} block",
                if reads_it { "read" } else { "not read" },
                if reads_it { "live" } else { "commented-out" }
            );
        }
    }

    #[test]
    fn the_example_documents_no_table_this_build_has_never_heard_of() {
        let known: BTreeSet<&str> = SPECIFIED_TABLES.into_iter().collect();
        for (name, _) in example_headers() {
            assert!(
                known.contains(name.as_str()),
                "view.toml.example shows [{name}], which is in no specified table"
            );
        }
    }

    #[test]
    fn every_table_this_crate_reads_is_a_specified_one() {
        // the other direction of the derive: a field added to `ViewFile`
        // under a name spec section 11 never specified is a loader for a
        // table no user was ever told about
        let specified: BTreeSet<&str> = SPECIFIED_TABLES.into_iter().collect();
        for name in loaded_tables() {
            assert!(
                specified.contains(name.as_str()),
                "this crate reads [{name}], which spec section 11 does not specify"
            );
        }
    }

    /// A document spelling exactly one key, at a value that key accepts.
    ///
    /// A key whose table this crate reads and whose shape is not covered
    /// here fails loudly rather than silently: the walk below is the point,
    /// and a fixture it cannot build is a key nobody has taught it about.
    fn document_spelling(table: &str, key: &str) -> String {
        for surface in NativeSurface::ALL {
            if table != surface.dotted_table() {
                continue;
            }
            let value = match key {
                "placement" => "\"windowed\"",
                "anchor" => {
                    let word =
                        super::surfaces::anchors(surface, geometry::SurfacePlacement::Overlay)[0]
                            .label();
                    return format!("[{table}]\n{key} = \"{word}\"\n");
                }
                "size" | "hover_preview_size" => "25",
                "hover_preview_ms" => "0",
                _ => panic!("no fixture value for [{table}] {key}; teach this walk its shape"),
            };
            return format!("[{table}]\n{key} = {value}\n");
        }
        let value = match (table, key) {
            ("native", TREE_WIDTH_KEY) => "25",
            ("native", _) => "false",
            ("keys", _) => "[\"<C-w>>\"]",
            ("keys.desktop", _) => "\"<M-x>\"",
            ("supervision", _) => "false",
            ("dvr", "enabled") => "true",
            ("dvr", "max_mb") => "32",
            ("media", "enabled") => "false",
            ("media", "player") => "\"/opt/mpv\"",
            ("media", "mode") => "\"handoff\"",
            ("image", "enabled") => "false",
            ("browser", "enabled") => "false",
            ("browser", "binary") => "\"/opt/chromium\"",
            ("browser", "profile") => "\"persistent\"",
            ("browser", "home") => "\"https://docs.rs\"",
            ("ui", "tier") => "\"basic\"",
            ("ui", "theme") => "\"gruvbox\"",
            ("ui", "panes") => "\"nvim\"",
            ("ui", "gaps") => "false",
            ("ui", "fit_active") => "true",
            ("ui", "pill_caps") => "\"flat\"",
            ("ui", "tree_icons") => "\"none\"",
            ("ui", "tile_titles") => "{ outline = \"symbols\" }",
            ("ui.tokens", "accent") => "\"#89b4fa\"",
            ("engine", "nvim_bin") => "\"/opt/nvim/bin/nvim\"",
            ("engine", "appname") => "\"work\"",
            ("engine", "single_grid") => "false",
            ("engine", "detachable") => "false",
            _ => panic!("no fixture value for [{table}] {key}; teach this walk its shape"),
        };
        format!("[{table}]\n{key} = {value}\n")
    }

    /// Every registry key whose table this crate parses is a key whose
    /// spelling the parse records, so the resolver can tell "your file said
    /// so" from "view did" for all of them and not merely for the ones
    /// somebody wired by hand.
    ///
    /// The domain is derived, not listed: `loaded_tables` is `ViewFile`'s
    /// own rendered shape, so a table gaining a field here joins this walk
    /// in the same edit, and its keys must reach `spelled_keys` before the
    /// suite is green again.
    ///
    /// A table this crate reads may still refuse one of its own keys, which
    /// is a granularity `loaded_tables` cannot express, since a table
    /// renders its name and none of its keys. The loader's own refusal is
    /// what states it instead: a key it will not parse is a key it owes no
    /// recording, and a key it accepts owes one. The refusal has to name
    /// the key, so a fixture broken for some other reason cannot quietly
    /// leave the walk.
    #[test]
    fn every_key_this_crate_parses_records_whether_the_file_spelled_it() {
        let loaded = loaded_tables();
        let mut parsed = 0;
        for row in keys().iter().filter(|row| loaded.contains(row.table)) {
            let document = document_spelling(row.table, row.key);
            let cfg = match ViewConfig::from_toml_str(&document) {
                Ok(cfg) => cfg,
                Err(e) => {
                    assert!(
                        e.to_string().contains(row.key),
                        "[{}] {} is refused by a message that does not name it: {e}",
                        row.table,
                        row.key
                    );
                    continue;
                }
            };
            parsed += 1;
            assert!(
                cfg.spells(row.table, row.key),
                "[{}] {} is parsed here but its spelling is not recorded",
                row.table,
                row.key
            );
            assert!(
                !ViewConfig::defaults().spells(row.table, row.key),
                "[{}] {} reads as spelled in a document that never mentions it",
                row.table,
                row.key
            );
        }
        assert!(parsed > 0, "the walk must reach at least one key");
    }

    /// `[native] tabline` follows `[ui] panes`, and a value written in the
    /// file wins under both looks. An example that ships the line spelled
    /// forces the pill on for everyone who copies the file, which is what
    /// the derivation exists to avoid for a user whose desktop reads as
    /// nvim mode.
    #[test]
    fn the_example_leaves_the_derived_switch_unspelled() {
        let cfg = ViewConfig::from_toml_str(EXAMPLE_TOML).expect("the example must parse");
        assert!(
            !cfg.spells("native", "tabline"),
            "view.toml.example spells the one switch with no fixed default"
        );
        assert!(
            EXAMPLE_TOML.contains("# tabline = true"),
            "the example no longer shows the key at all"
        );
    }

    #[test]
    fn the_readmes_primary_instruction_actually_turns_the_feature_off() {
        // README's "copy the example, change `picker = true` to
        // `picker = false`", followed literally. The example's own parse is
        // pinned above; what is pinned here is that the edit a user is told
        // to make has the effect they were promised
        let edited = EXAMPLE_TOML.replace("picker = true", "picker = false");
        assert_ne!(edited, EXAMPLE_TOML, "the example must still ship the key");
        let cfg = NativeConfig::from_toml_str(&edited).expect("the edited example must parse");
        let shipped = NativeConfig::from_toml_str(EXAMPLE_TOML).expect("the example must parse");
        assert!(!cfg.enabled("picker"));
        for f in registry::features().iter().filter(|f| f.id != "picker") {
            assert_eq!(
                cfg.enabled(f.id),
                shipped.enabled(f.id),
                "{} must stay at the value the example ships",
                f.id
            );
        }
    }

    #[test]
    fn the_dotted_off_switch_is_a_whole_config_on_its_own() {
        // README's alternative for a file written from scratch, and the
        // exact string the registry's `off_switch` hands to a notice
        let cfg = NativeConfig::from_toml_str("native.picker = false\n")
            .expect("the dotted form must be a legal config by itself");
        assert!(!cfg.enabled("picker"));
        assert!(cfg.enabled("tree"));
    }

    #[test]
    fn appending_the_dotted_form_under_the_example_table_is_refused() {
        // the shape the README must never recommend: appended inside the
        // example's `[native]` block itself, the dotted key nests as
        // `native.native.picker`, whose value is a table where the loader
        // needs a bool. Refusing is what keeps a user from reading it as
        // "done" while `native.rs` falls back to all-enabled for the
        // session. Spliced in right after `[native]`'s own last key rather
        // than appended at the file's end: which table a trailing dotted
        // key nests under depends on whichever `[table]` header the file
        // happened to open last, and that is not `[native]`'s own concern
        // to pin.
        // The anchor is found rather than written out: the switches carry
        // trailing comments, and a literal spliced against one of them
        // matches nothing the day the comment is reworded -- leaving the
        // example unedited and the refusal below asserted against a file
        // that never held the dotted key.
        let anchor = EXAMPLE_TOML
            .lines()
            .find(|line| line.starts_with("palette = true"))
            .expect("the example must still ship the palette switch");
        let appended =
            EXAMPLE_TOML.replacen(anchor, &format!("{anchor}\nnative.picker = false"), 1);
        assert_ne!(appended, EXAMPLE_TOML, "the dotted key must be spliced in");
        let err = NativeConfig::from_toml_str(&appended)
            .expect_err("a nested [native] table is not a feature switch");
        assert!(
            matches!(err, NativeConfigError::Toml(_)),
            "expected a TOML type error, got: {err:?}"
        );
        // `matches!` alone cannot tell this error from any other TOML
        // error, which is exactly how this test's predecessor passed for
        // the wrong reason: pin the message so a future reordering that
        // changes which table the trailing key lands in cannot go unnoticed
        assert!(
            err.to_string().contains("expected a boolean"),
            "the refusal must be the nested-table type error, got: {err}"
        );
    }

    #[test]
    fn absent_ui_table_resolves_to_none_for_both_keys() {
        let cfg = ViewConfig::from_toml_str("[native]\npicker = false\n")
            .expect("a document with no [ui] table must parse");
        assert_eq!(
            (&cfg.ui.tier, &cfg.ui.theme),
            (&None, &None),
            "a table the document never opened names neither a tier nor a colorscheme"
        );
        assert!(
            !cfg.spells("ui", "tier") && !cfg.spells("ui", "theme"),
            "a table the document never opened spelled neither of its keys"
        );
    }

    #[test]
    fn the_literal_auto_parses_to_the_same_none() {
        let cfg = ViewConfig::from_toml_str("[ui]\ntier = \"auto\"\ntheme = \"auto\"\n")
            .expect("the shipped example's own values must parse");
        assert_eq!(
            (cfg.ui.tier, cfg.ui.theme.clone()),
            (Some(None), Some(None)),
            "`auto` is the word for view deciding, which is the same decision an absent key \
             leaves -- one encoding, reached two ways"
        );
        assert!(
            cfg.spells("ui", "tier") && cfg.spells("ui", "theme"),
            "a file that agreed with the default is still the file's own answer"
        );
    }

    #[test]
    fn a_named_tier_and_a_named_theme_are_read() {
        let cfg = ViewConfig::from_toml_str("[ui]\ntier = \"basic\"\ntheme = \"gruvbox\"\n")
            .expect("named values must parse");
        assert_eq!(cfg.ui.tier, Some(Some(TierChoice::Basic)));
        assert_eq!(cfg.ui.theme, Some(Some("gruvbox".to_string())));
    }

    #[test]
    fn a_tier_this_build_cannot_read_is_a_notice_not_a_refusal() {
        // the same rule `[native] tree_width` resolves under: a value view
        // cannot read is never a reason to refuse to open a file, and never
        // falls through in silence either
        let cfg = ViewConfig::from_toml_str("[ui]\ntier = \"turbo\"\n")
            .expect("a tier this build cannot read must not fail the file");
        assert_eq!(
            cfg.ui.tier, None,
            "an unreadable tier answers from the layer below rather than claiming the file's \
             own `auto`"
        );
        let notice = cfg.ui.notices.join(" ");
        for fact in ["turbo", view_core::config::TIER_EXPECTED, "[ui] tier"] {
            assert!(notice.contains(fact), "{fact} is missing from {notice:?}");
        }
        assert!(
            cfg.spells("ui", "tier"),
            "the file still spelled the key, whatever it resolved to"
        );
    }

    #[test]
    fn an_empty_theme_names_no_colorscheme() {
        // there is no text that means "derive it": leaving the key out is how
        // a user says it, the same rule `[engine] appname` holds
        let cfg = ViewConfig::from_toml_str("[ui]\ntheme = \"  \"\n")
            .expect("an empty theme must parse rather than fail the file");
        assert_eq!(cfg.ui.theme, Some(None));
    }

    #[test]
    fn unknown_ui_key_is_an_error_not_a_no_op() {
        // the transposed spelling of a key that is real, which is the shape a
        // silent default would be indistinguishable from
        let err = ViewConfig::from_toml_str("[ui]\nthme = \"gruvbox\"\n")
            .expect_err("a misspelled [ui] key must be an error, not a silent default");
        assert!(
            err.to_string().contains("thme"),
            "the error must name the offending key, got: {err}"
        );
    }

    #[test]
    fn absent_engine_table_resolves_to_bundled() {
        let cfg = ViewConfig::from_toml_str("[native]\npicker = false\n")
            .expect("a document with no [engine] table must parse");
        assert_eq!(
            cfg.engine.nvim_bin, None,
            "no named editor is the bundled layout, which only a caller beside its own \
             executable can resolve to a path"
        );
        assert!(
            !cfg.spells("engine", "nvim_bin") && !cfg.spells("engine", "appname"),
            "a table the document never opened spelled neither of its keys"
        );
    }

    #[test]
    fn the_bundled_word_is_a_spelled_key_and_still_no_path() {
        let cfg = ViewConfig::from_toml_str("[engine]\nnvim_bin = \"bundled\"\n")
            .expect("the shipped example's own value must parse");
        assert_eq!(
            cfg.engine.nvim_bin, None,
            "`bundled` names the layout beside this executable, not a path"
        );
        assert!(
            cfg.spells("engine", "nvim_bin"),
            "a file that agreed with the default is still the file's own answer"
        );
    }

    #[test]
    fn an_absolute_path_overrides_bundled() {
        let cfg = ViewConfig::from_toml_str("[engine]\nnvim_bin = \"/opt/nvim/bin/nvim\"\n")
            .expect("a named editor must parse");
        assert_eq!(
            cfg.engine.nvim_bin.as_deref(),
            Some(Path::new("/opt/nvim/bin/nvim"))
        );
    }

    #[test]
    fn an_appname_is_read_and_an_empty_one_names_no_profile() {
        let cfg = ViewConfig::from_toml_str("[engine]\nappname = \"work\"\n")
            .expect("a named profile must parse");
        assert_eq!(cfg.engine.appname.as_deref(), Some("work"));

        // the same rule the environment layer already holds: an empty value
        // is no value, and there is no text that means "inherit" -- leaving
        // the key out is how a user says it
        let cfg = ViewConfig::from_toml_str("[engine]\nappname = \"  \"\n")
            .expect("an empty profile must parse rather than fail the file");
        assert_eq!(cfg.engine.appname, None);
        assert!(
            cfg.spells("engine", "appname"),
            "the file still spelled the key, whatever it resolved to"
        );
    }

    #[test]
    fn unknown_engine_key_is_an_error_not_a_no_op() {
        // the transposed spelling of a key that is real, which is the shape
        // a silent default would be indistinguishable from
        let err = ViewConfig::from_toml_str("[engine]\nnvim_bim = \"x\"\n")
            .expect_err("a misspelled [engine] key must be an error, not a silent default");
        assert!(
            err.to_string().contains("nvim_bim"),
            "the error must name the offending key, got: {err}"
        );
    }

    /// The precedence chain at this key's own call site: the flag outranks
    /// the file, and the file outranks view's own answer, all the way to
    /// the set that reaches `nvim_ui_attach`.
    #[test]
    fn the_flag_overrides_the_file() {
        for (file_says, flag_says, multigrid) in [
            // the direction `--single-grid` itself can produce
            (false, true, false),
            // and the other one, so a flag layer that only ever agreed
            // with the file would still fail this
            (true, false, true),
        ] {
            let file = ViewConfig::from_toml_str(&format!("[engine]\nsingle_grid = {file_says}\n"))
                .unwrap();
            let flags = Overrides {
                single_grid: Some(flag_says),
                ..Overrides::default()
            };
            let resolved = resolve_with(&file, &flags, &|_| None);
            assert_eq!(resolved.engine.single_grid.source, Source::Flag);
            assert_eq!(
                ext_surfaces(&resolved).contains(&Ext::Multigrid),
                multigrid,
                "the flag layer must reach the attach, not merely the report"
            );
        }
        let from_file = resolve_with(
            &ViewConfig::from_toml_str("[engine]\nsingle_grid = true\n").unwrap(),
            &Overrides::default(),
            &|_| None,
        );
        assert_eq!(from_file.engine.single_grid.source, Source::File);
        assert!(!ext_surfaces(&from_file).contains(&Ext::Multigrid));
    }

    #[test]
    fn detachable_reads_flag_then_env_then_file() {
        let file = ViewConfig::from_toml_str("[engine]\ndetachable = true\n").unwrap();
        let env_off = |name: &str| (name == "VIEW_ENGINE_DETACHABLE").then(|| "0".to_string());
        let env_on = |name: &str| (name == "VIEW_ENGINE_DETACHABLE").then(|| "1".to_string());
        let flag = Overrides {
            detachable: Some(true),
            ..Overrides::default()
        };
        let none = Overrides::default();
        let by_flag = resolve_with(&ViewConfig::defaults(), &flag, &env_off);
        assert!(by_flag.engine.detachable.value);
        assert_eq!(by_flag.engine.detachable.source, Source::Flag);
        let by_env = resolve_with(&file, &none, &env_off);
        assert!(!by_env.engine.detachable.value);
        assert_eq!(by_env.engine.detachable.source, Source::Env);
        let by_env_on = resolve_with(&ViewConfig::defaults(), &none, &env_on);
        assert!(by_env_on.engine.detachable.value);
        let by_file = resolve_with(&file, &none, &|_| None);
        assert!(by_file.engine.detachable.value);
        assert_eq!(by_file.engine.detachable.source, Source::File);
        let derived = resolve_with(&ViewConfig::defaults(), &none, &|_| None);
        assert!(!derived.engine.detachable.value);
        assert_eq!(derived.engine.detachable.source, Source::Derived);
    }

    #[test]
    fn unknown_key_is_rejected_naming_it() {
        let err = NativeConfig::from_toml_str("[native]\npickr = false\n")
            .expect_err("a misspelled feature key must be an error, not a silent no-op");
        assert!(
            format!("{err}").contains("pickr"),
            "the error must name the offending key, got: {err}"
        );
    }

    #[test]
    fn unknown_key_error_lists_what_a_user_could_have_written() {
        let err = NativeConfig::from_toml_str("[native]\npickr = false\n")
            .expect_err("a misspelled feature key must be an error");
        let msg = format!("{err}");
        for f in registry::features() {
            assert!(msg.contains(f.id), "{} missing from the error: {msg}", f.id);
        }
    }

    #[test]
    fn disabling_one_feature_leaves_the_others_at_their_defaults() {
        let cfg = NativeConfig::from_toml_str("[native]\nstatusline = false\n")
            .expect("a known key must parse");
        assert!(!cfg.enabled("statusline"));
        for f in registry::features().iter().filter(|f| f.id != "statusline") {
            assert_eq!(
                cfg.enabled(f.id),
                f.default_on,
                "{} must stay at its registry default",
                f.id
            );
        }
    }

    #[test]
    fn tables_owned_by_other_subsystems_are_ignored() {
        let cfg = NativeConfig::from_toml_str(
            "[ui]\ntier = \"auto\"\n\n[native]\npicker = false\n\n[ai]\nenabled = true\n",
        )
        .expect("sibling tables must not fail the native loader");
        assert!(!cfg.enabled("picker"));
        assert!(cfg.enabled("tree"));
    }

    #[test]
    fn an_array_agent_form_in_ai_is_ignored_by_native() {
        // `[ai]`'s `agent` key takes either a string or an array of
        // strings (view-ai's `AgentSpec`); `ViewFile` never grows a field
        // for `[ai]` at all, so the array shape must be exactly as
        // invisible to this loader as the string shape already is
        let cfg = NativeConfig::from_toml_str(
            "[native]\npicker = false\n\n[ai]\nenabled = true\nagent = [\"mycli\", \"--acp\"]\n",
        )
        .expect("[ai]'s array-form agent must not fail the native loader");
        assert!(!cfg.enabled("picker"));
        assert!(cfg.enabled("tree"));
    }

    #[test]
    fn tree_width_round_trips_beside_the_feature_switches() {
        let cfg = NativeConfig::from_toml_str("[native]\npicker = false\ntree_width = 45\n")
            .expect("a width and a switch must share the table");
        assert_eq!(cfg.tree_width(), 45);
        assert!(!cfg.enabled("picker"), "the switch beside it still works");
        assert!(cfg.enabled("tree"));
        assert_eq!(
            NativeConfig::from_toml_str("[native]\ntree = true\n")
                .expect("a table with no width must parse")
                .tree_width(),
            geometry::DEFAULT_PANEL_WIDTH_PCT
        );
    }

    #[test]
    fn a_tree_width_outside_the_range_is_clamped_rather_than_refused() {
        for (written, resolved) in [
            (0, geometry::MIN_PANEL_WIDTH_PCT),
            (5, geometry::MIN_PANEL_WIDTH_PCT),
            (95, geometry::MAX_PANEL_WIDTH_PCT),
            (65535, geometry::MAX_PANEL_WIDTH_PCT),
            // the two a `u16` field refused at the deserializer, before any
            // clamp could run
            (-5, geometry::MIN_PANEL_WIDTH_PCT),
            (-1_000_000, geometry::MIN_PANEL_WIDTH_PCT),
            (1_000_000, geometry::MAX_PANEL_WIDTH_PCT),
        ] {
            let cfg = NativeConfig::from_toml_str(&format!("[native]\ntree_width = {written}\n"))
                .expect("an out-of-range width must not keep the editor from starting");
            assert_eq!(cfg.tree_width(), resolved, "tree_width = {written}");
            assert_eq!(cfg.tree_width_notice(), None, "tree_width = {written}");
        }
    }

    /// A width that cannot be read as a number must not revert every
    /// feature switch in the file to its default for the run, which is what
    /// failing the table does.
    #[test]
    fn a_tree_width_that_is_not_a_number_keeps_the_table_and_says_so() {
        for written in ["\"wide\"", "3.5", "true", "[30]", "{ pct = 30 }"] {
            let cfg = NativeConfig::from_toml_str(&format!(
                "[native]\npicker = false\ntree_width = {written}\n"
            ))
            .unwrap_or_else(|e| panic!("tree_width = {written} must not fail the table: {e}"));
            assert!(
                !cfg.enabled("picker"),
                "tree_width = {written} must not revert the switches beside it"
            );
            assert_eq!(cfg.tree_width(), geometry::DEFAULT_PANEL_WIDTH_PCT);
            let notice = cfg
                .tree_width_notice()
                .unwrap_or_else(|| panic!("tree_width = {written} owes the user a notice"));
            assert!(
                notice.contains("tree_width"),
                "the notice must name the key: {notice}"
            );
        }
    }

    /// The span a user needs to find the mistake in a forty-line file. The
    /// switches are read key by key rather than through `#[serde(flatten)]`
    /// precisely so this points at the value and not at the table header.
    #[test]
    fn a_non_bool_switch_is_reported_at_the_line_and_column_it_sits_on() {
        let err = NativeConfig::from_toml_str("[native]\npicker = true\nnotifications = \"off\"\n")
            .expect_err("only booleans switch a feature");
        let msg = format!("{err}");
        assert!(
            msg.contains("line 3") && msg.contains("column 17"),
            "the error must point at the value, not at [native]: {msg}"
        );
        assert!(msg.contains("expected a boolean"), "{msg}");
    }

    /// A misspelled `tree_width` reads as a feature switch given a number,
    /// so the message names the key rather than leaving the reader with a
    /// type error about a boolean they never mentioned.
    #[test]
    fn a_misspelled_width_key_is_refused_by_name() {
        let err = NativeConfig::from_toml_str("[native]\ntree_widht = 30\n")
            .expect_err("a key that is neither a feature nor tree_width must be refused");
        let msg = format!("{err}");
        assert!(
            msg.contains("tree_widht"),
            "the error must name the key: {msg}"
        );
        for f in registry::features() {
            assert!(msg.contains(f.id), "{} missing from the error: {msg}", f.id);
        }
    }

    #[test]
    fn an_empty_table_is_every_feature_at_its_default() {
        let cfg = NativeConfig::from_toml_str("[native]\n").expect("an empty table must parse");
        assert_eq!(cfg, NativeConfig::defaults());
    }

    /// The registry's own defaults, resolved: a row added default-off is
    /// off for a user with no `view.toml`, and a row added default-on is
    /// on, with no second list anywhere saying which is which.
    #[test]
    fn every_feature_resolves_to_its_own_registry_default() {
        let cfg = NativeConfig::defaults();
        for f in registry::features() {
            assert_eq!(cfg.enabled(f.id), f.default_on, "{}", f.id);
        }
        assert!(
            registry::features().iter().any(|f| !f.default_on),
            "with every row default-on this test cannot tell `defaults` from `all_enabled`"
        );
        assert_ne!(NativeConfig::defaults(), NativeConfig::all_enabled());
    }

    #[test]
    fn a_non_bool_value_is_an_error() {
        let err = NativeConfig::from_toml_str("[native]\npicker = \"yes\"\n")
            .expect_err("only booleans switch a feature");
        assert!(
            matches!(err, NativeConfigError::Toml(_)),
            "expected a TOML type error, got: {err}"
        );
    }

    #[test]
    fn no_path_and_no_file_are_both_the_full_experience() {
        assert_eq!(
            NativeConfig::load(None).expect("no config path must resolve"),
            NativeConfig::defaults()
        );
        let missing = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-view.toml");
        assert_eq!(
            NativeConfig::load(Some(&missing)).expect("an absent file must resolve"),
            NativeConfig::defaults()
        );
    }

    #[test]
    fn the_example_config_loads_from_disk() {
        // written out and read back rather than loaded from the workspace
        // copy: the read path under test is `load`, and pointing it at a
        // scratch file keeps the assertion independent of where the example
        // sits relative to this crate
        let dir = view_test_support::ScratchDir::new("native-example").unwrap();
        let path = dir.join("view.toml");
        std::fs::write(&path, EXAMPLE_TOML).expect("the example must be writable");
        let loaded = NativeConfig::load(Some(&path));
        // the registry bits: the example spells every switch at the value
        // it ships, and leaves the one with no fixed default for `[ui]
        // panes` to derive
        assert_eq!(
            loaded.expect("the example must load"),
            NativeConfig::defaults()
        );
    }

    #[test]
    fn an_unreadable_file_is_reported_with_its_path() {
        // a directory is the portable stand-in for "exists but is not a
        // readable file": every platform refuses to read one, with a kind
        // that is never NotFound
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let err = NativeConfig::load(Some(dir)).expect_err("a directory is not a config file");
        assert!(
            format!("{err}").contains(&dir.display().to_string()),
            "the error must name the path it failed on, got: {err}"
        );
    }

    #[test]
    fn an_unparseable_file_is_reported_with_its_path() {
        let dir = view_test_support::ScratchDir::new("native-broken").unwrap();
        let path = dir.join("view.toml");
        std::fs::write(&path, "[native\npicker = false\n").expect("a temp config must be writable");
        let err = NativeConfig::load(Some(&path)).expect_err("a broken config must not resolve");
        let msg = format!("{err}");
        assert!(
            matches!(err, NativeConfigError::ParseFile { .. }),
            "expected a file parse error, got: {err:?}"
        );
        assert!(
            msg.contains(&path.display().to_string()),
            "the parse error must name the file it failed on, got: {msg}"
        );
    }

    #[test]
    fn an_unknown_id_is_never_enabled() {
        let cfg = NativeConfig::all_enabled();
        assert!(!cfg.enabled("pickr"));
        assert!(!cfg.enabled(""));
    }
    #[test]
    fn an_absent_supervision_table_recovers_automatically() {
        assert!(ViewConfig::defaults().supervision.auto_restart);
        let cfg = ViewConfig::from_toml_str("[native]\npicker = false\n")
            .expect("a file with no supervision table must parse");
        assert!(
            cfg.supervision.auto_restart,
            "an unstated switch must keep the derived default, not bool's"
        );
        assert!(
            !cfg.native.enabled("picker"),
            "the other table still resolves"
        );
    }

    #[test]
    fn an_absent_keys_table_is_the_shipped_defaults() {
        let cfg = ViewConfig::from_toml_str("[native]\npicker = false\n")
            .expect("a file with no keys table must parse");
        assert_eq!(cfg.keys, KeysConfig::default());
        assert!(cfg.keys.notices().is_empty());
        assert_eq!(
            cfg.keys.bindings().resolve(None, "<S-Right>"),
            Some(Resolved::Act(Action::Resize(Direction::Wider))),
            "the shifted arrow still widens"
        );
        assert_eq!(
            cfg.keys.bindings().resolve(Some("<C-w>"), ">"),
            Some(Resolved::Act(Action::Resize(Direction::Wider))),
            "and so does nvim's own chord"
        );
    }

    #[test]
    fn one_rebound_action_leaves_the_other_on_its_defaults() {
        let cfg = ViewConfig::from_toml_str("[keys]\nsidebar_wider = \"<M-.>\"\n")
            .expect("a single notation must parse");
        assert!(cfg.keys.notices().is_empty());
        let keys = cfg.keys.bindings();
        assert_eq!(
            keys.resolve(None, "<M-.>"),
            Some(Resolved::Act(Action::Resize(Direction::Wider)))
        );
        assert_eq!(keys.resolve(None, "<S-Right>"), None, "replaced, not added");
        assert_eq!(
            keys.resolve(None, "<S-Left>"),
            Some(Resolved::Act(Action::Resize(Direction::Narrower))),
            "the action nobody named keeps its defaults"
        );
    }

    /// Every action `[keys]` carries, and the default key each one answers
    /// to. Walked by the tests below rather than named one at a time, so an
    /// action added to [`KeysTable`] without a row here fails the
    /// crosscheck instead of shipping untested.
    const KEYS_ACTIONS: [(&str, &str); 8] = [
        ("sidebar_wider", "<S-Right>"),
        ("sidebar_narrower", "<S-Left>"),
        ("composer_newline", "<M-CR>"),
        ("toggle_gaps", "<leader>ug"),
        ("cycle_surfaces", "<leader>uw"),
        ("key_log", "<leader>fk"),
        ("dvr_scrub", "<leader>fv"),
        ("resize_mode", "<C-w>m"),
    ];

    /// Whether `field` answers `default_key` under `cfg`: the shared chord
    /// table for the chord actions, `[keys]`'s own dedicated
    /// `gaps_lhs`/`cycle_lhs` for the two single-notation ones -- they left
    /// [`KeyBindings`] entirely once a leader chord needed representing.
    fn resolves_to(cfg: &ViewConfig, field: &str, default_key: &str) -> bool {
        match field {
            "toggle_gaps" => cfg.keys.gaps_lhs() == default_key,
            "cycle_surfaces" => cfg.keys.cycle_lhs() == default_key,
            "key_log" => cfg.keys.key_log_lhs() == default_key,
            "dvr_scrub" => cfg.keys.dvr_lhs() == default_key,
            // a chord, which `resolve` takes one key at a time
            "resize_mode" => cfg
                .keys
                .bindings()
                .spellings(Action::ResizeMode)
                .iter()
                .any(|key| key == default_key),
            _ => cfg.keys.bindings().resolve(None, default_key).is_some(),
        }
    }

    /// Every single-notation `[keys]` action reaches the three places a
    /// person reads it: the example config, the default-key table of
    /// `docs/keymaps.md`, and the rows `--print-caps` prints, each with the
    /// default `default_maps()` registers.
    #[test]
    fn every_ui_key_reaches_the_example_the_docs_and_print_caps() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |page: &str| std::fs::read_to_string(root.join(page)).expect(page);
        let (example, docs) = (read("view.toml.example"), read("docs/keymaps.md"));
        let rows = resolve_with(&ViewConfig::defaults(), &Overrides::default(), &|_| None).rows();
        for ui in UI_KEYS {
            let lhs = default_lhs(ui.feature, ui.verb);
            assert!(!lhs.is_empty(), "{} has no default_maps row", ui.key);
            let spelled = format!("{} = \"{lhs}\"", ui.key);
            assert!(
                example.lines().any(|line| line.starts_with(&spelled)),
                "view.toml.example must carry `{spelled}`"
            );
            let (feature, verb) = (ui.feature, ui.verb);
            let row = format!("| `{lhs}` | `{feature}` | `:View {feature} {verb}` |");
            assert!(docs.contains(&row), "docs/keymaps.md must carry {row}");
            assert!(
                rows.iter()
                    .any(|(key, value, _)| (key.table, key.key, value.as_str())
                        == ("keys", ui.key, lhs)),
                "--print-caps must print keys.{} as {lhs}",
                ui.key
            );
        }
    }

    /// The population the walk above has to cover: every field of the
    /// `[keys]` table, read off the serialized shape rather than restated.
    #[test]
    fn the_walked_actions_are_exactly_the_keys_table() {
        // the profile derivation's own three fields, which bind no action
        // and so stand outside the population this walk covers
        const NON_ACTION: [&str; 3] = ["profile", "desktop_modifier", "desktop"];
        let all = toml::Value::try_from(KeysTable {
            sidebar_wider: Some("<S-Right>".into()),
            sidebar_narrower: Some("<S-Left>".into()),
            composer_newline: Some("<M-CR>".into()),
            toggle_gaps: Some("<leader>ug".into()),
            cycle_surfaces: Some("<leader>uw".into()),
            key_log: Some("<leader>fk".into()),
            dvr_scrub: Some("<leader>fv".into()),
            resize_mode: Some("<C-w>m".into()),
            profile: None,
            desktop_modifier: None,
            desktop: BTreeMap::new(),
        })
        .expect("the keys table serializes");
        let fields: BTreeSet<&str> = all
            .as_table()
            .map(|t| {
                t.keys()
                    .map(String::as_str)
                    .filter(|key| !NON_ACTION.contains(key))
                    .collect()
            })
            .unwrap_or_default();
        let walked: BTreeSet<&str> = KEYS_ACTIONS.iter().map(|(field, _)| *field).collect();
        assert_eq!(
            fields, walked,
            "every [keys] action must be walked by the tests below"
        );

        let example: ViewFile = toml::from_str(EXAMPLE_TOML).expect("the example parses");
        let shown = toml::Value::try_from(example.keys).expect("the keys table serializes");
        let shown: BTreeSet<&str> = shown
            .as_table()
            .map(|t| {
                t.keys()
                    .map(String::as_str)
                    .filter(|key| !NON_ACTION.contains(key))
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            shown, walked,
            "and every one of them is shown in view.toml.example"
        );
    }

    /// A key that names nothing must not revert the feature switches in the
    /// file, nor the actions beside it, which is what failing the table
    /// does. Every action, so the fallback is the table's rule and not one
    /// action's.
    #[test]
    fn a_key_this_build_cannot_match_keeps_the_table_and_says_so() {
        for (field, _) in KEYS_ACTIONS {
            for written in [
                "30",
                "true",
                "[\"<C-w>\", 3]",
                "{ key = \"<C-w>>\" }",
                // a string, so it passes the ui-lhs actions' own quote/
                // backslash check as readily as the chord actions' length
                // ceiling -- unlike a plain "abc", which a bare lhs would
                // accept
                "\"a\\\"b\"",
            ] {
                let cfg = ViewConfig::from_toml_str(&format!(
                    "[native]\npicker = false\n\n[keys]\n{field} = {written}\n"
                ))
                .unwrap_or_else(|e| panic!("{field} = {written} must not fail the table: {e}"));
                assert!(
                    !cfg.native.enabled("picker"),
                    "{field} = {written} must not revert the switches beside it"
                );
                for (other, default_key) in KEYS_ACTIONS {
                    assert!(
                        resolves_to(&cfg, other, default_key),
                        "{field} = {written} left {other} without its default {default_key}"
                    );
                }
                let notices = cfg.keys.notices();
                assert_eq!(notices.len(), 1, "{field} = {written}: {notices:?}");
                assert!(
                    notices[0].contains(field),
                    "the notice must name the key: {}",
                    notices[0]
                );
            }
        }
    }

    /// The rebind path over the same population: each action takes the key
    /// its own entry names and leaves every other action alone.
    #[test]
    fn every_action_rebinds_on_its_own() {
        for (field, _) in KEYS_ACTIONS {
            let cfg = ViewConfig::from_toml_str(&format!("[keys]\n{field} = \"<M-.>\"\n"))
                .unwrap_or_else(|e| panic!("{field} = \"<M-.>\" must parse: {e}"));
            assert!(
                cfg.keys.notices().is_empty(),
                "{field}: {:?}",
                cfg.keys.notices()
            );
            assert!(
                resolves_to(&cfg, field, "<M-.>"),
                "{field} does not answer the key it was given"
            );
            for (other, default_key) in KEYS_ACTIONS {
                assert_eq!(
                    resolves_to(&cfg, other, default_key),
                    other != field,
                    "{field} rebound: {other}'s default {default_key} is wrong"
                );
            }
        }
    }

    #[test]
    fn a_misspelled_keys_entry_is_refused_by_name() {
        let err = ViewConfig::from_toml_str("[keys]\nsidebar_widr = \"<C-w>>\"\n")
            .expect_err("a key that names no action must be refused");
        assert!(
            format!("{err}").contains("sidebar_widr"),
            "the error must name the offending key, got: {err}"
        );
    }

    #[test]
    fn supervision_auto_restart_can_be_turned_off() {
        let cfg = ViewConfig::from_toml_str("[supervision]\nauto_restart = false\n")
            .expect("the documented switch must parse");
        assert!(!cfg.supervision.auto_restart);
        assert_eq!(
            cfg.native,
            NativeConfig::defaults(),
            "turning off automatic recovery must not touch any native feature"
        );
    }

    #[test]
    fn a_misspelled_supervision_key_is_refused_rather_than_ignored() {
        let err = ViewConfig::from_toml_str("[supervision]\nauto_restrat = false\n")
            .expect_err("a typo that silently keeps the default is unreadable to a user");
        assert!(
            format!("{err}").contains("auto_restrat"),
            "the error must name the offending key, got: {err}"
        );
    }

    #[test]
    fn a_non_bool_auto_restart_is_an_error() {
        let err = ViewConfig::from_toml_str("[supervision]\nauto_restart = \"yes\"\n")
            .expect_err("only a boolean switches automatic recovery");
        assert!(
            matches!(err, NativeConfigError::Toml(_)),
            "expected a TOML type error, got: {err:?}"
        );
    }

    #[test]
    fn the_example_configs_supervision_block_is_the_shipped_default() {
        let cfg = ViewConfig::from_toml_str(EXAMPLE_TOML).expect("the example must parse");
        assert_eq!(cfg.supervision, SupervisionConfig::default());
    }

    /// The example spells both defaults out rather than leaving the table
    /// empty, so a user copying it keeps exactly what an untouched build
    /// gives them -- including the bare `<` the encoder itself spells
    /// `<lt>`.
    ///
    /// `profile` and `desktop_modifier` are the one exception: the example
    /// spells `"auto"` out loud, the same way `[ui] tier`/`theme`/`panes`
    /// spell `"auto"`, so their raw fields differ from
    /// [`KeysConfig::default`]'s `None` even though they resolve to the
    /// identical answer. Every `[keys.desktop]` row ships commented out, so
    /// `desktop` itself parses empty: a row is written only to override its
    /// chord's own derived spelling.
    #[test]
    fn the_example_configs_keys_block_is_the_shipped_default() {
        let cfg = ViewConfig::from_toml_str(EXAMPLE_TOML).expect("the example must parse");
        assert_eq!(
            cfg.keys,
            KeysConfig {
                profile: Some("auto".to_string()),
                desktop_modifier: Some("auto".to_string()),
                ..KeysConfig::default()
            }
        );
    }

    #[test]
    fn the_examples_supervision_switch_actually_turns_the_automatic_half_off() {
        // the example, edited the way its own comment tells a user to
        let edited = EXAMPLE_TOML.replace("auto_restart = true", "auto_restart = false");
        assert_ne!(edited, EXAMPLE_TOML, "the example must still ship the key");
        let cfg = ViewConfig::from_toml_str(&edited).expect("the edited example must parse");
        assert!(!cfg.supervision.auto_restart);
    }

    #[test]
    fn one_read_answers_every_table_from_disk() {
        let dir = view_test_support::ScratchDir::new("view-config-both").unwrap();
        let path = dir.join("view.toml");
        std::fs::write(
            &path,
            "[native]\ntree = false\n\n[supervision]\nauto_restart = false\n",
        )
        .expect("a temp config must be writable");
        let cfg = ViewConfig::load(Some(&path)).expect("both tables must load together");
        assert!(!cfg.native.enabled("tree"));
        assert!(!cfg.supervision.auto_restart);
    }

    #[test]
    fn no_path_and_no_file_are_both_every_default() {
        assert_eq!(
            ViewConfig::load(None).expect("no path must resolve"),
            ViewConfig::defaults()
        );
        let missing = Path::new(env!("CARGO_MANIFEST_DIR")).join("no-such-view.toml");
        assert_eq!(
            ViewConfig::load(Some(&missing)).expect("an absent file must resolve"),
            ViewConfig::defaults()
        );
    }
}
