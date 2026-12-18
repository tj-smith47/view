//! The panel's own projection of one outstanding `session/request_permission`.
//!
//! `PermissionOption`/`PermissionOptionKind` are `view-core`'s own closed
//! vocabulary (`crate::native::ai_event`), not an ACP or `view-ai` type, so
//! holding them here does not reopen the boundary this module's own doc
//! guards: the module that speaks the wire still owns every JSON shape and
//! every wire string, and stamps them onto this vocabulary before an event
//! ever reaches here.

use crate::native::ai_event::{AgentLocation, PermissionOption, PermissionOptionKind};
use crate::native::text::wrap_line;
use crate::native::views::{Span, StyleRole};

/// One outstanding permission request the agent is blocked on: which
/// boundary id answering it must cite, a display question, and the options
/// the agent itself offered.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPrompt {
    /// Correlates an answer back to this request; echoed verbatim into
    /// `AiCommand::AnswerPermission`.
    pub request_id: u64,
    /// The tool call the request asks about, matched against the review of
    /// the change that call proposed.
    pub tool_call_id: String,
    pub prompt: String,
    /// The request's own `toolCall.kind`, verbatim from the wire (see
    /// [`crate::native::ai_event::AiEvent::PermissionRequested`]'s field
    /// doc), and `None` for an agent that named no kind.
    pub tool_kind: Option<String>,
    /// The agent's own offered choices, in the order it sent them. Never a
    /// view-side default: an option the agent did not present is
    /// unrepresentable here, the same invariant
    /// [`crate::native::ai_event::AiEvent::PermissionRequested`]'s own doc
    /// states for the event this prompt is built from.
    pub options: Vec<PermissionOption>,
    /// Whether a frame carrying this question has reached the terminal.
    /// See [`PermissionPrompt::note_shown`].
    shown: bool,
    /// The files and lines the question is about, in the agent's order.
    locations: Vec<AgentLocation>,
}

impl PermissionPrompt {
    /// Builds the prompt an [`crate::native::ai_event::AiEvent::PermissionRequested`]
    /// folds into [`super::AiPanelState::pending_permission`]. Names `title`
    /// when the agent sent one, falling back to `tool_call_id`: the wire's
    /// `RequestPermissionRequest.toolCall` member is a `ToolCallUpdate`
    /// (`docs/acp-v1-wire-capture.md`'s `## RequestPermissionRequest`
    /// section dumps its `$defs` verbatim), and `ToolCallUpdate` requires
    /// only `toolCallId`. `title` is optional there, so an agent that
    /// omits it still gets a question naming the call it asks about.
    #[must_use]
    pub fn new(
        request_id: u64,
        tool_call_id: &str,
        title: Option<String>,
        tool_kind: Option<String>,
        options: Vec<PermissionOption>,
    ) -> Self {
        let name = title.unwrap_or_else(|| tool_call_id.to_string());
        Self {
            request_id,
            tool_call_id: tool_call_id.to_string(),
            prompt: format!("Permission requested for {name}"),
            tool_kind,
            options,
            shown: false,
            locations: Vec::new(),
        }
    }

    /// This prompt, about the files and lines in `locations`.
    #[must_use]
    pub fn with_locations(self, locations: Vec<AgentLocation>) -> Self {
        Self { locations, ..self }
    }

    /// The files and lines the question is about; empty when the agent
    /// named none.
    #[must_use]
    pub fn locations(&self) -> &[AgentLocation] {
        &self.locations
    }

    /// Records that a frame carrying this question reached the terminal.
    ///
    /// A digit read before then was typed at the composer the question
    /// replaced, and `1` would allow a tool call nobody was asked about.
    pub fn note_shown(&mut self) {
        self.shown = true;
    }

    /// Records that this question left the screen, so a key reads it again
    /// only after the next frame carrying it.
    pub(crate) fn note_hidden(&mut self) {
        self.shown = false;
    }

    /// Whether [`note_shown`](Self::note_shown) has run, so a key may
    /// answer this question.
    #[must_use]
    pub fn shown(&self) -> bool {
        self.shown
    }

