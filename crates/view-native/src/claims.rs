//! Settles which view feature holds a key that two of them claim: a
//! default map, a `[keys]` entry, a `[keys.desktop]` chord, or a key view's
//! own surfaces take before nvim sees it.

use std::borrow::Cow;

use view_core::msg::RpcCall;
use view_core::native::chords::{desktop_chord, DesktopModifier, KeyProfile, DESKTOP_CHORD_COUNT};
use view_core::native::key_ids;
use view_core::native::keys::{lhs_keys, Action, KeyBindings};
use view_core::native::mappings::{MappingSpec, FLEET_VERBS};

use crate::config::{
    profile, profile_report_value, ui_keys, ConfigKey, NativeConfig, Resolved, ResolvedConfig,
    Source, KEY_ACTIONS,
};
use crate::mappings::register_plan;

/// A key nvim answers in a buffer, through a registered mapping.
const BUFFER: u8 = 1;
/// A key view's own surfaces answer before nvim sees it.
const SURFACES: u8 = 2;
/// A key set on a buffer while a review shows a proposed change there,
/// where it stands over every key nvim answers in a buffer.
const REVIEW: u8 = BUFFER | 4;

/// Everything that decides which keys view holds this run.
#[derive(Debug, Clone, Copy)]
pub struct Inputs<'a> {
    /// The `[native]` switches.
    pub cfg: &'a NativeConfig,
    /// The key each of [`ui_keys`] registers under, in its order.
    pub ui_lhs: &'a [String],
    /// `[keys.desktop]`'s resolved rows.
    pub desktop: &'a [Resolved<String>; DESKTOP_CHORD_COUNT],
    /// The bindings `[keys]` resolved to, before any collision is settled.
    pub bindings: &'a KeyBindings,
    /// The profile whose chords are in play.
    pub profile: KeyProfile,
    /// The modifier the chords are spelled with.
    pub modifier: DesktopModifier,
    /// Whether the agent panel is on.
    pub ai: bool,
    /// Whether more than one agent may run, which holds the keys of
    /// `FLEET_VERBS`.
    pub fleet: bool,
    /// Whether the recording is on.
    pub dvr: bool,
    /// The key `<leader>` stands for, or `None` before nvim has said, when
    /// `<leader>` is compared as written.
    pub leader: Option<&'a str>,
}

/// The keys view holds once every collision is settled.
#[derive(Debug, Default)]
pub struct Settled {
    /// The mappings to register, one per key, in registration order.
    pub specs: Vec<MappingSpec>,
    /// The bindings view's own surfaces answer.
    pub bindings: KeyBindings,
    /// One for each collision settled.
    pub notices: Vec<String>,
    /// Each config row put back on its default.
    pub put_back: Vec<PutBack>,
    /// Whether any desktop chord is registered.
    pub chords: bool,
    /// The key each review key is set on while a review is open, in
    /// [`view_core::native::mappings::review_keys`] order.
    pub review_keys: Vec<String>,
}

/// A config row whose keys were put back on its default because another
/// view feature holds the key it moved onto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutBack {
    /// The row's table, `keys` or `keys.desktop`.
    pub table: &'static str,
    /// The row's key in that table.
    pub key: &'static str,
    /// The keys it holds this run, as a report prints them.
    pub value: String,
}

/// Every key view holds under `inputs`, with each key two view features
/// claim in one scope settled.
///
/// A feature moved onto a key another one holds goes back on its defaults.
/// A feature on its defaults keeps the key, and of two moved onto one key
/// the first keeps it. A key moved onto the start of another is kept and
/// reported. A buffer mapping and a key view's own surfaces
/// answer never collide, since the surface answers it where the mapping
/// does not.
#[must_use]
pub fn settle(inputs: &Inputs<'_>) -> Settled {
    let mut claimants = claimants(inputs);
    let (mut notices, put_back) = settle_claimants(&mut claimants);
    notices.extend(prefix_notices(&claimants));
    let chords = claimants
        .iter()
        .any(|c| c.row.is_some_and(|(table, _)| table == "keys.desktop"));
    let review_keys = claimants
        .iter()
        .filter(|c| c.scope == REVIEW)
        .map(|c| c.keys.first().cloned().unwrap_or_default())
        .collect();
    let mut bindings = inputs.bindings.clone();
    let specs = apply(claimants, &mut bindings);
    Settled {
        specs,
        bindings,
        notices,
        put_back,
        chords,
        review_keys,
    }
}

