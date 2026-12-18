//! Every panic in the process is appended to view's panic log, whether or
//! not `VIEW_LOG` is set, and a panic on any thread but the loop's raises a
//! notice through [`Msg::BackgroundTaskFailed`].
//!
//! A panic inside a picture decode is answered as a damaged picture and
//! raises no notice, as does one on a pool that aborts the process. A panic
//! off the loop thread whose line reached the log prints nothing else, so
//! no text lands over the editor's screen or over a program the terminal is
//! lent to.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use view_core::msg::Msg;

use crate::wake::LoopSender;

/// Where a panic off the loop thread is raised, once the loop exists.
static NOTICES: OnceLock<LoopSender> = OnceLock::new();

/// Past this size the log is started over, so a panic that repeats cannot
/// fill the disk.
const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// `panics.log` in view's own state directory, `None` where no state
/// directory can be resolved.
#[must_use]
pub fn log_path() -> Option<PathBuf> {
    view_native::paths::state_dir()
        .map(|dir| view_native::paths::cache_dir(&dir).join("panics.log"))
}

/// Chains the report ahead of the panic hook already installed. The thread
/// that calls this is the loop's: its panic is written down and raises no
/// notice, since the session is ending.
pub fn install(log: Option<PathBuf>) {
    if let Some(dir) = log.as_deref().and_then(Path::parent) {
        let _ = std::fs::create_dir_all(dir);
    }
    chain(
        std::thread::current().id(),
        log,
        &NOTICES,
        |_| true,
        view_tui::terminal::aborts_on_panic,
    );
}

/// Hands the report the loop's sender, so a later panic off the loop
/// thread is raised as a notice. The first call wins.
pub fn notify_through(tx: LoopSender) {
    let _ = NOTICES.set(tx);
}

/// Chains the report ahead of the hook already installed. A panic off
/// `owner` on a thread `quiet` accepts, whose line was written, skips that
/// hook, whose last link is std's message on stderr. A panic on a thread
/// whose name `aborts` accepts raises no notice.
fn chain(
    owner: std::thread::ThreadId,
    log: Option<PathBuf>,
    notices: &'static OnceLock<LoopSender>,
    quiet: fn(&std::thread::Thread) -> bool,
    aborts: fn(Option<&str>) -> bool,
) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let damaged_picture = view_native::image::decoding_here();
        let line = format!(
            "view {} thread '{name}' panicked at {}: {}{}",
            env!("CARGO_PKG_VERSION"),
            info.location()
                .map_or_else(|| "an unknown place".to_string(), ToString::to_string),
            crate::runtime::panic_message(info.payload()),
            if damaged_picture {
                " (answered as a damaged picture)"
            } else {
                ""
            },
        );
        crate::vlog::log("panic", &line);
        let written = log.as_deref().is_some_and(|log| append(log, &line).is_ok());
        let worker = thread.id() != owner;
        // the decode catches its own panic and keeps running, and the
        // person is already told the picture is damaged. A pool that aborts
        // has handed the terminal back, and a notice would wake the loop to
        // paint over the shell before the abort lands.
        if worker && !damaged_picture && !aborts(thread.name()) {
            if let Some(tx) = notices.get() {
                // never a blocking send: the panicking thread may be the
                // one the loop is waiting on
                let _ = tx.try_send(Msg::BackgroundTaskFailed {
                    thread: name.to_string(),
                    log: log.clone().filter(|_| written),
                });
            }
        }
        // on Windows stderr is still the console the editor draws on
        if !(worker && written && quiet(&thread)) {
            prev(info);
        }
    }));
}

