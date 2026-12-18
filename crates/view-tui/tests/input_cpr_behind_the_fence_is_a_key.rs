//! A CPR-shaped keypress behind the terminal's own fence is a keypress.
//!
//! The fence is asked after the box glyph and a terminal answers in the
//! order it was asked, so once the fence has arrived no CPR answer is owed.
//! A legacy `Alt-F3` is `\x1b[1;3R`, a column-3 CPR byte for byte: read as
//! an answer it would take the box charset away for the session.
//!
//! Descriptor 0 is process state, so this file holds one test.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;
use view_core::msg::Msg;
use view_tui::input::InputSource;
use view_tui::terminal::TermSizeCell;
use view_tui::tiers::{EnvHints, Probe, PROBE_DEADLINE};

/// A fence from a terminal that never answered the CPR.
const FENCE: &[u8] = b"\x1b[?62;52;c";

/// A legacy `Alt-F3`.
const ALT_F3: &[u8] = b"\x1b[1;3R";

/// Disconfirm: the guard still taking a CPR behind the fence hands the
/// loop a late answer with `unicode_boxes` off and types no key.
#[test]
fn a_cpr_shaped_keypress_behind_the_fence_is_typed() {
    use std::os::fd::AsFd;

    let _watchdog = view_test_support::watchdog();
    let (master, slave) = common::stdin_pty();
    let mut hints = EnvHints::default();
    hints.locale = Some("en_US.UTF-8".to_owned());
    let probe = Probe::start(common::SlaveSource, &mut Vec::new(), PROBE_DEADLINE, &hints).unwrap();
    let outcome = probe.finish(Duration::ZERO);
    assert!(!outcome.fence_seen && !outcome.cpr_seen);
    assert!(outcome.caps.unicode_boxes, "the UTF-8 locale claims boxes");

    let mut input = InputSource::open_after_probe(&outcome).unwrap();
    let size = TermSizeCell::default();
    let mut seen = Vec::new();
    for bytes in [FENCE, ALT_F3] {
        rustix::io::write(&master, bytes).unwrap();
        assert!(
            common::wait_readable(slave.as_fd()),
            "the pty delivered nothing"
        );
        input.drain(&size, |msg| seen.push(msg));
    }
    assert!(
        !seen
            .iter()
            .any(|msg| matches!(msg, Msg::CapsAnsweredLate(_))),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|msg| matches!(msg, Msg::Key(_))),
        "{seen:?}"
    );

    drop(input);
    drop(master);
}