    /// The offered option `key` selects: the digit keys, one per offered
    /// option in the order the agent sent them, `1` first.
    ///
    /// Digits rather than letters keyed to the option kinds, and
    /// unconditionally rather than only while a review is also open. A diff
    /// review owns `a` for "accept this hunk" (`super::review`), a
    /// permission prompt used to own `a` for "allow always", and both fill
    /// on the same agent edit with the permission consuming keys first --
    /// so the one key a user reaches for by muscle memory answered the
    /// invisible question with the most standing consequence of any answer
    /// offered. Digits belong to neither of the panel's other key owners, so
    /// the collision stops existing rather than being arbitrated by which
    /// state happens to be open; and a vocabulary that changed with
    /// invisible other state would be the same class of defect.
    ///
    /// Only the first nine options are reachable, which is what
    /// [`Self::render_rows`] paints a digit against. There is no key beyond
    /// `9`, and a row labelled with a number nothing answers would promise
    /// one.
    #[must_use]
    pub fn option_for_key(&self, key: char) -> Option<&PermissionOption> {
        let index = usize::try_from(key.to_digit(10)?).ok()?.checked_sub(1)?;
        self.options.get(index)
    }

    /// The prompt's own paint rows: the question, one row per offered option
    /// carrying the digit that answers it, its display name and its wire
    /// kind, and the hint row naming the way out.
    ///
    /// Every row carries a role of its own ([`StyleRole::AiPermissionAsk`]
    /// and friends), so an unanswered question does not paint as more
    /// transcript, and the answer with standing consequence does not paint
    /// as the answer without one.
    ///
    /// Each row is wrapped to `width` cells, an option's continuation
    /// indented under its name: what an always-answer covers is the end of
    /// the agent's own option name, and a row cut at the frame hides it.
    #[must_use]
    pub fn render_rows(&self, width: usize) -> Vec<Vec<Span>> {
        let mut rows = hanging_rows("", &self.prompt, width, StyleRole::AiPermissionAsk);
        for (index, option) in self.options.iter().enumerate() {
            // A tenth option and beyond has no digit to be answered with,
            // so it is not given one to press.
            let key = match index + 1 {
                key @ 1..=9 => key.to_string(),
                _ => UNREACHABLE_OPTION_MARK.to_string(),
            };
            rows.extend(hanging_rows(
                &format!("{}{key} ", " ".repeat(OPTION_INDENT)),
                &format!("{} ({})", option.name, kind_label(option.kind)),
                width,
                option_role(option.kind),
            ));
        }
        rows.extend(hanging_rows(
            "",
            KEY_HINT,
            width,
            StyleRole::AiPermissionAsk,
        ));
        rows
    }

    /// The cell the keyboard is waiting at, as a `(row, column)` offset into
    /// [`Self::render_rows`]'s own rows: the first option's digit, or the
    /// question's own first cell when the agent offered no options and
    /// `<Esc>` is the only answer left.
    ///
    /// Lives beside the rows it indexes because it is the same layout
    /// decision: an indent or a leading row counted twice is a caret one
    /// cell off the key it names.
    #[must_use]
    pub fn answer_cell(&self, width: usize) -> (usize, usize) {
        if self.options.is_empty() {
            (0, 0)
        } else {
            (wrap_line(&self.prompt, width.max(1)).len(), OPTION_INDENT)
        }
    }
}

/// `text` wrapped to `width` cells behind `lead`, with every row after the
/// first indented by the lead's own width so a wrapped option reads as one
/// entry. `lead` is ASCII, so its length is its width in cells.
fn hanging_rows(lead: &str, text: &str, width: usize, role: StyleRole) -> Vec<Vec<Span>> {
    let hang = " ".repeat(lead.len());
    wrap_line(text, width.saturating_sub(lead.len()).max(1))
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let indent = if index == 0 { lead } else { hang.as_str() };
            vec![Span::new(format!("{indent}{row}"), role)]
        })
        .collect()
}

/// What the hint row under a prompt's options says. The digits are on the
/// rows themselves; this names the answer that is on no row, since `<Esc>`
/// settles the request as cancelled and exists even when every option
/// offered was an allow.
pub(crate) const KEY_HINT: &str = "press a number, <Esc> cancels";

/// The cells an option row is indented by before its own digit, so the
/// options read as a list under the question rather than as more question.
const OPTION_INDENT: usize = 2;

