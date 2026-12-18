//! Pure, consumer-facing description of view's native features. No I/O and
//! no serialization live here: the crate that reads `view.toml` resolves
//! these descriptions against a user's config, and the crates that paint or
//! drive a feature read the same table for its name and its off switch.

pub mod ai_context;
pub mod ai_event;
pub mod ai_fs;
pub mod ai_panel;
pub mod ai_registry;
pub mod browser_view;
pub mod channels;
pub mod chords;
pub mod devicons;
pub mod diff;
pub mod dvr;
pub mod ext;
pub mod fleet;
pub mod geometry;
pub mod git_guard;
pub mod image_view;
pub mod key_ids;
pub mod key_log;
pub mod keys;
pub mod mappings;
pub mod media_view;
pub mod open;
pub mod palette;
pub mod picker;
pub mod pill;
pub mod placement;
pub mod porcelain;
pub mod prompt;
pub mod registry;
pub mod speculate;
pub mod statusline;
pub mod submit_hold;
pub mod supervision;
pub mod surfaces;
pub mod text;
pub mod toast;
pub mod tree;
pub mod views;
