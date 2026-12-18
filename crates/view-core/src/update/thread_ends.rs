//! What the loop does when one of view's own threads ends under it.

use crate::model::Model;
use crate::msg::Effect;

/// The opening every background-failure notice shares, so a later failure
/// replaces the standing one.
pub(super) const BACKGROUND_FAILURE_FAMILY: &str = "view: a background task stopped ";

/// Why the session ended when the keyboard reader did.
const INPUT_LOST: &str = "the keyboard reader stopped, so the session ended";

/// What the user is told when the timer thread cannot start.
pub(super) const TIMER_UNAVAILABLE: &str = "view: the timer could not start, so notices \
     will not leave on their own and key sequences will not time out this session. Restart \
     view to get them back.";

/// Answers [`crate::msg::Msg::BackgroundTaskFailed`] with a notice naming
/// the thread and the file its panic was written to.
pub(super) fn notice(
    model: &mut Model,
    thread: &str,
    log: Option<std::path::PathBuf>,
) -> Vec<Effect> {
    let text = match log {
        Some(log) => format!(
            "{BACKGROUND_FAILURE_FAMILY}after an internal error ({thread}). The details are in {}.",
            log.display()
        ),
        None => format!("{BACKGROUND_FAILURE_FAMILY}after an internal error ({thread})."),
    };
    model.dirty = true;
    model
        .engine
        .record_native_notice_once(BACKGROUND_FAILURE_FAMILY, text)
}

/// Answers [`crate::msg::Msg::InputLost`]: the session ends, and `main`
/// prints why once the terminal is back.
pub(super) fn input_lost(model: &mut Model) -> Vec<Effect> {
    model.running = false;
    model.fatal_reason = Some(INPUT_LOST.to_string());
    vec![Effect::Quit { exit_code: 1 }]
}

/// Answers [`crate::msg::Msg::TimerUnavailable`] with a notice that stays
/// up, since nothing could take a timed one down.
pub(super) fn timer_unavailable(model: &mut Model) -> Vec<Effect> {
    model.dirty = true;
    model
        .engine
        .record_native_notice_sticky_once(TIMER_UNAVAILABLE, TIMER_UNAVAILABLE.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use crate::model::Model;
    use crate::msg::{Effect, Msg};
    use crate::update::update;

    fn notice_lines(m: &Model) -> Vec<String> {
        m.engine
            .messages
            .entries
            .iter()
            .map(|entry| {
                entry
                    .content()
                    .iter()
                    .map(|(_, text)| text.as_str())
                    .collect()
            })
            .collect()
    }

    /// A worker's panic stands as one notice naming the thread and the log,
    /// and a second failure replaces it.
    #[test]
    fn a_background_failure_is_one_notice_naming_its_thread_and_log() {
        let mut m = Model::new();
        let _ = update(
            &mut m,
            Msg::BackgroundTaskFailed {
                thread: "view-picker".into(),
                log: Some("/state/view/panics.log".into()),
            },
        );
        assert_eq!(
            notice_lines(&m),
            [
                "view: a background task stopped after an internal error (view-picker). \
              The details are in /state/view/panics.log."
            ]
        );
        assert!(m.dirty);
        let _ = update(
            &mut m,
            Msg::BackgroundTaskFailed {
                thread: "image-decode".into(),
                log: None,
            },
        );
        assert_eq!(
            notice_lines(&m),
            ["view: a background task stopped after an internal error (image-decode)."]
        );
    }

    /// A lost keyboard ends the session with its reason for `main` to print.
    #[test]
    fn a_lost_keyboard_ends_the_session_and_says_why() {
        let mut m = Model::new();
        let effects = update(&mut m, Msg::InputLost);
        assert!(matches!(&effects[..], [Effect::Quit { exit_code: 1 }]));
        assert!(!m.running);
        assert_eq!(m.fatal_reason.as_deref(), Some(super::INPUT_LOST));
    }

    /// A timer thread that cannot start is said once, in a notice that
    /// stays up and says what to do.
    #[test]
    fn a_timer_that_cannot_start_is_one_standing_notice() {
        let mut m = Model::new();
        let _ = update(&mut m, Msg::TimerUnavailable);
        let _ = update(&mut m, Msg::TimerUnavailable);
        assert_eq!(notice_lines(&m), [super::TIMER_UNAVAILABLE]);
        assert!(m
            .engine
            .messages
            .entries
            .iter()
            .all(|entry| entry.kind == "native_sticky"));
    }
}
