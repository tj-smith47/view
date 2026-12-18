//! A tool call's `content` items: the rows the transcript shows for them,
//! and the `"diff"` items raised as proposals for review.

use std::path::Path;

use serde_json::Value;
use view_core::native::ai_panel::display_proposed_path;
use view_core::native::diff::hunk::{
    capture_diff_slices_deadline, hunks_from_ops, split_lines, whole_file, Algorithm,
};
use view_core::native::diff::Hunk;

/// How long one proposal's diff may run before it gives up and the whole
/// file is offered as one hunk. A file rewritten end to end can take Myers
/// seconds, and a review of one hunk is still a review.
const DIFF_BUDGET: std::time::Duration = std::time::Duration::from_millis(200);

/// The hunks between `old_text` and `new_text`, or the whole file as one
/// hunk when the diff runs past [`DIFF_BUDGET`].
pub(super) fn bounded_diff(old_text: Option<&str>, new_text: &str) -> Vec<Hunk> {
    bounded_diff_within(old_text, new_text, DIFF_BUDGET)
}

/// [`bounded_diff`] with its budget given. The clock is read here, in the
/// agent session, so the pure core that builds the hunks never reads one.
pub(super) fn bounded_diff_within(
    old_text: Option<&str>,
    new_text: &str,
    budget: std::time::Duration,
) -> Vec<Hunk> {
    let old_rows = old_text.map(split_lines).unwrap_or_default();
    let new_rows = split_lines(new_text);
    let deadline = std::time::Instant::now() + budget;
    let ops = capture_diff_slices_deadline(Algorithm::Myers, &old_rows, &new_rows, Some(deadline));
    if std::time::Instant::now() >= deadline {
        return whole_file(old_text, new_text);
    }
    hunks_from_ops(&ops, &old_rows, &new_rows)
}

/// A tool call's whole `content` array, decoded once: the transcript rows
/// and the proposals raised for review.
pub(super) struct ToolCallContent {
    /// A `"diff"` item as its [`diff_preview_of`], with its path written as
    /// [`display_proposed_path`] writes it, and every other item as the
    /// one row [`tool_call_content_item`] decodes. Empty (not dropped) when
    /// the update carries no `content` array at all.
    pub(super) rows: Vec<String>,
    /// Every decodable `"diff"` item, in wire order. An item missing a
    /// required field, or naming a path the wire's own absolute-path
    /// contract rules out (see [`usable_path`]), is skipped: a proposal is
    /// something the user writes into a buffer, and there is no partial
    /// version of it that is safe to offer.
    pub(super) proposals: Vec<DiffProposal>,
}

/// Decodes `update`'s `content` array against the session directory `cwd`.
/// Each diff item's path is resolved once, for its row and its proposal
/// alike, and its hunks are computed once, for the row's counts and the
/// review alike. A diff item whose fingerprint is in `known` reuses the
/// hunks held there, so an update restating an unchanged diff runs no
/// second diff.
pub(super) fn tool_call_content(
    update: &Value,
    cwd: &Path,
    home: Option<&Path>,
    known: &[(u64, Vec<Hunk>)],
) -> ToolCallContent {
    let mut decoded = ToolCallContent {
        rows: Vec::new(),
        proposals: Vec::new(),
    };
    let Some(items) = update.get("content").and_then(Value::as_array) else {
        return decoded;
    };
    for item in items {
        match diff_item(item) {
            Some((path, old_text, new_text)) => {
                let (named, outside) = proposed_path(path, cwd);
                let shown = display_proposed_path(&named, outside, cwd, home);
                let fingerprint = fingerprint(&named, old_text, new_text);
                let hunks = known
                    .iter()
                    .find(|(seen, _)| *seen == fingerprint)
                    .map_or_else(
                        || bounded_diff(old_text, new_text),
                        |(_, hunks)| hunks.clone(),
                    );
                decoded
                    .rows
                    .extend(diff_preview_of(&shown, old_text, &hunks));
                if usable_path(path, cwd) {
                    decoded.proposals.push(DiffProposal {
                        resolved: resolved_path(Path::new(path), cwd),
                        path: named,
                        outside,
                        fingerprint,
                        hunks,
                    });
                }
            }
            None => decoded.rows.push(tool_call_content_item(item)),
        }
    }
    decoded
}

