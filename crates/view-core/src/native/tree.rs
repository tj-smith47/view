//! Pure state for the file tree sidebar overlay: the flattened entry list,
//! which directories are expanded, the cursor row, and the git decorations
//! overlaid on top. No filesystem or git access lives here --
//! `view-native`'s plain, synchronous `tree::fs::scan`/`tree::git::status`
//! functions do that work off the paint loop, in a thread the `view` bin
//! crate's executor owns; this module only tracks what was asked for and
//! what the last answer was.
//!
//! # Two independent generations
//!
//! A filesystem scan and a git-status refresh are timed independently (a
//! scan runs once when the tree opens or its root changes; a git refresh
//! runs on every bridge write/focus callback while the tree stays open), so
//! [`TreeState`] keeps two separate monotonic counters rather than one
//! shared one. Sharing would let a git refresh in flight when the tree
//! reopens land on the wrong generation and be wrongly accepted over (or
//! wrongly dropped in favor of) a scan it has nothing to do with. Both
//! counters draw from the same process-wide monotonic source
//! [`crate::native::picker::PickerState`] already established, for the same
//! collision hazard a per-instance counter would reopen.

use std::cmp::Ordering as Order;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::devicons::{self, Devicon};
use super::views::{GitIcons, GitMark, TreeRow, TreeView};
use crate::model::DecodedImage;

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// One filesystem entry from an `ignore`-walked scan: a path relative to the
/// tree's root, whether it is a directory, and its nesting depth (zero at
/// the root's direct children).
///
/// `view_native::tree::fs::scan` sorts its output depth-first, so a
/// directory's entry is always immediately followed by every one of its
/// descendants before the next sibling appears -- the exact invariant
/// `TreeState::visible_indices` depends on to fold an ancestor's collapsed
/// state into every descendant in one linear pass rather than an
/// ancestor-chain walk per row.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    pub depth: u16,
    /// Where a symbolic link points, as the row shows it.
    pub link: Option<String>,
    /// A file's icon, looked up once here so a frame never repeats the
    /// lookup.
    pub icon: Option<Devicon>,
    /// Whether the scan listed a folder's contents, so a folder with
    /// nothing beneath it is known to be empty.
    pub entered: bool,
}

impl TreeEntry {
    /// One entry `view_native::tree::fs::scan` found at `path` (relative to
    /// the tree's root), `depth` levels beneath it. A plain constructor
    /// rather than a struct literal: `#[non_exhaustive]` closes literal
    /// construction to this crate, and `view-native`'s scan is the one
    /// caller outside it that ever builds one.
    #[must_use]
    pub fn new(path: PathBuf, is_dir: bool, depth: u16) -> Self {
        let icon = (!is_dir).then(|| {
            path.file_name().map_or(devicons::DEFAULT_FILE, |name| {
                devicons::file_icon(&name.to_string_lossy())
            })
        });
        Self {
            path,
            is_dir,
            depth,
            link: None,
            icon,
            entered: is_dir,
        }
    }

    /// The same entry as a symbolic link pointing at `target`.
    #[must_use]
    pub fn with_link(self, target: impl Into<String>) -> Self {
        Self {
            link: Some(target.into()),
            entered: false,
            ..self
        }
    }

    /// The same entry as a folder whose contents the scan did not list.
    #[must_use]
    pub fn unentered(self) -> Self {
        Self {
            entered: false,
            ..self
        }
    }
}

/// The most paths a far host's listing carries.
pub const FAR_LISTING_CAP: usize = 20_000;

/// The line under a far listing [`FAR_LISTING_CAP`] cut short.
pub const FAR_LISTING_CUT: &str = "… listing stopped at 20000 entries";

/// The line a far tree or picker shows for a root that does not exist on
/// `host`, naming the host and the path. The words come first, since a
/// tree at its default width cuts the line inside the path.
#[must_use]
pub fn far_missing_line(host: &str, root: &str) -> String {
    format!("Not found: {host}:{root}")
}