/// What stands where a digit would for an option past the ninth, which no
/// key reaches.
const UNREACHABLE_OPTION_MARK: char = '-';

/// The role one option row paints in: the answers a user can tell apart at
/// a glance are allow-once, allow-always and refuse, so those are the three
/// colors. An always-allow reading as an ordinary allow is how a user tells
/// the agent to stop asking by accident.
fn option_role(kind: PermissionOptionKind) -> StyleRole {
    match kind {
        PermissionOptionKind::AllowOnce => StyleRole::AiPermissionAllow,
        PermissionOptionKind::AllowAlways => StyleRole::AiPermissionAlways,
        PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways => {
            StyleRole::AiPermissionReject
        }
    }
}

/// The wire spelling for `kind`, per `docs/acp-v1-wire-capture.md`'s pinned
/// `PermissionOptionKind` strings, shown verbatim so what the panel prints
/// for a kind always matches what the wire itself called it.
fn kind_label(kind: PermissionOptionKind) -> &'static str {
    match kind {
        PermissionOptionKind::AllowOnce => "allow_once",
        PermissionOptionKind::AllowAlways => "allow_always",
        PermissionOptionKind::RejectOnce => "reject_once",
        PermissionOptionKind::RejectAlways => "reject_always",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_prompt_carries_the_locations_it_was_built_with() {
        let bare = PermissionPrompt::new(1, "call-1", None, None, Vec::new());
        assert!(bare.locations().is_empty());
        let at = AgentLocation {
            path: std::path::PathBuf::from("/w/src/a.rs"),
            line: Some(42),
        };
        let located = bare.with_locations(vec![at.clone()]);
        assert_eq!(located.locations(), [at]);
    }

    /// Wide enough that no row in these tests wraps.
    const WIDE: usize = 80;

    fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption {
            option_id: id.to_string(),
            name: id.to_string(),
            kind,
        }
    }

    #[test]
    fn the_prompt_names_the_tool_call_it_answers_for_with_no_title() {
        let prompt = PermissionPrompt::new(1, "call_1", None, None, vec![]);
        assert_eq!(prompt.request_id, 1);
        assert!(prompt.prompt.contains("call_1"));
    }

    #[test]
    fn the_prompt_prefers_the_human_readable_title_when_the_agent_sent_one() {
        let prompt = PermissionPrompt::new(
            1,
            "call_1",
            Some("Delete config.yaml".to_string()),
            None,
            vec![],
        );
        assert!(prompt.prompt.contains("Delete config.yaml"));
        assert!(!prompt.prompt.contains("call_1"));
    }

    #[test]
    fn each_digit_selects_the_option_at_that_position_in_the_agents_own_order() {
        let prompt = PermissionPrompt::new(
            1,
            "call_1",
            None,
            None,
            vec![
                option("reject-once", PermissionOptionKind::RejectOnce),
                option("allow-once", PermissionOptionKind::AllowOnce),
                option("allow-always", PermissionOptionKind::AllowAlways),
            ],
        );
        assert_eq!(prompt.option_for_key('1').unwrap().option_id, "reject-once");
        assert_eq!(prompt.option_for_key('2').unwrap().option_id, "allow-once");
        assert_eq!(
            prompt.option_for_key('3').unwrap().option_id,
            "allow-always"
        );
    }

    /// The keys the panel's other owner holds are exactly the ones this
    /// prompt must not answer: `a` used to mean allow-always here and means
    /// accept-hunk in a review, and both pend together on one agent edit.
    #[test]
    fn no_letter_and_no_digit_past_the_offered_options_answers_anything() {
        let prompt = PermissionPrompt::new(
            1,
            "call_1",
            None,
            None,
            vec![option("allow-once", PermissionOptionKind::AllowOnce)],
        );
        for key in ['a', 'A', 'y', 'n', 'x', 'q', '0', '2', '9'] {
            assert!(
                prompt.option_for_key(key).is_none(),
                "{key} must answer nothing"
            );
        }
    }

    /// The agent's own option name says what an always-answer covers, so
    /// view adds only the wire kind, with or without a tool kind on the
    /// request.
    #[test]
    fn the_always_rows_name_their_wire_kind_whatever_tool_kind_the_request_carries() {
        for tool_kind in [Some("edit".to_string()), None] {
            let prompt = PermissionPrompt::new(
                1,
                "call_1",
                None,
                tool_kind,
                vec![
                    option("Always Allow", PermissionOptionKind::AllowAlways),
                    option("Always Reject", PermissionOptionKind::RejectAlways),
                ],
            );
            let rows = prompt.render_rows(WIDE);
            assert_eq!(rows[1][0].text, "  1 Always Allow (allow_always)");
            assert_eq!(rows[2][0].text, "  2 Always Reject (reject_always)");
        }
    }

    #[test]
    fn render_rows_labels_every_option_with_its_digit_its_kind_and_its_own_role() {
        let prompt = PermissionPrompt::new(
            1,
            "call_1",
            Some("Delete config.yaml".to_string()),
            None,
            vec![
                option("Allow once", PermissionOptionKind::AllowOnce),
                option("Always Allow", PermissionOptionKind::AllowAlways),
                option("Deny", PermissionOptionKind::RejectOnce),
            ],
        );
        let rows = prompt.render_rows(WIDE);
        assert_eq!(rows.len(), 5, "the question, three options, the hint");
        assert_eq!(
            rows[0],
            vec![Span::new(
                "Permission requested for Delete config.yaml",
                StyleRole::AiPermissionAsk
            )]
        );
        assert_eq!(
            rows[1],
            vec![Span::new(
                "  1 Allow once (allow_once)",
                StyleRole::AiPermissionAllow
            )]
        );
        assert_eq!(
            rows[2],
            vec![Span::new(
                "  2 Always Allow (allow_always)",
                StyleRole::AiPermissionAlways
            )],
            "the answer with standing consequence paints as its own thing"
        );
        assert_eq!(
            rows[3],
            vec![Span::new(
                "  3 Deny (reject_once)",
                StyleRole::AiPermissionReject
            )]
        );
        assert_eq!(
            rows[4],
            vec![Span::new(KEY_HINT, StyleRole::AiPermissionAsk)]
        );
    }

    /// A row promising a key nothing answers is the defect this prompt
    /// exists to fix, one option further along.
    #[test]
    fn an_option_past_the_ninth_is_painted_without_a_digit_it_cannot_be_answered_by() {
        let options: Vec<PermissionOption> = (1..=10)
            .map(|n| option(&format!("opt-{n}"), PermissionOptionKind::AllowOnce))
            .collect();
        let prompt = PermissionPrompt::new(1, "call_1", None, None, options);
        let rows = prompt.render_rows(WIDE);
        assert_eq!(rows[9][0].text, "  9 opt-9 (allow_once)");
        assert_eq!(rows[10][0].text, "  - opt-10 (allow_once)");
        assert!(prompt.option_for_key('9').is_some());
    }

    /// The name the pinned agent adapter sends for its always-allow, at the
    /// width a pinned panel's frame leaves: the scope and the wire kind at
    /// its end both reach the screen, and the caret still stands on the
    /// first option's digit under a question that wrapped.
    #[test]
    fn a_long_option_wraps_under_its_name_and_keeps_its_wire_kind() {
        let prompt = PermissionPrompt::new(
            1,
            "call_1",
            Some("git init alpha in the project directory".to_string()),
            None,
            vec![
                option("Yes", PermissionOptionKind::AllowOnce),
                option(
                    "Yes, and don't ask again for git init * commands",
                    PermissionOptionKind::AllowAlways,
                ),
            ],
        );
        let width = 36;
        let rows: Vec<String> = prompt
            .render_rows(width)
            .iter()
            .map(|row| row.iter().map(|span| span.text.as_str()).collect())
            .collect();
        assert_eq!(
            rows,
            [
                "Permission requested for git init",
                "alpha in the project directory",
                "  1 Yes (allow_once)",
                "  2 Yes, and don't ask again for git",
                "    init * commands (allow_always)",
                "press a number, <Esc> cancels",
            ]
        );
        assert!(rows.iter().all(|row| row.chars().count() <= width));
        let (row, col) = prompt.answer_cell(width);
        assert_eq!(
            &rows[row][col..=col],
            "1",
            "the caret stands on the first digit"
        );
    }
}