/// [`diff_preview_of`] the hunks [`bounded_diff`] computes.
#[cfg(test)]
pub(super) fn diff_preview(path: &str, old_text: Option<&str>, new_text: &str) -> Vec<String> {
    diff_preview_of(path, old_text, &bounded_diff(old_text, new_text))
}

/// The rows a proposed diff shows in the transcript: `path +N -M`, then at
/// most [`DIFF_PREVIEW_ROWS`] removed and added lines, hunk by hunk, then
/// how many lines were left out.
///
/// `hunks` are the ones the review opens with, so the counts here are the
/// counts the review decides on.
pub(super) fn diff_preview_of(path: &str, old_text: Option<&str>, hunks: &[Hunk]) -> Vec<String> {
    let old_lines = old_text.map(split_lines).unwrap_or_default();
    let mut body = Vec::new();
    let (mut added, mut removed) = (0_usize, 0_usize);
    for hunk in hunks {
        let (start, end) = hunk.old_range;
        let gone = old_lines
            .get(start as usize..end as usize)
            .unwrap_or_default();
        removed += gone.len();
        added += hunk.new_lines.len();
        body.extend(gone.iter().map(|line| format!("-{line}")));
        body.extend(hunk.new_lines.iter().map(|line| format!("+{line}")));
    }
    let mut rows = vec![format!("{path} +{added} -{removed}")];
    let more = body.len().saturating_sub(DIFF_PREVIEW_ROWS);
    rows.extend(body.into_iter().take(DIFF_PREVIEW_ROWS));
    if more > 0 {
        rows.push(format!("... {more} more lines"));
    }
    rows
}

/// The most changed lines one diff shows in the transcript. The review in
/// the file holds all of them.
pub(super) const DIFF_PREVIEW_ROWS: usize = 8;

/// The `path`, `oldText` and `newText` of a `"diff"` item, read the way
/// a proposal reads them, with any path the wire sent.
pub(super) fn diff_item(item: &Value) -> Option<(&str, Option<&str>, &str)> {
    if item.get("type").and_then(Value::as_str) != Some("diff") {
        return None;
    }
    Some((
        item.get("path").and_then(Value::as_str)?,
        item.get("oldText").and_then(Value::as_str),
        item.get("newText").and_then(Value::as_str)?,
    ))
}

/// One `ToolCallContent` item, decoded per `docs/acp-v1-wire-capture.md`'s
/// `Content`/`Terminal` pin. A `"content"`-typed item wrapping a `"text"`
/// `ContentBlock` becomes its own text; every other `ContentBlock` kind
/// (`image`/`audio`/`resource_link`/`resource`), `ToolCallContent`'s
/// `"terminal"` variant, and a `"diff"` item missing a field
/// [`diff_item`] needs become the labeled placeholder `"[<kind> content]"`.
/// A client that saw content arrive and showed nothing for it looks like
/// the call produced no output.
/// Never guesses at unpinned field names for the placeholder kinds: it only
/// ever reads the `type` discriminant already pinned for each of them.
pub(super) fn tool_call_content_item(item: &Value) -> String {
    let Some(kind) = item.get("type").and_then(Value::as_str) else {
        return "[content]".to_string();
    };
    if kind != "content" {
        return format!("[{kind} content]");
    }
    let block = item.get("content");
    let block_kind = block.and_then(|c| c.get("type")).and_then(Value::as_str);
    if block_kind == Some("text") {
        if let Some(text) = block.and_then(|c| c.get("text")).and_then(Value::as_str) {
            return text.to_string();
        }
    }
    format!("[{} content]", block_kind.unwrap_or("content"))
}