impl ResolvedConfig {
    /// The profile and modifier the keys are held under once the terminal
    /// has answered `kitty_kbd`, or before it has when that is `None`.
    fn held_under(&self, kitty_kbd: Option<bool>) -> (KeyProfile, DesktopModifier) {
        let (modifier, _, _) =
            profile::modifier_for(self.desktop_modifier.value, kitty_kbd.unwrap_or(false));
        let live = kitty_kbd.map_or(self.profile.value, |kitty| {
            profile::settled_profile(self.profile.value, self.profile_marker, kitty)
        });
        (live, modifier)
    }

    /// The keys this configuration holds once every collision is settled,
    /// on a terminal that answered `kitty_kbd` (`None` while it has not)
    /// and with `leader` for `<leader>`, with the agent panel on when `ai`
    /// is and more than one agent allowed when `fleet` is.
    #[must_use]
    pub fn held_keys(
        &self,
        kitty_kbd: Option<bool>,
        ai: bool,
        fleet: bool,
        leader: Option<&str>,
    ) -> Settled {
        let (profile, modifier) = self.held_under(kitty_kbd);
        settle(&Inputs {
            cfg: &self.tables.native,
            ui_lhs: self.tables.keys.ui_lhs(),
            desktop: &self.desktop,
            bindings: self.tables.keys.bindings(),
            profile,
            modifier,
            ai,
            fleet,
            dvr: self.tables.dvr.enabled,
            leader,
        })
    }

    /// Every row this configuration resolves, each key row showing the key
    /// the run holds on a terminal that answered `kitty_kbd`: a row put back
    /// on its default shows that default as derived, a desktop chord no
    /// layer moved shows its spelling under the modifier in force, and
    /// `keys.profile` says when an ssh login waits for the kitty keyboard
    /// protocol. Then the notice each collision owes.
    #[must_use]
    pub fn held_rows(
        &self,
        kitty_kbd: Option<bool>,
        ai: bool,
        fleet: bool,
        leader: Option<&str>,
    ) -> (Vec<(&'static ConfigKey, String, Source)>, Vec<String>) {
        let (profile, modifier) = self.held_under(kitty_kbd);
        let held = self.held_keys(kitty_kbd, ai, fleet, leader);
        let rows = self
            .rows()
            .into_iter()
            .map(|(key, value, source)| {
                match held
                    .put_back
                    .iter()
                    .find(|back| (back.table, back.key) == (key.table, key.key))
                {
                    Some(back) => (key, back.value.clone(), Source::Derived),
                    None if key.table == "keys.desktop" && source == Source::Derived => {
                        let lhs = desktop_chord(key.key)
                            .map_or(value, |chord| chord.lhs(modifier).to_string());
                        (key, lhs, source)
                    }
                    None if (key.table, key.key) == ("keys", "profile")
                        && profile != self.profile.value =>
                    {
                        let waits = format!(
                            "{} until the terminal reports the kitty keyboard protocol",
                            profile_report_value(profile, self.profile_marker)
                        );
                        (key, waits, source)
                    }
                    None => (key, value, source),
                }
            })
            .collect();
        (rows, held.notices)
    }
}

/// One view feature's keys this run, and the keys it holds when no config
/// row moves them.
#[derive(Debug, Clone)]
struct Claimant {
    /// The config row that moves the keys, `None` for a default map no row
    /// moves.
    row: Option<(&'static str, &'static str)>,
    /// The feature and verb a notice names, `ui gaps` or `sidebar wider`.
    name: String,
    keys: Vec<String>,
    /// [`Self::keys`], each as nvim stores it.
    canonical: Vec<Vec<String>>,
    defaults: Vec<String>,
    /// [`Self::defaults`], each as nvim stores it.
    default_canonical: Vec<Vec<String>>,
    /// [`BUFFER`], [`SURFACES`], both, or [`REVIEW`].
    scope: u8,
    /// The mapping each key registers, `None` for a key only view's own
    /// surfaces answer.
    spec: Option<MappingSpec>,
    /// The binding view's own surfaces resolve the keys through.
    action: Option<Action>,
}

impl Claimant {
    /// A claimant registering `spec` under each of `keys`, holding the
    /// spec's own key when `row` moves nothing.
    fn spec(
        row: Option<(&'static str, &'static str)>,
        spec: MappingSpec,
        keys: Vec<String>,
    ) -> Self {
        Self {
            row,
            name: format!("{} {}", spec.feature, spec.verb),
            defaults: vec![spec.lhs.to_string()],
            canonical: Vec::new(),
            default_canonical: Vec::new(),
            keys,
            scope: BUFFER,
            spec: Some(spec),
            action: None,
        }
    }

