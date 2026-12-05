//! The file tree in a remote session: its listing, its git status, and the
//! files it creates and deletes all go through the engine on the far host,
//! since this machine's disk holds none of the files the far editor opens.

use crate::model::Model;
use crate::msg::{Effect, RpcCall};
use crate::native::tree::{TreeEntry, TreeState};

/// The tree a session opens: one of the far host's files in a remote
/// session, rooted at [`Model::remote_root`], which is absolute once any
/// far listing has answered; one of `model.cwd` otherwise.
pub(super) fn open(model: &Model) -> TreeState {
    match &model.remote {
        Some(host) => TreeState::open_far(host, model.remote_root.clone().unwrap_or_default()),
        None => TreeState::open(model.cwd.clone()),
    }
}

/// What lists `tree`'s root for scan `generation`.
pub(super) fn scan(tree: &TreeState, generation: u64) -> Effect {
    match tree.far_root() {
        Some(root) => Effect::Rpc(RpcCall::ListFarTree {
            generation,
            root: root.to_owned(),
        }),
        None => Effect::TreeScan {
            generation,
            root: tree.root().to_path_buf(),
        },
    }
}

/// What reads `tree`'s git status for refresh `generation`.
pub(super) fn git(tree: &TreeState, generation: u64) -> Effect {
    match tree.far_root() {
        Some(root) => Effect::Rpc(RpcCall::FarGitStatus {
            generation,
            root: root.to_owned(),
        }),
        None => Effect::TreeGitScan {
            generation,
            root: tree.root().to_path_buf(),
        },
    }
}

/// Hands the far host's listing of `root` to a worker that orders it,
/// since ordering a listing at the cap takes tens of milliseconds the
/// loop cannot spend, or shows a root that does not exist as such. A
/// listing for a scan since superseded is dropped. `root` is the absolute
/// path the far host resolved, and becomes [`Model::remote_root`].
pub(super) fn on_listing(
    model: &mut Model,
    generation: u64,
    root: String,
    paths: Vec<(String, bool)>,
    truncated: bool,
    missing: bool,
) -> Vec<Effect> {
    let Some(tree) = model
        .tree_mut()
        .filter(|tree| generation == tree.generation())
    else {
        return Vec::new();
    };
    if missing {
        tree.apply_far_missing(generation, root.clone());
        model.dirty = true;
        model.remote_root = Some(root);
        return Vec::new();
    }
    model.remote_root = Some(root.clone());
    vec![Effect::FarTreeEntries {
        generation,
        root,
        paths,
        truncated,
    }]
}

/// Fills the open tree with the far listing's entries, as ordered.
pub(super) fn on_entries(
    model: &mut Model,
    generation: u64,
    root: String,
    entries: Vec<TreeEntry>,
    truncated: bool,
) -> Vec<Effect> {
    let Some(tree) = model.tree_mut() else {
        return Vec::new();
    };
    tree.apply_far_listing(generation, root, entries, truncated);
    model.dirty = true;
    Vec::new()
}

/// What creates `name` beside the selection: inside a selected folder,
/// beside a selected file, or at the root when nothing is selected. A far
/// tree creates it on the far host, joined on that host's separator.
pub(super) fn create(tree: &TreeState, name: &str) -> Effect {
    let generation = tree.generation();
    let Some(root) = tree.far_root() else {
        let target_dir = match tree.selected_entry() {
            Some(entry) if entry.is_dir => tree.root().join(&entry.path),
            Some(entry) => tree
                .root()
                .join(&entry.path)
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| tree.root().to_path_buf()),
            None => tree.root().to_path_buf(),
        };
        return Effect::TreeCreateFile {
            path: target_dir.join(name),
            generation,
        };
    };
    let selected = tree
        .selected_path()
        .map(|path| path.to_string_lossy().into_owned());
    let path = match (tree.selected_entry(), selected) {
        (Some(entry), Some(path)) if entry.is_dir => format!("{path}/{name}"),
        (Some(_), Some(path)) => sibling(&path, name),
        _ => format!("{}/{name}", root.trim_end_matches('/')),
    };
    Effect::Rpc(RpcCall::FarCreateFile {
        generation,
        root: root.to_owned(),
        path,
    })
}

/// What deletes the file at `path`, on the far host for a far tree.
pub(super) fn delete(tree: &TreeState, path: String) -> Effect {
    let generation = tree.generation();
    match tree.far_root() {
        Some(root) => Effect::Rpc(RpcCall::FarDeleteFile {
            generation,
            root: root.to_owned(),
            path,
        }),
        None => Effect::TreeDeleteFile {
            path: path.into(),
            generation,
        },
    }
}

/// The path `new_name` takes beside `old_path`, joined on the far host's
/// separator for a far tree. `None` for a path with no folder above it.
pub(super) fn renamed(tree: &TreeState, old_path: &str, new_name: &str) -> Option<String> {
    if tree.far_root().is_some() {
        return old_path.contains('/').then(|| sibling(old_path, new_name));
    }
    let parent = std::path::Path::new(old_path).parent()?;
    Some(super::path_to_wire(&parent.join(new_name)))
}

/// `name` in the folder holding `path`, on `/`.
fn sibling(path: &str, name: &str) -> String {
    match path.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{name}"),
        None => name.to_owned(),
    }
}

/// Asks a replacement engine for an open far tree's listing and git
/// status again: the engine it replaced will never answer what it was
/// asked. A tree of this machine's files asks nothing of the engine.
pub(super) fn reask(model: &mut Model) -> Vec<Effect> {
    let Some(tree) = model.tree_mut().filter(|tree| tree.far_root().is_some()) else {
        return Vec::new();
    };
    tree.forget_git_refresh();
    let generation = tree.request_rescan();
    let mut effects = vec![scan(tree, generation)];
    if let Some(generation) = tree.request_git_refresh() {
        effects.push(git(tree, generation));
    }
    effects
}

#[cfg(test)]
mod tests;