/// One `ToolCallContent` `"diff"` item, decoded per
/// `docs/acp-v1-wire-capture.md`'s pinned shape: `path` and `newText` are
/// required, `oldText` is nullable and absent for a file that does not
/// exist yet.
pub(super) struct DiffProposal {
    pub(super) path: std::path::PathBuf,
    /// Where `path` lands, as [`resolved_path`] resolves it.
    pub(super) resolved: std::path::PathBuf,
    /// Whether `path` resolves outside the session directory, in which
    /// case `path` is the resolved absolute path.
    pub(super) outside: bool,
    /// The item's [`fingerprint`].
    pub(super) fingerprint: u64,
    /// The hunks the review decides, computed once from the two texts.
    pub(super) hunks: Vec<Hunk>,
}

/// A proposal's `path` as the review names it, and whether it resolves
/// outside `root`. Resolved as `fs/*` requests are, a relative path against
/// `root`, so a `..` or a symlink out of the project is named by the
/// absolute path it reaches, without the verbatim prefix Windows resolves a
/// path with. A path the filesystem cannot resolve, such as one through a
/// dangling symlink or an unreadable directory, is named as written and
/// counted outside, since where it lands cannot be read.
pub(super) fn proposed_path(path: &str, root: &Path) -> (std::path::PathBuf, bool) {
    let given = std::path::PathBuf::from(path);
    match crate::trust::resolve_against(root, &root.join(&given)) {
        Ok((_, false)) => (given, false),
        Ok((resolved, true)) => (view_core::path::without_verbatim_prefix(resolved), true),
        Err(_) => (given, true),
    }
}

/// The absolute path `path` reaches from `root`, symlinks followed, which
/// two spellings of one file share. A path the filesystem cannot resolve
/// is joined to `root` as written.
pub(super) fn resolved_path(path: &Path, root: &Path) -> std::path::PathBuf {
    let joined = root.join(path);
    crate::trust::resolve_against(root, &joined).map_or(joined, |(resolved, _)| {
        view_core::path::without_verbatim_prefix(resolved)
    })
}

/// Whether a proposal's `path` is one the wire actually promised.
/// `docs/acp-v1-wire-capture.md`'s `Diff` schema documents `path` as "The
/// absolute file path being modified," and the spellings refused here are
/// the ones that resolve to a buffer nobody meant:
///
/// - not absolute -- resolved against nvim's cwd, which the user moves with
///   `:cd` and view's own process never observes
///   (`docs/hidden-buffer-wire-capture.md` case 19). A blank path is
///   refused by this same test (nothing blank is absolute) and is the worst
///   of the class: nvim resolves an empty name onto its own `[No Name]`
///   scratch buffer, which a review would attach to and write its hunks
///   into (case 17);
/// - ending in `/` or `\` -- a directory's spelling, which nvim binds to a
///   *second* buffer over the same file (case 18). Both characters count on
///   every platform: the engine and its Lua both refuse the pair
///   unconditionally, and this string crossed a process boundary from an
///   agent whose host need not be view's (case 21);
/// - on Windows, a share other than the one the session's root is on, or a
///   device, which nvim would reach over the network or open as a device
///   the moment the review loads its buffer (see
///   [`view_core::path::is_on_root_volume`]).
///
/// Refused here, at the boundary the agent's text crosses, rather than
/// normalized into something plausible: a proposal names a file the user is
/// about to accept edits into, and guessing which file an off-contract
/// spelling meant is exactly the guess that must not be made.
///
/// Deliberately not [`crate::trust::path_is_contained`], which every `fs/*`
/// request must pass: a proposal edits nothing on its own. It opens a review
/// naming the file on screen, and no byte reaches any buffer until the user
/// accepts a hunk, so containment is enforced by a person reading the path
/// rather than by the workspace root. An `fs/*` call has no such reader --
/// it is the agent acting directly -- which is why that path takes the
/// stricter test and this one does not.
pub(super) fn usable_path(path: &str, root: &Path) -> bool {
    !path.ends_with(['/', '\\']) && view_core::path::is_on_root_volume(Path::new(path), root)
}

/// Identifies a proposal by content rather than by the whole text it
/// carries: a tool call restating an unchanged diff must not open a second
/// review, and remembering the file bodies to compare them would hold a
/// copy of every proposed file for the life of the session.
pub(super) fn fingerprint(path: &Path, old_text: Option<&str>, new_text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    old_text.hash(&mut hasher);
    new_text.hash(&mut hasher);
    hasher.finish()
}
