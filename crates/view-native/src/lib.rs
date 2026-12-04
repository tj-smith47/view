//! Native features: picker, file tree, statusline, notifications, palette.

pub mod browser;
pub mod claims;
pub mod clipboard;
pub mod config;
pub mod image;
pub mod mappings;
pub mod paths;
pub mod picker;
pub mod report;
pub mod supersede;
pub mod toast;
pub mod tree;

pub(crate) use view_proc::spawn_thread;