    /// The claimant with its keys and defaults spelled as nvim stores them,
    /// `<leader>` read as `leader`.
    fn canonicalized(mut self, leader: Option<&str>) -> Self {
        let stored = |keys: &[String]| keys.iter().map(|key| lhs_keys(key, leader)).collect();
        self.canonical = stored(&self.keys);
        self.default_canonical = stored(&self.defaults);
        self
    }

    /// Whether `key` is one of the keys it holds when no config row moves
    /// it.
    fn holds_as_default(&self, key: &[String]) -> bool {
        self.default_canonical.iter().any(|d| d == key)
    }

    /// `[keys] dvr_scrub`, the way a notice names the row.
    fn entry(&self) -> String {
        self.row
            .map_or_else(String::new, |(table, key)| format!("[{table}] {key}"))
    }
}

/// The keys a `[keys]` value `lhs` holds: none for the `""` that unbinds
/// it.
fn bound(lhs: &str) -> Vec<String> {
    if lhs.is_empty() {
        Vec::new()
    } else {
        vec![lhs.to_owned()]
    }
}

/// Whether two claimants answer a key in one place.
fn shares_scope(a: &Claimant, b: &Claimant) -> bool {
    a.scope & b.scope != 0
}

/// Every view feature that claims a key under `inputs`, in registration
/// order: the default maps, the review keys, the desktop chords, then the
/// keys only view's own surfaces answer.
fn claimants(inputs: &Inputs<'_>) -> Vec<Claimant> {
    let RpcCall::RegisterMappings { specs, .. } = register_plan(inputs.cfg, 0) else {
        return Vec::new();
    };
    // `[ai]` has no `[native]` switch and the recording's lives in `[dvr]`,
    // so both are applied here, to the chords as well
    let on = |spec: &MappingSpec| match spec.feature {
        "ai" => inputs.ai && (inputs.fleet || !FLEET_VERBS.contains(&spec.verb)),
        "dvr" => inputs.dvr,
        _ => true,
    };
    let mut claimants = Vec::with_capacity(specs.len() + DESKTOP_CHORD_COUNT + KEY_ACTIONS.len());
    for spec in specs.into_iter().filter(|spec| on(spec)) {
        let ui = ui_keys()
            .iter()
            .zip(inputs.ui_lhs)
            .find(|(ui, _)| (ui.feature, ui.verb) == (spec.feature, spec.verb));
        let claimant = if let Some((ui, lhs)) = ui {
            Claimant::spec(Some(("keys", ui.id)), spec, bound(lhs))
        } else if (spec.feature, spec.verb) == ("window", "resize_mode") {
            // `[keys] window_resize_mode` names every key the mode answers
            // to, in a buffer and on view's own surfaces alike
            Claimant {
                defaults: KeyBindings::default().spellings(Action::ResizeMode),
                scope: BUFFER | SURFACES,
                action: Some(Action::ResizeMode),
                ..Claimant::spec(
                    Some(("keys", "window_resize_mode")),
                    spec,
                    inputs.bindings.spellings(Action::ResizeMode),
                )
            }
        } else {
            let keys = vec![spec.lhs.to_string()];
            Claimant::spec(None, spec, keys)
        };
        claimants.push(claimant);
    }
    let review = ui_keys().iter().zip(inputs.ui_lhs);
    for (id, lhs) in review.filter(|(id, _)| id.feature == "review") {
        claimants.push(Claimant {
            row: Some(("keys", id.id)),
            name: format!("review {}", id.verb),
            keys: bound(lhs),
            canonical: Vec::new(),
            defaults: vec![key_ids::default_key(id).to_owned()],
            default_canonical: Vec::new(),
            scope: REVIEW,
            spec: None,
            action: None,
        });
    }
    let chords = profile::chord_rows(inputs.desktop, inputs.profile, inputs.modifier, inputs.cfg);
    for (chord, spec) in chords.into_iter().filter(|(_, spec)| on(spec)) {
        let keys = vec![spec.lhs.to_string()];
        claimants.push(Claimant {
            defaults: vec![chord.lhs(inputs.modifier).to_string()],
            ..Claimant::spec(Some(("keys.desktop", chord.id)), spec, keys)
        });
    }
    // the tree, the agent panel and a windowed notification stream each
    // answer the sidebar width keys while they hold focus
    let sidebar = inputs.cfg.enabled("tree") || inputs.cfg.enabled("notifications") || inputs.ai;
    for (key, action) in KEY_ACTIONS {
        let answered = match action {
            Action::Resize(_) => sidebar,
            Action::ComposerNewline => inputs.ai,
            // held through its default map above
            Action::ResizeMode => false,
        };
        if !answered {
            continue;
        }
        claimants.push(Claimant {
            row: Some(("keys", key)),
            name: key.replacen('_', " ", 1),
            keys: inputs.bindings.spellings(action),
            canonical: Vec::new(),
            defaults: KeyBindings::default().spellings(action),
            default_canonical: Vec::new(),
            scope: SURFACES,
            spec: None,
            action: Some(action),
        });
    }
    claimants
        .into_iter()
        .map(|claimant| claimant.canonicalized(inputs.leader))
        .collect()
}

/// How [`settle_claimants`] settles one collision.
enum Collision {
    /// `moved` goes back on its defaults, leaving `key` to `holder`.
    PutBack {
        holder: usize,
        moved: usize,
        key: String,
    },
    /// Two features on their defaults share `key`, stored as `shared`:
    /// `other` gives it up.
    Drop {
        holder: usize,
        other: usize,
        key: String,
        shared: Vec<String>,
    },
}

/// Settles every collision in `claimants` and returns the notices and the
/// rows put back. Repeats until no key has two claimants in one scope,
/// because a default put back can be the key another claimant was moved
/// onto. Each pass puts a moved claimant back for good or drops a key,
/// so it ends.
fn settle_claimants(claimants: &mut [Claimant]) -> (Vec<String>, Vec<PutBack>) {
    let mut notices = Vec::new();
    let mut put_back = Vec::new();
    while let Some(collision) = collision(claimants) {
        match collision {
            Collision::PutBack { holder, moved, key } => {
                let Some(name) = claimants.get(holder).map(|h| h.name.clone()) else {
                    break;
                };
                let Some(moved) = claimants.get_mut(moved) else {
                    break;
                };
                let defaults = moved.defaults.join(", ");
                notices.push(format!(
                    "The key {key} that {entry} names is already held by `{name}`, so `{}` \
                     stays on {defaults} this session. Set {entry} to another key.",
                    moved.name,
                    entry = moved.entry(),
                ));
                if let Some((table, key)) = moved.row {
                    put_back.push(PutBack {
                        table,
                        key,
                        value: defaults,
                    });
                }
                moved.keys.clone_from(&moved.defaults);
                moved.canonical.clone_from(&moved.default_canonical);
            }
            Collision::Drop {
                holder,
                other,
                key,
                shared,
            } => {
                let Some(name) = claimants.get(holder).map(|h| h.name.clone()) else {
                    break;
                };
                let Some(other) = claimants.get_mut(other) else {
                    break;
                };
                let remedy = match other.row {
                    Some(_) => format!(" Set {} to another key.", other.entry()),
                    None => String::new(),
                };
                notices.push(format!(
                    "Both `{name}` and `{}` hold {key} by default, so `{name}` keeps it this \
                     session.{remedy}",
                    other.name,
                ));
                let (keys, canonical) = other
                    .keys
                    .iter()
                    .zip(&other.canonical)
                    .filter(|(_, k)| **k != shared)
                    .map(|(key, k)| (key.clone(), k.clone()))
                    .unzip();
                other.keys = keys;
                other.canonical = canonical;
            }
        }
    }
    (notices, put_back)
}

/// The next collision to settle: the first moved claimant on a key one on
/// its defaults holds, then the first two moved onto one key, then the
/// first two defaults that share one.
fn collision(claimants: &[Claimant]) -> Option<Collision> {
    let mut both_moved = None;
    let mut both_held = None;
    for (i, first) in claimants.iter().enumerate() {
        for (j, other) in claimants.iter().enumerate().skip(i + 1) {
            if !shares_scope(first, other) {
                continue;
            }
            let Some(shared) = other.canonical.iter().find(|k| first.canonical.contains(k)) else {
                continue;
            };
            // a row moved onto one key keeps every one of its defaults it
            // still names, so being moved is a question about this key
            match (
                !first.holds_as_default(shared),
                !other.holds_as_default(shared),
            ) {
                (false, true) => {
                    return Some(Collision::PutBack {
                        holder: i,
                        moved: j,
                        key: spelled(other, shared),
                    })
                }
                (true, false) => {
                    return Some(Collision::PutBack {
                        holder: j,
                        moved: i,
                        key: spelled(first, shared),
                    })
                }
                (true, true) => {
                    both_moved.get_or_insert(Collision::PutBack {
                        holder: i,
                        moved: j,
                        key: spelled(other, shared),
                    });
                }
                (false, false) => {
                    both_held.get_or_insert(Collision::Drop {
                        holder: i,
                        other: j,
                        key: spelled(other, shared),
                        shared: shared.clone(),
                    });
                }
            }
        }
    }
    both_moved.or(both_held)
}

/// One notice for each key a config row moved onto the first keys of
/// another key held in its scope, since nvim then waits on it for the next
/// key. The first such longer key is named.
fn prefix_notices(claimants: &[Claimant]) -> Vec<String> {
    let mut notices = Vec::new();
    for (i, moved) in claimants.iter().enumerate() {
        let Some(_) = moved.row else { continue };
        for (key, canonical) in moved.keys.iter().zip(&moved.canonical) {
            if moved.holds_as_default(canonical) {
                continue;
            }
            let longer = claimants
                .iter()
                .enumerate()
                .filter(|(j, other)| *j != i && shares_scope(moved, other))
                .find_map(|(_, other)| {
                    other
                        .canonical
                        .iter()
                        .find(|k| k.len() > canonical.len() && k.starts_with(canonical))
                        .map(|k| (other, spelled(other, k)))
                });
            if let Some((other, other_key)) = longer {
                notices.push(format!(
                    "The key {key} that {entry} names starts the key {other_key} that `{}` \
                     holds, so pressing {key} waits for the next key this session. Set \
                     {entry} to a key that starts no other.",
                    other.name,
                    entry = moved.entry(),
                ));
            }
        }
    }
    notices
}

/// The key `claimant` spells as `canonical`.
fn spelled(claimant: &Claimant, canonical: &[String]) -> String {
    claimant
        .canonical
        .iter()
        .zip(&claimant.keys)
        .find_map(|(k, key)| (k == canonical).then(|| key.clone()))
        .unwrap_or_default()
}

/// The specs `claimants` register, in their order, and `bindings` with
/// each claimant's action answering to its keys.
fn apply(claimants: Vec<Claimant>, bindings: &mut KeyBindings) -> Vec<MappingSpec> {
    let mut specs = Vec::with_capacity(claimants.len());
    for claimant in claimants {
        if let Some(action) = claimant.action {
            if bindings.spellings(action) != claimant.keys {
                // a claimant's keys are its config's spellings or this
                // build's defaults, both of which the bindings already read
                let _ = bindings.rebind(action, &claimant.keys);
            }
        }
        let Some(spec) = claimant.spec else { continue };
        specs.extend(claimant.keys.into_iter().map(|key| MappingSpec {
            lhs: Cow::Owned(key),
            ..spec.clone()
        }));
    }
    specs
}

#[cfg(test)]
mod tests;