/// The tree's entries for a flat list of `(path, is_dir)` pairs relative to
/// its root, in the order [`tree_order`] gives, and whether `cap` cut the
/// listing short. A folder holding a listed path is listed whether or not
/// the pairs name it, so a listing of files alone still nests. A path that
/// is empty, or holds anything but plain names (`..`, `.`, a root, a drive),
/// is left out.
#[must_use]
pub fn entries_from_paths(paths: Vec<(PathBuf, bool)>, cap: usize) -> (Vec<TreeEntry>, bool) {
    // the pairs come from another host, and a row joins its path onto the
    // root to open it, so a path that is empty or climbs, roots or prefixes
    // itself names no place inside the root
    let paths: Vec<_> = paths
        .into_iter()
        .filter(|(path, _)| {
            !path.as_os_str().is_empty()
                && path
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
        })
        .collect();
    let mut dirs = HashSet::new();
    for (path, is_dir) in &paths {
        if *is_dir {
            dirs.insert(path.clone());
        }
        for parent in path.ancestors().skip(1) {
            if !parent.as_os_str().is_empty() {
                dirs.insert(parent.to_path_buf());
            }
        }
    }
    let files: HashSet<PathBuf> = paths
        .into_iter()
        .filter(|(path, is_dir)| !is_dir && !dirs.contains(path))
        .map(|(path, _)| path)
        .collect();
    let mut entries: Vec<TreeEntry> = dirs
        .into_iter()
        .map(|path| (path, true))
        .chain(files.into_iter().map(|path| (path, false)))
        .map(|(path, is_dir)| {
            let depth =
                u16::try_from(path.components().count().saturating_sub(1)).unwrap_or(u16::MAX);
            TreeEntry::new(path, is_dir, depth)
        })
        .collect();
    entries.sort_by(tree_order);
    let truncated = entries.len() > cap;
    entries.truncate(cap);
    (entries, truncated)
}

/// The order of the depth-first listing, compared one path component at a
/// time: a directory sorts ahead of everything beneath it, and each
/// sibling group puts folders before files, each ordered by name without
/// regard to case and then by its bytes. Every component but the last is a
/// folder.
#[must_use]
pub fn tree_order(a: &TreeEntry, b: &TreeEntry) -> Order {
    let mut left = a.path.components();
    let mut right = b.path.components();
    loop {
        let (x, y) = match (left.next(), right.next()) {
            (None, None) => return Order::Equal,
            (None, Some(_)) => return Order::Less,
            (Some(_), None) => return Order::Greater,
            (Some(x), Some(y)) => (x, y),
        };
        if x == y {
            continue;
        }
        let x_file = left.as_path().as_os_str().is_empty() && !a.is_dir;
        let y_file = right.as_path().as_os_str().is_empty() && !b.is_dir;
        return x_file
            .cmp(&y_file)
            .then_with(|| {
                let (x, y) = (
                    x.as_os_str().to_string_lossy(),
                    y.as_os_str().to_string_lossy(),
                );
                x.chars()
                    .flat_map(char::to_lowercase)
                    .cmp(y.chars().flat_map(char::to_lowercase))
            })
            .then_with(|| x.as_os_str().cmp(y.as_os_str()));
    }
}

/// One `git status --porcelain=v2` row, already collapsed to a path
/// relative to the tree's root and the single decoration it maps to -- see
/// [`crate::native::porcelain`]'s doc for exactly how a two-character `XY`
/// code collapses to one [`GitMark`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitEntry {
    pub path: PathBuf,
    pub mark: GitMark,
    /// Every git state the entry is in, which a row draws as glyphs.
    pub icons: GitIcons,
}

impl GitEntry {
    /// One row [`crate::native::porcelain`] collapsed from a
    /// `git status --porcelain=v2` line. See [`TreeEntry::new`] for why
    /// this constructor exists rather than a struct literal.
    #[must_use]
    pub fn new(path: PathBuf, mark: GitMark) -> Self {
        Self {
            path,
            mark,
            icons: GitIcons::default(),
        }
    }

    /// The same entry in the git states `icons`.
    #[must_use]
    pub fn with_icons(self, icons: GitIcons) -> Self {
        Self { icons, ..self }
    }
}

/// The file tree sidebar's state: the root it was opened on, the last scan
/// and git reply accepted for it, which directories are expanded, and the
/// cursor row.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeState {
    root: PathBuf,
    entries: Vec<TreeEntry>,
    expanded: HashSet<PathBuf>,
    selected: usize,
    generation: u64,
    git_generation: u64,
    /// Each path's own mark, and the git states found at it or anywhere
    /// beneath it, folded once per git reply so a frame reads one entry
    /// per row.
    git_status: HashMap<PathBuf, (Option<GitMark>, GitIcons)>,
    /// Whether a `git_generation` scan has been issued and not yet replied
    /// to. Every bridge write/focus callback while a tree is open asks for
    /// a refresh, so a slow `git status` on a large repo can still be
    /// running when the next callback fires; without this, each callback
    /// would spawn its own concurrent process for a reply the tree can
    /// only ever act on once anyway.
    git_refresh_in_flight: bool,
    /// Set when a refresh is requested while one is already in flight, so
    /// its reply re-arms exactly one more scan instead of the request being
    /// silently dropped. A single flag rather than a counter: repeated
    /// callbacks that arrive before the in-flight one answers all want the
    /// same thing, a status current as of "now", so collapsing them to one
    /// pending refresh loses nothing a second or third flag would have
    /// bought.
    git_refresh_pending: bool,
    /// The picture previewed beside the selection after it rested there.
    hover: Option<Arc<DecodedImage>>,
    /// The selection's latest rest, echoed by the timer and the decode a
    /// preview waits on so an answer for a row since left is dropped.
    hover_generation: u64,
    /// Set on a tree whose paths name files on the host the engine runs on.
    far: Option<FarRoot>,
    /// Whether the last key was the first `g` of a `gg`.
    pending_g: bool,
}

