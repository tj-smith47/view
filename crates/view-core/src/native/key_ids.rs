//! The one name each action a key reaches goes by in `view.toml`: the same
//! id under `[keys]`, under `[keys.desktop]` where a desktop chord reaches
//! the action too, and in a notice that names the row.

use super::mappings::{default_maps, review_keys};

/// The `view.toml` id of one action a key reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyId {
    /// The id `[keys]` writes.
    pub id: &'static str,
    /// The feature the key invokes, `review` for a review key.
    pub feature: &'static str,
    /// The verb the key invokes, the second word of its `:View` form.
    pub verb: &'static str,
}

/// The id of the action `:View feature verb` invokes: the feature and the
/// verb joined by `_`, the one rule `[keys]`, `[keys.desktop]` and their
/// variables share.
macro_rules! feature_verb {
    ($feature:literal, $verb:literal) => {
        concat!($feature, "_", $verb)
    };
}
pub(crate) use feature_verb;

/// One [`KEY_IDS`] row.
macro_rules! key_id {
    ($feature:literal, $verb:literal) => {
        KeyId {
            id: feature_verb!($feature, $verb),
            feature: $feature,
            verb: $verb,
        }
    };
}

/// Every default key, then every review key.
static KEY_IDS: [KeyId; 38] = [
    key_id!("picker", "files"),
    key_id!("picker", "buffers"),
    key_id!("picker", "grep"),
    key_id!("tree", "toggle"),
    key_id!("notifications", "history"),
    key_id!("notifications", "pause"),
    key_id!("ai", "toggle"),
    key_id!("ai", "new"),
    key_id!("ai", "agents"),
    key_id!("ai", "end"),
    key_id!("palette", "open"),
    key_id!("ui", "gaps"),
    key_id!("ui", "cycle_surfaces"),
    key_id!("window", "new"),
    key_id!("window", "zoom"),
    key_id!("window", "fit"),
    key_id!("window", "flip"),
    key_id!("window", "float"),
    key_id!("window", "resize_mode"),
    key_id!("notifications", "dismiss"),
    key_id!("window", "to_tabpage_1"),
    key_id!("window", "to_tabpage_2"),
    key_id!("window", "to_tabpage_3"),
    key_id!("window", "to_tabpage_4"),
    key_id!("window", "to_tabpage_5"),
    key_id!("window", "to_tabpage_6"),
    key_id!("window", "to_tabpage_7"),
    key_id!("window", "to_tabpage_8"),
    key_id!("window", "to_tabpage_9"),
    key_id!("keys", "log"),
    key_id!("dvr", "scrub"),
    key_id!("review", "accept"),
    key_id!("review", "accept_all"),
    key_id!("review", "reject"),
    key_id!("review", "rediff"),
    key_id!("review", "leave"),
    key_id!("review", "next"),
    key_id!("review", "prev"),
];

/// The id of every action a default key or a review key reaches.
#[must_use]
pub fn key_ids() -> &'static [KeyId] {
    &KEY_IDS
}

/// The key that reaches `id`'s action when `view.toml` moves nothing, with
/// `<leader>` left for nvim to expand.
#[must_use]
pub fn default_key(id: &KeyId) -> &'static str {
    if id.feature == "review" {
        return review_keys()
            .iter()
            .find(|key| key.verb == id.verb)
            .map_or("", |key| key.lhs);
    }
    default_maps()
        .iter()
        .find(|spec| spec.feature == id.feature && spec.verb == id.verb)
        .map_or("", |spec| spec.lhs.as_ref())
}

/// The id of the action `feature verb` names, when a key reaches it.
#[must_use]
pub fn key_id(feature: &str, verb: &str) -> Option<&'static str> {
    KEY_IDS
        .iter()
        .find(|id| id.feature == feature && id.verb == verb)
        .map(|id| id.id)
}

#[cfg(test)]
mod tests {
    use super::super::chords::desktop_chords;
    use super::super::mappings::Rhs;
    use super::*;

    #[test]
    fn every_default_key_and_review_key_has_one_id() {
        let actions: Vec<(&str, &str)> = default_maps()
            .iter()
            .map(|spec| (spec.feature, spec.verb))
            .chain(review_keys().iter().map(|key| ("review", key.verb)))
            .collect();
        let named: Vec<(&str, &str)> = KEY_IDS.iter().map(|id| (id.feature, id.verb)).collect();
        assert_eq!(named, actions);
    }

    #[test]
    fn every_id_is_its_view_forms_feature_and_verb() {
        let ids = key_ids()
            .iter()
            .map(|id| (id.id, id.feature, id.verb))
            .chain(desktop_chords().iter().map(|c| (c.id, c.feature, c.verb)));
        for (id, feature, verb) in ids {
            assert_eq!(id, format!("{feature}_{verb}"));
        }
        for id in key_ids() {
            assert!(!default_key(id).is_empty(), "{id:?} has no default key");
        }
        for (i, id) in KEY_IDS.iter().enumerate() {
            assert!(
                KEY_IDS.iter().skip(i + 1).all(|other| other.id != id.id),
                "{} names two actions",
                id.id
            );
        }
    }

    #[test]
    fn a_chord_and_a_default_key_for_one_action_share_their_id() {
        for chord in desktop_chords()
            .iter()
            .filter(|chord| chord.rhs == Rhs::Invoke)
        {
            if let Some(id) = key_id(chord.feature, chord.verb) {
                assert_eq!(id, chord.id, "{} {}", chord.feature, chord.verb);
            }
        }
    }
}
