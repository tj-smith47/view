//! The browser tile's runner: the answer each of the tile's calls gets,
//! the Chromium child that draws the page (`run`, on unix), and the Chrome
//! DevTools Protocol messages view exchanges with it over the
//! `--remote-debugging-pipe` transport, including the mapping from view's
//! key notation and cell coordinates to the page's input events.
//!
//! Every byte a page can influence (titles, URLs, frame data) is read as
//! hostile input and is bounded by the caps each module states.

#[cfg(unix)]
pub(crate) mod cdp;
#[cfg(unix)]
pub(crate) mod input;
#[cfg(unix)]
pub(crate) mod run;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use view_core::msg::{BrowserCall, Msg};
use view_native::browser::detect::Detection;
use view_native::config::BrowserProfile;

use crate::wake::LoopSender;

/// `[browser] binary` and `[browser] profile`, recorded once at startup for
/// the tile's runner.
static CONFIG: OnceLock<(Option<PathBuf>, BrowserProfile)> = OnceLock::new();

/// Records `[browser] binary` and `[browser] profile` for every browser the
/// tile asks for.
pub(crate) fn configure(binary: Option<PathBuf>, profile: BrowserProfile) {
    let _ = CONFIG.set((binary, profile));
}

/// The browser the tile shows, and the ones stopped that have not finished
/// ending.
#[cfg(unix)]
#[derive(Default)]
struct Runs {
    current: Option<run::Run>,
    ending: Vec<run::Run>,
}

#[cfg(unix)]
impl Runs {
    /// Stops the current run and keeps it until it has ended, letting go
    /// of the ones that have.
    fn retire(&mut self) {
        if let Some(run) = self.current.take() {
            run.stop();
            self.ending.push(run);
        }
        self.ending
            .retain(|run| !run.wait_done(std::time::Duration::ZERO));
    }

    /// Stops the current run and waits up to `bound` in all for every run
    /// to have ended, answering whether they all did.
    fn finish(&mut self, bound: std::time::Duration) -> bool {
        self.retire();
        let deadline = std::time::Instant::now() + bound;
        self.ending.retain(|run| {
            !run.wait_done(deadline.saturating_duration_since(std::time::Instant::now()))
        });
        self.ending.is_empty()
    }
}

#[cfg(unix)]
static RUNS: std::sync::Mutex<Runs> = std::sync::Mutex::new(Runs {
    current: None,
    ending: Vec::new(),
});

/// Carries out `call`. Nothing here waits on the browser: a start hands the
/// search and the spawn to a thread of the run's own, which answers on
/// `loop_tx`, and every other call is queued for the run it names. Answers
/// the end a start the host refused a thread for owes the tile, for the
/// caller to route.
#[cfg(unix)]
#[must_use]
pub(crate) fn answer(call: BrowserCall, loop_tx: Option<LoopSender>) -> Option<Msg> {
    let mut runs = RUNS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match call {
        BrowserCall::Start {
            generation,
            url,
            page,
            frame,
            cells,
            dark,
            fps,
        } => {
            runs.retire();
            let geometry = run::Geometry { page, frame, cells };
            match run::start(
                generation,
                url,
                geometry,
                dark,
                fps,
                Box::new(find),
                sink(loop_tx),
            ) {
                Ok(run) => runs.current = Some(run),
                Err(err) => {
                    return Some(Msg::BrowserEnded {
                        generation,
                        reason: format!("The browser could not start a thread: {err}."),
                    })
                }
            }
        }
        BrowserCall::Stop { generation }
            if runs
                .current
                .as_ref()
                .is_some_and(|run| run.generation() == generation) =>
        {
            runs.retire();
        }
        call => {
            if let Some(run) = runs.current.as_ref() {
                run.call(call);
            }
        }
    }
    None
}

/// The tile answered on a host whose browser transport is not built: a
/// start ends at once with the notice saying so.
#[cfg(not(unix))]
#[must_use]
pub(crate) fn answer(call: BrowserCall, _loop_tx: Option<LoopSender>) -> Option<Msg> {
    let BrowserCall::Start { generation, .. } = call else {
        return None;
    };
    Some(Msg::BrowserEnded {
        generation,
        reason: view_native::browser::detect::WINDOWS_ABSENT.to_owned(),
    })
}

/// Stops the tile's browser when dropped, on every way out of the loop,
/// waiting on unix for it and every browser stopped before it to save a
/// kept profile, be reaped and have an ephemeral profile removed, up to
/// `run::quit_bound`. The browser is tied to view, so one that takes
/// longer ends with it.
pub(crate) struct StopsTheBrowser;

impl Drop for StopsTheBrowser {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let persistent = CONFIG
                .get()
                .is_some_and(|(_, profile)| *profile == BrowserProfile::Persistent);
            let _ = RUNS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .finish(run::quit_bound(persistent));
        }
    }
}