/// Where a far tree's paths live, whether its listing stopped at
/// [`FAR_LISTING_CAP`], and whether its root was found missing.
#[derive(Debug, Clone, PartialEq)]
struct FarRoot {
    host: String,
    root: String,
    truncated: bool,
    missing: bool,
}

impl TreeState {
    /// A tree opened on `root`, with a scan generation already allocated --
    /// the caller issues `Effect::TreeScan` for [`TreeState::generation`]
    /// immediately after constructing this, the same "state exists before
    /// its first reply lands" shape
    /// [`crate::native::picker::PickerState::open`] uses.
    #[must_use]
    pub fn open(root: PathBuf) -> Self {
        Self {
            root,
            entries: Vec::new(),
            expanded: HashSet::new(),
            selected: 0,
            generation: next_generation(),
            git_generation: 0,
            git_status: HashMap::new(),
            git_refresh_in_flight: false,
            git_refresh_pending: false,
            hover: None,
            hover_generation: next_generation(),
            far: None,
            pending_g: false,
        }
    }

    /// A tree listing `root` on `host`, the far end of a remote session.
    /// An empty `root` names the path the far editor's session was started
    /// on, else the folder the far editor started in, and the
    /// first listing's answer names the folder it resolved to.
    #[must_use]
    pub fn open_far(host: impl Into<String>, root: impl Into<String>) -> Self {
        let root = root.into();
        Self {
            far: Some(FarRoot {
                host: host.into(),
                root: root.clone(),
                truncated: false,
                missing: false,
            }),
            ..Self::open(PathBuf::from(root))
        }
    }

    /// The far tree's root as the engine names it, or `None` for a tree of
    /// this machine's files.
    #[must_use]
    pub fn far_root(&self) -> Option<&str> {
        self.far.as_ref().map(|far| far.root.as_str())
    }

    /// The root this tree was opened on.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The generation the tree's most recent (or in-flight) filesystem scan
    /// was issued under.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The generation the tree's most recent (or in-flight) git-status
    /// refresh was issued under, or `0` before any refresh has ever been
    /// requested.
    #[must_use]
    pub fn git_generation(&self) -> u64 {
        self.git_generation
    }

    /// Allocates and records a fresh scan generation, for a caller about to
    /// issue a new `Effect::TreeScan` (the tree's root changed, or a rename
    /// reply requires a rescan since `nvim_buf_set_name` does not itself
    /// trigger the bridge's ordinary file-change autocmds).
    #[must_use]
    pub fn request_rescan(&mut self) -> u64 {
        self.generation = next_generation();
        self.generation
    }

    /// Allocates and records a fresh git generation, for a caller about to
    /// issue a new `Effect::TreeGitScan` -- unless a refresh is already in
    /// flight, in which case this request is coalesced into it: the flight
    /// is marked pending and `None` is returned, so the caller issues no
    /// second scan process. [`TreeState::apply_git`] re-arms a pending
    /// request once the in-flight one answers, so nothing asked for while a
    /// scan was running is ever silently dropped -- only deduplicated.
    #[must_use]
    pub fn request_git_refresh(&mut self) -> Option<u64> {
        if self.git_refresh_in_flight {
            self.git_refresh_pending = true;
            return None;
        }
        self.git_refresh_in_flight = true;
        self.git_generation = next_generation();
        Some(self.git_generation)
    }

    /// Accepts a filesystem scan reply for `generation`, replacing the
    /// entry list. A reply for any other generation is stale and dropped --
    /// the tree was rescanned or closed and reopened before this one
    /// finished. A picture preview closes when the selection's row now
    /// holds another path.
    pub fn apply_scan(&mut self, generation: u64, entries: Vec<TreeEntry>) {
        if generation != self.generation {
            return;
        }
        let before = self.selected_path();
        self.entries = entries;
        let visible = self.visible_indices().len();
        if self.selected >= visible {
            self.selected = visible.saturating_sub(1);
        }
        if self.selected_path() != before {
            self.close_hover();
        }
    }

