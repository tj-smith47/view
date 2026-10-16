//! The keys typed while the capability probe holds the terminal are named
//! through the table the terminal's entry installs, complete keys and an
//! escape cut at its introducer alike. The table is process state, read
//! once, so this file holds one test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use view_tui::terminal::TerminalGuard;

#[test]
fn the_startup_residue_reads_through_the_installed_table() {
    let (_master, _slave) = common::stdin_pty();
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/terminfo");
    // SAFETY: this binary's one test sets these before any thread it
    // starts reads the environment
    #[allow(unsafe_code, clippy::disallowed_methods)]
    unsafe {
        std::env::set_var("TERM", "xterm-256color");
        std::env::set_var("TERMINFO", fixtures);
        std::env::set_var("TERMINFO_DIRS", "");
    }
    let _terminal = TerminalGuard::enter_bare().unwrap();
    // xterm's entry names Shift-F1 `kf13`
    assert_eq!(
        view_tui::keys::encode_residue_bytes(b"\x1b[1;2P", &[]),
        ["<F13>"]
    );
    assert_eq!(
        view_tui::keys::encode_residue_bytes(b"\x1b[1;2P\x1b[", &[]),
        ["<F13>", "<M-[>"]
    );
    assert_eq!(
        view_tui::keys::encode_residue_bytes(b"\x1b[1;2R", &[]),
        ["<F15>"]
    );
}