/// Appends `line` to `log` with the time it was written, starting the file
/// over once it passes [`MAX_LOG_BYTES`].
fn append(log: &Path, line: &str) -> std::io::Result<()> {
    let fresh = std::fs::metadata(log).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES);
    let mut options = std::fs::OpenOptions::new();
    options
        .create(true)
        .append(!fresh)
        .write(true)
        .truncate(fresh);
    // a panic message can quote buffer text or a path
    let mut file = view_proc::writer::open_private_log(&mut options, log)?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    writeln!(file, "{secs} {line}")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::sync::mpsc;

    /// A log it opens is readable by its owner alone, an older one left
    /// open to others included.
    #[cfg(unix)]
    #[test]
    fn an_opened_log_is_closed_to_other_users() {
        use std::os::unix::fs::PermissionsExt;
        let dir = view_test_support::ScratchDir::new("panic-log-private").unwrap();
        let path = dir.path().join("panic.log");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        append(&path, "a line").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    }

    static TEST_NOTICES: OnceLock<LoopSender> = OnceLock::new();
    static QUIET_NOTICES: OnceLock<LoopSender> = OnceLock::new();
    /// Held across each test's hook installation. A take and a set are two
    /// steps, and a second test installing between them sets its own hook
    /// over the first one's, which then never runs.
    static INSTALLING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A panic off the owning thread is written to the log and raised as a
    /// notice naming the thread; one on the owning thread is written down
    /// and raises nothing.
    #[test]
    fn a_panic_is_logged_and_raised_off_the_owning_thread_alone() {
        let _watchdog = view_test_support::watchdog();
        // the hook outlives this test, and with the directory gone a later
        // panic in this binary writes nothing
        let scratch = view_test_support::ScratchDir::new("panic-report").expect("scratch");
        let log = scratch.path().join("panics.log");
        let (tx, rx) = mpsc::sync_channel(4);
        assert!(TEST_NOTICES.set(LoopSender::new(tx)).is_ok());
        {
            let _installing = INSTALLING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            chain(
                std::thread::current().id(),
                Some(log.clone()),
                &TEST_NOTICES,
                |_| false,
                |_| false,
            );
        }

        let worker = std::thread::Builder::new()
            .name("test-reported-worker".into())
            .spawn(|| panic!("a reported failure"))
            .unwrap();
        assert!(worker.join().is_err());
        // the hook is the process's, so other tests' panics reach it too
        let deadline = view_test_support::host_deadline(std::time::Duration::from_secs(5));
        let named = loop {
            match rx
                .recv_timeout(deadline)
                .expect("the panic raised a notice")
            {
                Msg::BackgroundTaskFailed { thread, log } if thread == "test-reported-worker" => {
                    break log;
                }
                Msg::BackgroundTaskFailed { .. } => {}
                other => panic!("expected BackgroundTaskFailed, got {other:?}"),
            }
        };
        assert_eq!(named, Some(log.clone()));

        assert!(std::panic::catch_unwind(|| panic!("the owner fails")).is_err());
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.contains("thread 'test-reported-worker' panicked at ")
                && text.contains(": a reported failure"),
            "{text}"
        );
        assert!(text.contains(": the owner fails"), "{text}");
        let owner = std::thread::current().name().map(str::to_owned);
        assert!(
            !rx.try_iter().any(|msg| matches!(
                msg,
                Msg::BackgroundTaskFailed { thread, .. } if Some(thread.as_str()) == owner.as_deref()
            )),
            "the owning thread's panic raised a notice"
        );
    }

    /// On a quiet thread, a worker panic is written down and raised
    /// without reaching the hook beneath, and an owner panic still reaches
    /// it. A decoder panic the decode catches is written down as a damaged
    /// picture and raises no notice, as is a panic on a pool that aborts.
    #[test]
    fn a_reported_worker_panic_prints_nothing_and_a_damaged_picture_raises_no_notice() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let _watchdog = view_test_support::watchdog();
        let scratch = view_test_support::ScratchDir::new("panic-quiet").expect("scratch");
        let log = scratch.path().join("panics.log");
        let (tx, rx) = mpsc::sync_channel(8);
        assert!(QUIET_NOTICES.set(LoopSender::new(tx)).is_ok());
        let owner = std::thread::current().id();
        let beneath = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&beneath);
        let installing = INSTALLING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            if thread.id() == owner
                || thread
                    .name()
                    .is_some_and(|name| name.starts_with("test-quiet-"))
            {
                counted.fetch_add(1, Ordering::SeqCst);
            }
            prev(info);
        }));
        // quiet for this test's threads alone, so another test's panic still
        // reaches the hooks beneath
        chain(
            owner,
            Some(log.clone()),
            &QUIET_NOTICES,
            |thread| {
                thread
                    .name()
                    .is_some_and(|name| name.starts_with("test-quiet-"))
            },
            |name| name == Some("test-quiet-aborting-pool"),
        );
        drop(installing);

        let worker = std::thread::Builder::new()
            .name("test-quiet-worker".into())
            .spawn(|| panic!("a quiet failure"))
            .unwrap();
        assert!(worker.join().is_err());
        assert_eq!(
            beneath.load(Ordering::SeqCst),
            0,
            "the worker panic printed"
        );
        let pool = std::thread::Builder::new()
            .name("test-quiet-aborting-pool".into())
            .spawn(|| panic!("a pool fails"))
            .unwrap();
        assert!(pool.join().is_err());

        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../view-native/tests/fixtures/image/rgba.png");
        let decoder = std::thread::Builder::new()
            .name("test-quiet-decode".into())
            .spawn(move || {
                let asked = std::cell::Cell::new(0);
                view_native::image::decode(&fixture, || {
                    asked.set(asked.get() + 1);
                    assert!(asked.get() < 3, "a decoder fails");
                    false
                })
            })
            .unwrap();
        let got = decoder.join().unwrap();
        assert!(
            matches!(&got, Err(view_native::image::DecodeError::Malformed(_))),
            "{got:?}"
        );
        assert_eq!(
            beneath.load(Ordering::SeqCst),
            0,
            "the decoder panic printed"
        );

        assert!(std::panic::catch_unwind(|| panic!("the quiet owner fails")).is_err());
        assert_eq!(
            beneath.load(Ordering::SeqCst),
            1,
            "the owner panic was silenced"
        );

        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains(": a quiet failure"), "{text}");
        assert!(
            text.contains("thread 'test-quiet-aborting-pool' panicked at ")
                && text.contains(": a pool fails"),
            "{text}"
        );
        assert!(
            text.lines().any(
                |line| line.contains("thread 'test-quiet-decode' panicked at ")
                    && line.ends_with(": a decoder fails (answered as a damaged picture)")
            ),
            "{text}"
        );
        // the hook sends before the panicking thread unwinds, so every
        // notice these panics raise is already queued
        let raised: Vec<String> = rx
            .try_iter()
            .filter_map(|msg| match msg {
                Msg::BackgroundTaskFailed { thread, .. } if thread.starts_with("test-quiet-") => {
                    Some(thread)
                }
                _ => None,
            })
            .collect();
        assert_eq!(raised, ["test-quiet-worker"]);
    }
}