    /// Writes a far tree's `host:root` into `out`, the host alone while
    /// the root is empty and the far editor has not yet answered with the
    /// folder it names, and nothing for a tree of this machine's files.
    pub fn write_far_title(&self, out: &mut String) {
        if let Some(far) = &self.far {
            out.push_str(&far.host);
            if !far.root.is_empty() {
                out.push(':');
                out.push_str(&far.root);
            }
        }
    }

    /// Forgets a git refresh still owed an answer, for an engine replaced
    /// before giving it: the answer will never come.
    pub fn forget_git_refresh(&mut self) {
        self.git_refresh_in_flight = false;
        self.git_refresh_pending = false;
    }

    /// Accepts a far host's listing for `generation`, on
    /// [`TreeState::apply_scan`]'s terms, and takes `root` as the folder
    /// the far paths are relative to. A tree of this machine's files takes
    /// no far listing.
    pub fn apply_far_listing(
        &mut self,
        generation: u64,
        root: String,
        entries: Vec<TreeEntry>,
        truncated: bool,
    ) {
        if generation != self.generation {
            return;
        }
        let Some(far) = &mut self.far else {
            return;
        };
        far.truncated = truncated;
        far.missing = false;
        self.root = PathBuf::from(&root);
        far.root = root;
        self.apply_scan(generation, entries);
    }

    /// Accepts a far host's answer for `generation` that `root` does not
    /// exist there: the tree lists nothing and says so under its rows. A
    /// stale answer, or a tree of this machine's files, is left as it is.
    pub fn apply_far_missing(&mut self, generation: u64, root: String) {
        if generation != self.generation {
            return;
        }
        let Some(far) = &mut self.far else {
            return;
        };
        far.truncated = false;
        far.missing = true;
        self.root = PathBuf::from(&root);
        far.root = root;
        self.apply_scan(generation, Vec::new());
    }

    /// Decorations only; an empty status (no git) is a valid state, not
    /// an error -- the tree renders undecorated. Returns `true` when a
    /// refresh was requested while this one was in flight and coalesced
    /// into it (see [`TreeState::request_git_refresh`]): the caller must
    /// issue one more `Effect::TreeGitScan` via a fresh
    /// `request_git_refresh` call to answer it, since the flag alone
    /// carries no generation or root to build that effect from.
    #[must_use]
    pub fn apply_git(&mut self, generation: u64, status: Vec<GitEntry>) -> bool {
        if generation != self.git_generation {
            return false;
        }
        let mut folded: HashMap<PathBuf, (Option<GitMark>, GitIcons)> = HashMap::new();
        for entry in status {
            for ancestor in entry.path.ancestors().skip(1) {
                if ancestor.as_os_str().is_empty() {
                    break;
                }
                let slot = folded.entry(ancestor.to_path_buf()).or_default();
                slot.1 = slot.1.union(entry.icons);
            }
            let slot = folded.entry(entry.path).or_default();
            slot.0 = Some(entry.mark);
            slot.1 = slot.1.union(entry.icons);
        }
        self.git_status = folded;
        self.git_refresh_in_flight = false;
        std::mem::take(&mut self.git_refresh_pending)
    }

    /// Toggles the directory at visible row `index` between expanded and
    /// collapsed. A leaf row, or an index past the last visible row, is
    /// left untouched -- there is nothing there to toggle.
    pub fn toggle_expand(&mut self, index: usize) {
        let visible = self.visible_indices();
        let Some(&entry_index) = visible.get(index) else {
            return;
        };
        let entry = &self.entries[entry_index];
        if !entry.is_dir {
            return;
        }
        let path = entry.path.clone();
        if !self.expanded.remove(&path) {
            self.expanded.insert(path);
        }
    }

    /// Moves the cursor row by `delta` visible rows, clamped to the
    /// currently visible range, and answers whether the row changed.
    pub fn move_selection(&mut self, delta: isize) -> bool {
        let len = self.visible_indices().len();
        if len == 0 {
            self.selected = 0;
            return false;
        }
        let current = self.selected.min(len - 1) as isize;
        let next = current.saturating_add(delta).clamp(0, len as isize - 1) as usize;
        if next == self.selected {
            return false;
        }
        self.selected = next;
        self.close_hover();
        true
    }

    /// Arms the `g` prefix, so the next `g` is a `gg`.
    pub fn arm_g(&mut self) {
        self.pending_g = true;
    }

    /// Whether a `g` was pending, clearing it either way.
    pub fn take_g(&mut self) -> bool {
        std::mem::take(&mut self.pending_g)
    }

    /// The selection's latest rest, which a picture preview answers to.
    #[must_use]
    pub fn hover_generation(&self) -> u64 {
        self.hover_generation
    }

