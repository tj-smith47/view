//! The browser tile's runner: the answer each of the tile's calls gets,
//! and the Chrome DevTools Protocol messages view exchanges with a Chromium
//! over the `--remote-debugging-pipe` transport, including the mapping from
//! view's key notation and cell coordinates to the page's input events.
//!
//! No browser process is started: a start looks for a browser and ends the
//! tile with what it found. Every byte a page can influence (titles, URLs,
//! frame data) is read as hostile input and is bounded by the caps each
//! module states.

// the protocol modules have no caller outside their own tests in this build
#![cfg_attr(not(test), allow(dead_code))]

pub(crate) mod cdp;
pub(crate) mod input;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use view_core::msg::{BrowserCall, Msg};
use view_native::browser::detect::{detect, notice, Detection};

use crate::wake::LoopSender;

/// `[browser] binary`, recorded once at startup for the tile's runner.
static BINARY: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Records `[browser] binary` for every browser the tile asks for.
pub(crate) fn configure(binary: Option<PathBuf>) {
    let _ = BINARY.set(binary);
}

/// Carries out `call`. No browser runs in this build, so a start looks for
/// one on a thread of its own, since a search of `PATH` can wait on a hung
/// mount, and that thread answers on `loop_tx` with the tile's end and the
/// reason a person reads: no browser found, a root session refused, or a
/// found browser that could not be started. Answers the end a start the
/// host refused a thread for owes the tile, for the caller to route. Every
/// other call names a browser that is not running and is answered with
/// nothing. With no channel wired there is no one to tell.
#[must_use]
pub(crate) fn answer(call: BrowserCall, loop_tx: Option<LoopSender>) -> Option<Msg> {
    let BrowserCall::Start { generation, .. } = call else {
        return None;
    };
    let configured = BINARY.get().cloned().flatten();
    let search = move || {
        let ended = Msg::BrowserEnded {
            generation,
            reason: start_refusal(configured.as_deref()),
        };
        if let Some(tx) = loop_tx {
            let _ = tx.send(ended);
        }
    };
    match view_proc::spawn_thread("view-browser-detect", search) {
        Ok(_) => None,
        Err(err) => Some(Msg::BrowserEnded {
            generation,
            reason: format!("view: the browser could not start a thread: {err}"),
        }),
    }
}

fn start_refusal(configured: Option<&Path>) -> String {
    let user = std::env::home_dir().map(|home| home.join("Applications"));
    let mut roots: Vec<&Path> = Vec::new();
    if cfg!(target_os = "macos") {
        roots.push(Path::new("/Applications"));
        roots.extend(user.as_deref());
    }
    let path_var = std::env::var_os("PATH");
    reason(&detect(
        configured,
        path_var.as_deref(),
        &roots,
        euid_is_root(),
    ))
}

/// The notice a start ends with after `detection`.
fn reason(detection: &Detection) -> String {
    match detection {
        Detection::Found { path, .. } => format!(
            "view: the browser at {} could not be started; this build does not run it yet",
            path.display()
        ),
        other => notice(other).unwrap_or_else(|| {
            "view: no Chromium-family browser found. Install chromium or set [browser] binary"
                .to_owned()
        }),
    }
}

#[cfg(unix)]
fn euid_is_root() -> bool {
    rustix::process::geteuid().is_root()
}

#[cfg(not(unix))]
fn euid_is_root() -> bool {
    false
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn a_start_is_answered_from_a_thread_through_the_loop_channel() {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let start = BrowserCall::Start {
            generation: 9,
            url: "https://docs.rs".to_owned(),
            px: (800, 600),
        };
        assert!(
            answer(start, Some(LoopSender::new(tx))).is_none(),
            "the loop thread answered the start itself"
        );
        let deadline = view_test_support::host_deadline(std::time::Duration::from_secs(10));
        match rx.recv_timeout(deadline) {
            Ok(Msg::BrowserEnded { generation, reason }) => {
                assert_eq!(generation, 9);
                assert!(reason.starts_with("view: "), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        assert!(answer(BrowserCall::Stop { generation: 9 }, None).is_none());
        assert!(answer(BrowserCall::Reload { generation: 9 }, None).is_none());
    }

    #[test]
    fn a_found_an_absent_and_a_refused_browser_each_end_with_their_own_notice() {
        let found = reason(&Detection::Found {
            path: PathBuf::from("/opt/chromium"),
            confinement: None,
        });
        assert!(
            found.contains("/opt/chromium could not be started"),
            "{found}"
        );
        let absent = reason(&Detection::Absent {
            searched: vec!["chromium".to_owned()],
            reason: None,
        });
        assert!(absent.contains("searched chromium"), "{absent}");
        assert!(
            absent.contains("no Chromium-family browser found"),
            "{absent}"
        );
        let refused = reason(&Detection::Refused(
            view_native::browser::detect::ROOT_REFUSAL,
        ));
        assert_eq!(refused, view_native::browser::detect::ROOT_REFUSAL);
    }
}
