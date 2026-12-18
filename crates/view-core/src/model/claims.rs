//! The keys this session registered and whether the user's config maps
//! `:`, as the engine answered them.

use super::Model;
use crate::native::mappings::MappingClaim;

impl Model {
    /// The default keys this session registered; see
    /// [`Model::record_claimed_keys`].
    #[must_use]
    pub fn claimed_keys(&self) -> &[MappingClaim] {
        &self.claimed_keys
    }

    /// What a hint prints for reaching `feature verb`: the key this session
    /// registered for it, or its `:View` form where no key of view's own
    /// reaches it.
    #[must_use]
    pub fn reach(&self, feature: &str, verb: &str) -> String {
        self.claimed_keys
            .iter()
            .find(|claim| claim.feature == feature && claim.verb == verb && !claim.had_user_mapping)
            .map_or_else(
                || format!(":View {feature} {verb}"),
                |claim| claim.lhs.clone(),
            )
    }

    /// Records the engine's answer to one mapping registration, replacing
    /// any earlier answer rather than appending to it.
    ///
    /// Registration happens once per session, so a second answer is a
    /// re-registration and describes the same keys; appending would make the
    /// claim report grow a duplicate row per key.
    pub fn record_claimed_keys(&mut self, claimed: Vec<MappingClaim>) {
        self.claimed_keys = claimed;
    }

    /// Whether the user's config maps `:` in normal or visual mode; see
    /// [`Model::record_colon_mapped`].
    #[must_use]
    pub fn colon_mapped(&self) -> bool {
        self.colon_mapped
    }

    /// Records the engine's reading of whether `:` is mapped, replacing the
    /// earlier one.
    ///
    /// Read twice at least: once with the mapping registration, and again
    /// whenever a plugin loads after it. The later reading is the true one,
    /// which is why this replaces rather than latching -- a plugin that maps
    /// `:` and is then unloaded leaves the key free again.
    pub fn record_colon_mapped(&mut self, mapped: bool) {
        self.colon_mapped = mapped;
    }
}