    /// The picture previewed beside the selection, if one is shown.
    #[must_use]
    pub fn hover(&self) -> Option<&Arc<DecodedImage>> {
        self.hover.as_ref()
    }

    /// Shows `image` beside the selection when `generation` is still its
    /// rest, and answers whether it was taken.
    pub fn show_hover(&mut self, generation: u64, image: Arc<DecodedImage>) -> bool {
        let current = generation == self.hover_generation;
        if current {
            self.hover = Some(image);
        }
        current
    }

    /// Closes the picture preview, and drops any answer still owed to it.
    pub fn close_hover(&mut self) {
        self.hover = None;
        self.hover_generation = next_generation();
    }

    /// The entry under the cursor, or `None` for an empty tree.
    #[must_use]
    pub fn selected_entry(&self) -> Option<&TreeEntry> {
        let visible = self.visible_indices();
        let &i = visible.get(self.selected)?;
        self.entries.get(i)
    }

    /// The entry under the cursor's absolute path, or `None` for an empty
    /// tree.
    #[must_use]
    pub fn selected_path(&self) -> Option<PathBuf> {
        let entry = self.selected_entry()?;
        Some(match &self.far {
            // the far host's separator, whatever this machine joins with
            Some(far) => PathBuf::from(format!(
                "{}/{}",
                far.root.trim_end_matches('/'),
                entry.path.to_string_lossy()
            )),
            None => self.root.join(&entry.path),
        })
    }

    /// The indices into `entries` currently visible: every entry whose full
    /// ancestor chain is expanded.
    ///
    /// A single linear pass rather than a per-entry ancestor walk, relying
    /// on `entries` being depth-first ordered (see [`TreeEntry`]'s doc): a
    /// `hidden_below` depth threshold folds an ancestor's collapsed state
    /// into every descendant beneath it in O(n) rather than O(n * depth).
    /// That matters here specifically because this runs on every
    /// [`TreeState::view`] call, and `view` runs on every frame the tree
    /// overlay is on screen.
    fn visible_indices(&self) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.entries.len());
        let mut hidden_below: Option<u16> = None;
        for (i, entry) in self.entries.iter().enumerate() {
            if let Some(threshold) = hidden_below {
                if entry.depth > threshold {
                    continue;
                }
                hidden_below = None;
            }
            out.push(i);
            if entry.is_dir && !self.expanded.contains(&entry.path) {
                hidden_below = Some(entry.depth);
            }
        }
        out
    }

    /// The line a far tree keeps under its rows: its root is missing, or
    /// its listing was cut.
    fn footer(&self) -> Option<std::borrow::Cow<'static, str>> {
        let far = self.far.as_ref()?;
        if far.missing {
            Some(far_missing_line(&far.host, &far.root).into())
        } else if far.truncated {
            Some(FAR_LISTING_CUT.into())
        } else {
            None
        }
    }

    /// The rows [`Self::view`]'s footer takes under the listing, one or
    /// none, which a page leaves out of the rows the tree shows.
    #[must_use]
    pub fn footer_rows(&self) -> u16 {
        u16::from(self.footer().is_some())
    }

    /// The tree's current paint frame: the visible rows, top to bottom,
    /// each carrying whatever git decoration the last accepted status reply
    /// mapped to its path.
    #[must_use]
    pub fn view(&self) -> TreeView {
        let visible = self.visible_indices();
        let rows: Vec<TreeRow> = visible
            .iter()
            .map(|&i| {
                let entry = &self.entries[i];
                let (mark, git) = self
                    .git_status
                    .get(&entry.path)
                    .copied()
                    .unwrap_or_default();
                let label = entry
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| entry.path.to_string_lossy().into_owned());
                let mut row = if entry.is_dir {
                    // depth-first order puts a folder's first child right
                    // after it, so a folder is empty when the next entry
                    // does not sit deeper
                    let empty = entry.entered
                        && self
                            .entries
                            .get(i + 1)
                            .is_none_or(|next| next.depth <= entry.depth);
                    TreeRow::dir(entry.depth, label, self.expanded.contains(&entry.path))
                        .with_empty(empty)
                } else {
                    TreeRow::leaf(entry.depth, label)
                };
                if let Some(icon) = entry.icon {
                    row = row.with_icon(icon);
                }
                if let Some(link) = &entry.link {
                    row = row.with_link(link.clone());
                }
                row.with_status(mark).with_git(git)
            })
            .collect();
        let title = match &self.far {
            Some(_) => {
                let mut title = String::new();
                self.write_far_title(&mut title);
                title
            }
            None => title(&self.root),
        };
        let mut view = TreeView::new(title).with_rows(rows);
        if let Some(footer) = self.footer() {
            view = view.with_footer(footer);
        }
        if !visible.is_empty() {
            view = view.with_selected(self.selected.min(visible.len() - 1));
        }
        view
    }
}