/// The browser the tile would drive with `configured` as `[browser]
/// binary`, searched for the way [`detection_in`] searches with this
/// process's `PATH`, home directory and user.
#[cfg(unix)]
pub(crate) fn detection(configured: Option<&Path>) -> Detection {
    let path_var = std::env::var_os("PATH");
    let home = std::env::home_dir();
    let euid_is_root = rustix::process::geteuid().is_root();
    detection_in(
        configured,
        path_var.as_deref(),
        Path::new(SYSTEM_APPLICATIONS),
        home.as_deref(),
        euid_is_root,
    )
}

/// The folder macOS installs applications in for every user.
pub(crate) const SYSTEM_APPLICATIONS: &str = "/Applications";

/// The browser the tile would drive with `configured` as `[browser]
/// binary`: searched for on `path_var` and, on macOS, in `applications`
/// and the application folder under `home`, and refused when
/// `euid_is_root`.
pub(crate) fn detection_in(
    configured: Option<&Path>,
    path_var: Option<&OsStr>,
    applications: &Path,
    home: Option<&Path>,
    euid_is_root: bool,
) -> Detection {
    let user = home.map(|home| home.join("Applications"));
    let mut roots: Vec<&Path> = Vec::new();
    if cfg!(target_os = "macos") {
        roots.push(applications);
        roots.extend(user.as_deref());
    }
    view_native::browser::detect::detect(configured, path_var, &roots, euid_is_root)
}

/// What the tile says in place of starting a browser when `detection`
/// found none it can run.
#[cfg(unix)]
pub(crate) fn unavailable_notice(detection: &Detection) -> String {
    view_native::browser::detect::notice(detection).unwrap_or_else(|| {
        "No Chromium-family browser found. Install chromium or set [browser] binary.".to_owned()
    })
}

/// Where a run's messages go: the loop's channel, refusing a message only
/// while it is full.
#[cfg(unix)]
fn sink(tx: Option<LoopSender>) -> run::Sink {
    Box::new(move |msg| {
        let Some(tx) = &tx else {
            return true;
        };
        !matches!(
            tx.try_send(msg),
            Err(std::sync::mpsc::TrySendError::Full(_))
        )
    })
}

/// The browser `[browser]` names or the search finds, and view's browser
/// folder in the state home, or the notice the tile ends with. Run on the
/// run's own thread, since a search of `PATH` can wait on a hung mount.
#[cfg(unix)]
fn find() -> Result<run::Launch, String> {
    let (configured, profile) = CONFIG.get().cloned().unwrap_or_default();
    let detection = detection(configured.as_deref());
    let Detection::Found { path, confinement } = detection else {
        return Err(unavailable_notice(&detection));
    };
    let state = view_native::paths::state_dir().ok_or_else(|| {
        "The browser has no folder for its profile. Set XDG_STATE_HOME or HOME.".to_owned()
    })?;
    Ok(run::Launch {
        binary: path,
        confinement,
        root: view_native::paths::cache_dir(&state).join("browser"),
        persistent: profile == BrowserProfile::Persistent,
    })
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn a_call_for_no_running_browser_is_answered_with_nothing() {
        assert!(answer(BrowserCall::Stop { generation: 9 }, None).is_none());
        assert!(answer(BrowserCall::Reload { generation: 9 }, None).is_none());
    }

    #[test]
    fn the_sink_refuses_a_message_only_while_the_channel_is_full() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let send = sink(Some(LoopSender::new(tx)));
        let page = || Msg::BrowserPage {
            generation: 1,
            url: String::new(),
            title: String::new(),
        };
        assert!(send(page()));
        assert!(!send(page()), "a full channel took the message");
        drop(rx);
        assert!(send(page()), "a closed channel is no one to wait for");
        assert!(sink(None)(page()));
    }

    /// A run whose search waits until the sender it answers is dropped.
    fn held_run(generation: u64) -> (run::Run, std::sync::mpsc::Sender<()>) {
        let (release, released) = std::sync::mpsc::channel::<()>();
        let run = run::start(
            generation,
            "about:blank".to_owned(),
            run::Geometry {
                page: (8, 8),
                frame: (8, 8),
                cells: (1, 1),
            },
            None,
            None,
            Box::new(move || {
                let _ = released.recv();
                Err("released".to_owned())
            }),
            Box::new(|_| true),
        )
        .unwrap();
        (run, release)
    }

    #[test]
    fn quitting_waits_for_a_replaced_run_still_ending() {
        let bound = view_test_support::host_deadline(std::time::Duration::from_secs(10));
        let mut runs = Runs::default();
        let (old, release_old) = held_run(1);
        runs.current = Some(old);
        runs.retire();
        let (new, release_new) = held_run(2);
        runs.current = Some(new);
        assert_eq!(runs.ending.len(), 1, "the replaced run is let go");
        drop(release_new);
        assert!(runs.current.as_ref().unwrap().wait_done(bound));
        assert!(
            !runs.finish(std::time::Duration::ZERO),
            "quitting did not wait for the run replaced before the current one"
        );
        assert_eq!(runs.ending.len(), 1);
        drop(release_old);
        assert!(runs.finish(bound));
        assert!(runs.ending.is_empty() && runs.current.is_none());
    }
}