/// The tree's title: the root's last path component, or the root's full
/// display form when it has none (e.g. `/`).
fn title(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn entry(path: &str, is_dir: bool, depth: u16) -> TreeEntry {
        TreeEntry::new(PathBuf::from(path), is_dir, depth)
    }

    fn sample_entries() -> Vec<TreeEntry> {
        vec![
            entry("src", true, 0),
            entry("src/main.rs", false, 1),
            entry("src/lib.rs", false, 1),
            entry("target", true, 0),
            entry("target/debug", true, 1),
            entry("Cargo.toml", false, 0),
        ]
    }

    fn listed(entries: &[TreeEntry]) -> Vec<(String, bool, u16)> {
        entries
            .iter()
            .map(|e| {
                let parts: Vec<_> = e.path.iter().map(|p| p.to_string_lossy()).collect();
                (parts.join("/"), e.is_dir, e.depth)
            })
            .collect()
    }

    #[test]
    fn the_cut_off_line_names_the_cap() {
        assert_eq!(
            FAR_LISTING_CUT,
            format!("… listing stopped at {FAR_LISTING_CAP} entries")
        );
    }

    #[test]
    fn entries_from_paths_orders_as_the_local_scan() {
        // the fixture `view_native::tree::fs`'s order test scans, given in
        // no order and with `b_dir` left for the file beneath it to imply
        let paths = [
            "B.txt",
            "b_dir/z_sub",
            "a.txt",
            "b_dir/y.rs",
            "A_dir",
            "C.txt",
        ]
        .into_iter()
        .map(|p| (PathBuf::from(p), p.ends_with("dir") || p.ends_with("sub")))
        .collect();
        let (entries, truncated) = entries_from_paths(paths, 100);
        assert!(!truncated);
        let s = |p: &str, d: bool, n: u16| (p.to_owned(), d, n);
        assert_eq!(
            listed(&entries),
            [
                s("A_dir", true, 0),
                s("b_dir", true, 0),
                s("b_dir/z_sub", true, 1),
                s("b_dir/y.rs", false, 1),
                s("a.txt", false, 0),
                s("B.txt", false, 0),
                s("C.txt", false, 0),
            ]
        );
    }

    #[test]
    fn entries_from_paths_derives_each_folder_once() {
        let paths = vec![
            (PathBuf::from("a/b/c.rs"), false),
            (PathBuf::from("a/b/d.rs"), false),
            (PathBuf::from("a/b"), true),
        ];
        let (entries, _) = entries_from_paths(paths, 100);
        let s = |p: &str, d: bool, n: u16| (p.to_owned(), d, n);
        assert_eq!(
            listed(&entries),
            [
                s("a", true, 0),
                s("a/b", true, 1),
                s("a/b/c.rs", false, 2),
                s("a/b/d.rs", false, 2),
            ]
        );
        assert!(entries[0].entered, "a derived folder lists what is in it");
        assert!(entries[2].icon.is_some(), "a file carries its icon");
    }

    #[test]
    fn entries_from_paths_drops_a_path_that_leaves_or_names_no_place_in_the_root() {
        let paths = ["../up", "/abs/f", "", "a/../b", "./c", "ok/f"]
            .into_iter()
            .map(|p| (PathBuf::from(p), false))
            .chain([(PathBuf::new(), true)])
            .collect();
        let (entries, truncated) = entries_from_paths(paths, 100);
        assert!(!truncated);
        let s = |p: &str, d: bool, n: u16| (p.to_owned(), d, n);
        assert_eq!(listed(&entries), [s("ok", true, 0), s("ok/f", false, 1)]);
    }

    #[test]
    fn entries_from_paths_timing_for_a_capped_listing() {
        let paths: Vec<_> = (0..FAR_LISTING_CAP)
            .map(|i| {
                (
                    PathBuf::from(format!("d{}/s{}/f{i}.rs", i % 50, i % 7)),
                    false,
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let (entries, _) = entries_from_paths(paths, FAR_LISTING_CAP);
        let took = started.elapsed();
        eprintln!("entries_from_paths: {} paths in {took:?}", FAR_LISTING_CAP);
        assert_eq!(entries.len(), FAR_LISTING_CAP);
    }

    #[test]
    fn entries_from_paths_stops_at_the_cap_and_says_so() {
        let paths = (0..5)
            .map(|i| (PathBuf::from(format!("d/f{i}")), false))
            .collect();
        let (entries, truncated) = entries_from_paths(paths, 3);
        assert!(truncated);
        let s = |p: &str, d: bool, n: u16| (p.to_owned(), d, n);
        assert_eq!(
            listed(&entries),
            [s("d", true, 0), s("d/f0", false, 1), s("d/f1", false, 1)]
        );
        let (whole, truncated) = entries_from_paths(vec![(PathBuf::from("x"), false)], 1);
        assert!(!truncated, "a listing the cap holds exactly is whole");
        assert_eq!(whole.len(), 1);
    }

    #[test]
    fn a_stale_generation_scan_reply_is_dropped() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let current = tree.generation();
        tree.apply_scan(current + 1, sample_entries());
        assert!(
            tree.view().rows.is_empty(),
            "a reply for a generation that was never issued must not land"
        );
        tree.apply_scan(current, sample_entries());
        assert_eq!(
            tree.view().rows.len(),
            3,
            "a matching generation lands: src, target, Cargo.toml visible,              every directory starting collapsed"
        );
    }

    #[test]
    fn collapsing_a_directory_hides_its_whole_subtree_not_just_its_children() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let gen = tree.generation();
        tree.apply_scan(gen, sample_entries());

        // every directory starts collapsed
        let collapsed = tree.view();
        assert_eq!(collapsed.rows.len(), 3, "src, target, Cargo.toml");
        assert_eq!(collapsed.rows[0].label, "src");
        assert_eq!(collapsed.rows[0].expanded, Some(false));

        tree.toggle_expand(0);
        let src_open = tree.view();
        assert_eq!(src_open.rows.len(), 5, "src's two children now show");
        assert_eq!(src_open.rows[1].label, "main.rs");
        assert_eq!(src_open.rows[2].label, "lib.rs");

        // target is a sibling, still collapsed -- expanding src must not
        // leak into it
        let target_row = src_open
            .rows
            .iter()
            .find(|row| row.label == "target")
            .expect("target row still present");
        assert_eq!(target_row.expanded, Some(false));

        tree.toggle_expand(0);
        let src_closed = tree.view();
        assert_eq!(
            src_closed.rows.len(),
            3,
            "collapsing src hides target/debug too if it were open, and its own children"
        );
    }

    #[test]
    fn a_leaf_row_does_not_toggle() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let gen = tree.generation();
        tree.apply_scan(gen, sample_entries());
        let before = tree.view();
        tree.toggle_expand(2); // Cargo.toml, a leaf
        assert_eq!(tree.view(), before, "toggling a leaf is a no-op");
    }

    #[test]
    fn git_status_decorates_matching_paths_and_an_empty_status_is_not_an_error() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let scan_gen = tree.generation();
        tree.apply_scan(scan_gen, sample_entries());

        let git_gen = tree
            .request_git_refresh()
            .expect("nothing else is in flight yet");
        let _ = tree.apply_git(
            git_gen,
            vec![GitEntry::new(
                PathBuf::from("Cargo.toml"),
                GitMark::Modified,
            )],
        );
        let decorated = tree.view();
        let cargo = decorated
            .rows
            .iter()
            .find(|row| row.label == "Cargo.toml")
            .expect("Cargo.toml row present");
        assert_eq!(cargo.status, Some(GitMark::Modified));
        let src = decorated
            .rows
            .iter()
            .find(|row| row.label == "src")
            .expect("src row present");
        assert_eq!(src.status, None, "an entry with no status carries none");

        // no git on PATH looks identical to git reporting a clean tree: an
        // empty status vector, applied without error, decorating nothing.
        let no_git_gen = tree
            .request_git_refresh()
            .expect("the previous refresh already answered, so this allocates fresh");
        let _ = tree.apply_git(no_git_gen, Vec::new());
        assert!(tree.view().rows.iter().all(|row| row.status.is_none()));
    }

    #[test]
    fn a_stale_git_generation_reply_is_dropped() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let scan_gen = tree.generation();
        tree.apply_scan(scan_gen, sample_entries());
        let current = tree
            .request_git_refresh()
            .expect("nothing else is in flight yet");
        let _ = tree.apply_git(
            current + 1,
            vec![GitEntry::new(
                PathBuf::from("Cargo.toml"),
                GitMark::Modified,
            )],
        );
        assert!(tree.view().rows.iter().all(|row| row.status.is_none()));
    }

    #[test]
    fn a_tree_folder_carries_every_git_state_beneath_it() {
        use crate::native::views::GitIcon;
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let scan_gen = tree.generation();
        tree.apply_scan(
            scan_gen,
            vec![
                entry("a", true, 0),
                entry("a/b", true, 1),
                entry("a/b/new.rs", false, 2),
                entry("a/both.rs", false, 1),
                entry("c", true, 0),
                entry("c/clean.rs", false, 1),
            ],
        );
        tree.toggle_expand(0);
        tree.toggle_expand(1);
        let git_gen = tree.request_git_refresh().expect("nothing in flight");
        let _ = tree.apply_git(
            git_gen,
            vec![
                GitEntry::new("a/b/new.rs".into(), GitMark::Untracked)
                    .with_icons(GitIcons::from_xy("??")),
                GitEntry::new("a/both.rs".into(), GitMark::Modified)
                    .with_icons(GitIcons::from_xy("MM")),
            ],
        );
        let view = tree.view();
        let git = |label: &str| {
            view.rows
                .iter()
                .find(|row| row.label == label)
                .map(|row| row.git.iter().collect::<Vec<_>>())
                .expect("the row is listed")
        };
        assert_eq!(
            git("a"),
            [GitIcon::Staged, GitIcon::Unstaged, GitIcon::Untracked]
        );
        assert_eq!(git("b"), [GitIcon::Untracked]);
        assert_eq!(git("both.rs"), [GitIcon::Staged, GitIcon::Unstaged]);
        assert_eq!(git("c"), []);
        let a = view.rows.iter().find(|row| row.label == "a");
        assert_eq!(a.and_then(|row| row.status), None, "a folder has no letter");
    }

    #[test]
    fn a_tree_folder_with_nothing_listed_inside_is_empty() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let scan_gen = tree.generation();
        tree.apply_scan(
            scan_gen,
            vec![
                entry("full", true, 0),
                entry("full/a.rs", false, 1),
                entry("hollow", true, 0),
                entry("last", true, 0),
            ],
        );
        let empty: Vec<_> = tree.view().rows.iter().map(|row| row.empty).collect();
        assert_eq!(empty, [false, true, true]);
    }

    #[test]
    fn a_tree_folder_the_scan_did_not_enter_is_not_empty() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let scan_gen = tree.generation();
        tree.apply_scan(
            scan_gen,
            vec![
                entry(".git", true, 0),
                entry(".git/HEAD", false, 1),
                entry(".git/objects", true, 1).unentered(),
                entry(".git/refs", true, 1),
                TreeEntry::new("docs".into(), true, 0).with_link("../shared/docs"),
            ],
        );
        tree.toggle_expand(0);
        let rows: Vec<_> = tree
            .view()
            .rows
            .iter()
            .map(|row| (row.label.clone(), row.empty))
            .collect();
        assert_eq!(
            rows,
            [
                (".git".to_string(), false),
                ("HEAD".to_string(), false),
                ("objects".to_string(), false),
                ("refs".to_string(), true),
                ("docs".to_string(), false),
            ]
        );
    }

    #[test]
    fn a_tree_file_row_carries_the_icon_its_entry_resolved() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let scan_gen = tree.generation();
        tree.apply_scan(
            scan_gen,
            vec![
                entry("main.rs", false, 0),
                TreeEntry::new("docs".into(), true, 0).with_link("../shared/docs"),
            ],
        );
        let view = tree.view();
        assert_eq!(view.rows[0].icon, Some(devicons::file_icon("main.rs")));
        assert_eq!(view.rows[1].icon, None);
        assert_eq!(view.rows[1].link.as_deref(), Some("../shared/docs"));
    }

    #[test]
    fn selection_clamps_to_the_visible_range_and_survives_a_rescan() {
        let mut tree = TreeState::open(PathBuf::from("/repo"));
        let gen = tree.generation();
        tree.apply_scan(gen, sample_entries());
        tree.move_selection(-5);
        assert_eq!(tree.view().selected, Some(0), "clamped at the top");
        tree.move_selection(10);
        assert_eq!(tree.view().selected, Some(2), "clamped at the bottom");

        assert_eq!(
            tree.selected_entry().map(|e| e.path.clone()),
            Some(PathBuf::from("Cargo.toml")),
            "the bottom of the 3 collapsed rows (src, target, Cargo.toml) is              Cargo.toml, not target"
        );
        assert_eq!(
            tree.selected_path(),
            Some(PathBuf::from("/repo/Cargo.toml"))
        );

        let next_gen = tree.request_rescan();
        tree.apply_scan(next_gen, vec![entry("Cargo.toml", false, 0)]);
        assert_eq!(
            tree.view().selected,
            Some(0),
            "a rescan that shrinks the tree reclamps rather than pointing past the end"
        );
    }

    #[test]
    fn an_empty_tree_has_no_selection() {
        let tree = TreeState::open(PathBuf::from("/repo"));
        assert_eq!(tree.view().selected, None);
        assert!(tree.selected_entry().is_none());
    }
}
