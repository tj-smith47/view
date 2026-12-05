#![cfg(test)]
#![allow(clippy::duplicated_attributes)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::model::Model;
use crate::msg::DeleteConfirmOutcome;
use crate::msg::{Effect, Key, Msg, RpcCall};
use crate::native::tree::{entries_from_paths, TreeEntry, FAR_LISTING_CAP, FAR_LISTING_CUT};
use crate::update::update;

fn toggle_tree(model: &mut Model) -> Vec<Effect> {
    update(
        model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "tree".to_string(),
            verb: "toggle".to_string(),
        },
    )
}

fn key(notation: &str) -> Msg {
    Msg::Key(Key {
        notation: notation.to_string(),
    })
}

/// A session on `prod` whose tree root was named `root` on the command
/// line, with a local working folder no far path shares.
fn remote_model(root: Option<&str>) -> Model {
    Model::new()
        .with_cwd("/local/cwd".into())
        .with_remote(Some("prod".to_string()))
        .with_remote_root(root.map(str::to_owned))
}

fn listing(generation: u64, root: &str, paths: &[(&str, bool)], truncated: bool) -> Msg {
    Msg::FarTreeListing {
        generation,
        root: root.to_string(),
        paths: paths
            .iter()
            .map(|(path, is_dir)| ((*path).to_string(), *is_dir))
            .collect(),
        truncated,
        missing: false,
    }
}

/// The far host's answer that `root` does not exist.
fn missing(generation: u64, root: &str) -> Msg {
    Msg::FarTreeListing {
        generation,
        root: root.to_string(),
        paths: Vec::new(),
        truncated: false,
        missing: true,
    }
}

/// The root the next tree open asks the far host to list.
fn root_asked_on_reopen(model: &mut Model) -> String {
    let _ = toggle_tree(model);
    assert!(model.tree_mut().is_none(), "the toggle closed the tree");
    let effects = toggle_tree(model);
    calls(&effects)
        .into_iter()
        .find_map(|call| match call {
            RpcCall::ListFarTree { root, .. } => Some(root),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the reopened tree listed nothing: {effects:?}"))
}

/// Folds `msg`, a far listing, and answers the ordering it hands off the
/// way the executor's worker does.
fn answer(model: &mut Model, msg: Msg) -> Vec<Effect> {
    let mut effects = Vec::new();
    for effect in update(model, msg) {
        match effect {
            Effect::FarTreeEntries {
                generation,
                root,
                paths,
                truncated,
            } => {
                let paths = paths.into_iter().map(|(p, d)| (p.into(), d)).collect();
                let (entries, cut) = entries_from_paths(paths, FAR_LISTING_CAP);
                effects.extend(update(
                    model,
                    Msg::FarTreeScanResult {
                        generation,
                        root,
                        entries,
                        truncated: truncated || cut,
                    },
                ));
            }
            other => effects.push(other),
        }
    }
    effects
}

fn generation(model: &mut Model) -> u64 {
    model.tree_mut().expect("the tree is open").generation()
}

fn labels(model: &mut Model) -> Vec<String> {
    let tree = model.tree_mut().expect("the tree is open");
    tree.view().rows.into_iter().map(|row| row.label).collect()
}

/// The engine calls in `effects`, in order.
fn calls(effects: &[Effect]) -> Vec<RpcCall> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(call) => Some(call.clone()),
            _ => None,
        })
        .collect()
}

fn local_effects(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::TreeScan { .. } | Effect::TreeGitScan { .. }))
        .count()
}

fn opened_path(effects: &[Effect]) -> Option<String> {
    effects.iter().find_map(|effect| match effect {
        Effect::Rpc(RpcCall::OpenPicked {
            target: crate::native::picker::Picked::File { path, .. },
            ..
        }) => Some(path.clone()),
        _ => None,
    })
}

#[test]
fn a_remote_session_tree_asks_the_engine_for_its_listing() {
    for (named, root) in [(None, ""), (Some("~/app"), "~/app")] {
        let mut m = remote_model(named);
        let effects = toggle_tree(&mut m);
        let tree = m.tree_mut().expect("the tree is open");
        let (scan, git) = (tree.generation(), tree.git_generation());
        let wanted = [
            RpcCall::ListFarTree {
                generation: scan,
                root: root.to_string(),
            },
            RpcCall::FarGitStatus {
                generation: git,
                root: root.to_string(),
            },
        ];
        let sent = calls(&effects);
        for call in &wanted {
            assert!(sent.contains(call), "{named:?}: {effects:?}");
        }
        assert_eq!(local_effects(&effects), 0, "{named:?}: {effects:?}");
    }
}

#[test]
fn a_local_session_tree_still_scans_locally() {
    let mut m = Model::new().with_cwd("/local/cwd".into());
    let effects = toggle_tree(&mut m);
    let tree = m.tree_mut().expect("the tree is open");
    let (scan, git) = (tree.generation(), tree.git_generation());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::TreeScan { generation, root }
                if *generation == scan && root.as_path() == std::path::Path::new("/local/cwd")
        )),
        "{effects:?}"
    );
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::TreeGitScan { generation, root }
                if *generation == git && root.as_path() == std::path::Path::new("/local/cwd")
        )),
        "{effects:?}"
    );
    assert!(
        !effects.iter().any(|effect| matches!(
            effect,
            Effect::Rpc(RpcCall::ListFarTree { .. } | RpcCall::FarGitStatus { .. })
        )),
        "{effects:?}"
    );
    let title = m.tree_mut().expect("the tree is open").view().title;
    assert_eq!(title, "cwd");
}

#[test]
fn a_far_listing_for_a_stale_generation_is_dropped() {
    let mut m = remote_model(None);
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let _ = answer(
        &mut m,
        listing(current + 1, "/srv/stale", &[("stale.txt", false)], false),
    );
    assert!(labels(&mut m).is_empty(), "{:?}", labels(&mut m));
    let _ = answer(
        &mut m,
        listing(current, "/srv/app", &[("main.rs", false)], false),
    );
    assert_eq!(labels(&mut m), ["main.rs"]);
}

#[test]
fn the_far_tree_is_titled_with_the_host_and_root() {
    let mut m = remote_model(Some("~/app"));
    let _ = toggle_tree(&mut m);
    let title = m.tree_mut().expect("the tree is open").view().title;
    assert_eq!(title, "prod:~/app", "before the listing answers");
    let current = generation(&mut m);
    let _ = answer(&mut m, listing(current, "/home/u/app", &[], false));
    let title = m.tree_mut().expect("the tree is open").view().title;
    assert_eq!(title, "prod:/home/u/app");

    let mut unnamed = remote_model(None);
    let _ = toggle_tree(&mut unnamed);
    let title = unnamed.tree_mut().expect("the tree is open").view().title;
    assert_eq!(
        title, "prod",
        "a root not yet resolved names the host alone"
    );
}

#[test]
fn a_far_listing_cut_at_the_cap_keeps_a_line_saying_so_under_its_rows() {
    let mut m = remote_model(None);
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let _ = answer(
        &mut m,
        listing(
            current,
            "/srv/app",
            &[("a.rs", false), ("b.rs", false)],
            true,
        ),
    );
    assert_eq!(labels(&mut m), ["a.rs", "b.rs"]);
    let view = m.tree_mut().expect("the tree is open").view();
    assert_eq!(view.footer.as_deref(), Some(FAR_LISTING_CUT));

    let current = generation(&mut m);
    let mut whole = remote_model(None);
    let _ = toggle_tree(&mut whole);
    let fresh = generation(&mut whole);
    assert_ne!(fresh, current);
    let _ = answer(
        &mut whole,
        listing(fresh, "/srv/app", &[("a.rs", false)], false),
    );
    assert_eq!(labels(&mut whole), ["a.rs"]);
    assert_eq!(
        whole.tree_mut().expect("the tree is open").view().footer,
        None::<std::borrow::Cow<'static, str>>
    );
}

#[test]
fn a_far_listing_is_ordered_off_the_loop_and_applied_as_given() {
    let mut m = remote_model(None);
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let effects = update(
        &mut m,
        listing(
            current,
            "/far/root",
            &[("b.rs", false), ("a.rs", false)],
            false,
        ),
    );
    assert!(
        matches!(
            &effects[..],
            [Effect::FarTreeEntries { generation, root, paths, truncated: false }]
                if *generation == current
                    && root == "/far/root"
                    && paths == &[("b.rs".to_owned(), false), ("a.rs".to_owned(), false)]
        ),
        "{effects:?}"
    );
    assert!(labels(&mut m).is_empty(), "the loop ordered nothing itself");
    let stale = update(&mut m, listing(current + 1, "/far/root", &[], false));
    assert!(stale.is_empty(), "{stale:?}");

    // the rows arrive in an order the tree would never pick, and stay so
    let entries = ["z.rs", "a.rs", "m.rs"]
        .into_iter()
        .map(|p| TreeEntry::new(p.into(), false, 0))
        .collect();
    let _ = update(
        &mut m,
        Msg::FarTreeScanResult {
            generation: current,
            root: "/far/root".to_owned(),
            entries,
            truncated: false,
        },
    );
    assert_eq!(labels(&mut m), ["z.rs", "a.rs", "m.rs"]);
}

/// The local working folder is `/local/cwd` and the far root `/far/root`:
/// the opened path is the far one, which the engine on the far host reads.
#[test]
fn enter_on_a_far_entry_opens_it_under_the_far_root() {
    let mut m = remote_model(None);
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let _ = answer(
        &mut m,
        listing(
            current,
            "/far/root",
            &[("src", true), ("src/a.rs", false), ("b.txt", false)],
            false,
        ),
    );
    assert_eq!(labels(&mut m), ["src", "b.txt"]);
    let _ = update(&mut m, key("<Down>"));
    let path = opened_path(&update(&mut m, key("<CR>"))).expect("the entry opened");
    assert_eq!(path, "/far/root/b.txt");
    assert!(!path.starts_with("/local/cwd"), "{path}");
}

#[test]
fn a_far_root_at_the_top_of_the_far_disk_opens_without_a_doubled_slash() {
    let mut m = remote_model(None);
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let _ = answer(&mut m, listing(current, "/", &[("etc.conf", false)], false));
    let path = opened_path(&update(&mut m, key("<CR>"))).expect("the entry opened");
    assert_eq!(path, "/etc.conf");
}

#[test]
fn a_far_tree_refreshes_its_git_status_and_rescans_through_the_engine() {
    let mut m = remote_model(None);
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let _ = answer(
        &mut m,
        listing(current, "/far/root", &[("a.rs", false)], false),
    );
    let git = m.tree_mut().expect("the tree is open").git_generation();
    let _ = update(
        &mut m,
        Msg::TreeGitResult {
            generation: git,
            status: Vec::new(),
            timed_out: false,
        },
    );
    let refresh = crate::update::surfaces::tree_git_refresh_effect(&mut m);
    let git = m.tree_mut().expect("the tree is open").git_generation();
    assert_eq!(
        calls(&refresh),
        [RpcCall::FarGitStatus {
            generation: git,
            root: "/far/root".to_string(),
        }]
    );

    let rescan = update(
        &mut m,
        Msg::TreeRenameReply {
            generation: 0,
            ok: true,
        },
    );
    let scan = generation(&mut m);
    assert_eq!(
        calls(&rescan),
        [RpcCall::ListFarTree {
            generation: scan,
            root: "/far/root".to_string(),
        }]
    );
}

fn far_tree_with(m: &mut Model, paths: &[(&str, bool)]) {
    let _ = toggle_tree(m);
    let current = generation(m);
    let _ = answer(m, listing(current, "/far/root", paths, false));
}

fn creates_or_deletes_locally(effects: &[Effect]) -> bool {
    effects.iter().any(|effect| {
        matches!(
            effect,
            Effect::TreeCreateFile { .. } | Effect::TreeDeleteFile { .. }
        )
    })
}

/// Each selection a create starts from, with the far path it creates:
/// inside a selected folder, beside a selected file, and at the root of a
/// tree with nothing in it.
#[test]
fn a_far_tree_creates_its_file_on_the_far_host() {
    type Case<'a> = (&'a [(&'a str, bool)], usize, &'a str);
    let cases: [Case; 3] = [
        (
            &[("src", true), ("src/a.rs", false)],
            0,
            "/far/root/src/new.rs",
        ),
        (&[("src", true), ("b.rs", false)], 1, "/far/root/new.rs"),
        (&[], 0, "/far/root/new.rs"),
    ];
    for (paths, down, wanted) in cases {
        let mut m = remote_model(None);
        far_tree_with(&mut m, paths);
        for _ in 0..down {
            let _ = update(&mut m, key("<Down>"));
        }
        let prompt = update(&mut m, key("a"));
        let scan = generation(&mut m);
        assert_eq!(
            calls(&prompt),
            [RpcCall::TreeCreatePrompt { generation: scan }],
            "{wanted}: {prompt:?}"
        );
        let effects = update(
            &mut m,
            Msg::TreeCreatePromptReply {
                generation: scan,
                name: Some("new.rs".to_owned()),
            },
        );
        assert_eq!(
            calls(&effects),
            [RpcCall::FarCreateFile {
                generation: scan,
                root: "/far/root".to_owned(),
                path: wanted.to_owned(),
            }],
            "{effects:?}"
        );
        assert!(!creates_or_deletes_locally(&effects), "{effects:?}");
    }
}

#[test]
fn a_far_tree_deletes_its_file_on_the_far_host() {
    let mut m = remote_model(None);
    far_tree_with(&mut m, &[("a.rs", false)]);
    let scan = generation(&mut m);
    let prompt = update(&mut m, key("d"));
    assert_eq!(
        calls(&prompt),
        [RpcCall::TreeDeleteConfirm {
            generation: scan,
            path: "/far/root/a.rs".to_owned(),
        }]
    );
    let effects = update(
        &mut m,
        Msg::TreeDeleteConfirmReply {
            generation: scan,
            path: "/far/root/a.rs".to_owned(),
            outcome: DeleteConfirmOutcome::Confirmed,
        },
    );
    assert_eq!(
        calls(&effects),
        [RpcCall::FarDeleteFile {
            generation: scan,
            root: "/far/root".to_owned(),
            path: "/far/root/a.rs".to_owned(),
        }],
        "{effects:?}"
    );
    assert!(!creates_or_deletes_locally(&effects), "{effects:?}");
}

/// The far side answers as the local create and delete do, so the tree
/// rescans through the engine on success and says what failed in the
/// local tree's words.
#[test]
fn a_far_create_or_delete_answer_rescans_the_far_tree_or_says_it_failed() {
    let ok = [
        Msg::TreeCreateFileResult {
            generation: 0,
            ok: true,
        },
        Msg::TreeDeleteFileResult {
            generation: 0,
            ok: true,
        },
    ];
    for msg in ok {
        let mut m = remote_model(None);
        far_tree_with(&mut m, &[("a.rs", false)]);
        let effects = update(&mut m, msg);
        let scan = generation(&mut m);
        assert_eq!(
            calls(&effects),
            [RpcCall::ListFarTree {
                generation: scan,
                root: "/far/root".to_owned(),
            }]
        );
        assert_eq!(local_effects(&effects), 0, "{effects:?}");
    }
    let failed = [
        (
            Msg::TreeCreateFileResult {
                generation: 0,
                ok: false,
            },
            "view: create failed (already exists?)",
        ),
        (
            Msg::TreeDeleteFileResult {
                generation: 0,
                ok: false,
            },
            "view: delete failed",
        ),
    ];
    for (msg, words) in failed {
        let mut m = remote_model(None);
        far_tree_with(&mut m, &[("a.rs", false)]);
        let _ = update(&mut m, msg);
        let entry = m.engine.messages.entries.last().expect("a notice");
        assert!(
            entry.content().iter().any(|(_, t)| t == words),
            "{words}: {:?}",
            entry.content()
        );
    }
}

#[test]
fn a_local_tree_still_creates_and_deletes_on_this_machine() {
    let mut m = Model::new().with_cwd("/local/cwd".into());
    let _ = toggle_tree(&mut m);
    let scan = generation(&mut m);
    let _ = update(
        &mut m,
        Msg::TreeScanResult {
            generation: scan,
            entries: vec![TreeEntry::new("a.rs".into(), false, 0)],
        },
    );
    let created = update(
        &mut m,
        Msg::TreeCreatePromptReply {
            generation: scan,
            name: Some("new.rs".to_owned()),
        },
    );
    assert!(
        matches!(
            &created[..],
            [Effect::TreeCreateFile { path, generation }]
                if *generation == scan && path == std::path::Path::new("/local/cwd/new.rs")
        ),
        "{created:?}"
    );
    let deleted = update(
        &mut m,
        Msg::TreeDeleteConfirmReply {
            generation: scan,
            path: "/local/cwd/a.rs".to_owned(),
            outcome: DeleteConfirmOutcome::Confirmed,
        },
    );
    assert!(
        matches!(
            &deleted[..],
            [Effect::TreeDeleteFile { path, generation }]
                if *generation == scan && path == std::path::Path::new("/local/cwd/a.rs")
        ),
        "{deleted:?}"
    );
}

#[test]
fn renaming_a_far_entry_names_its_new_path_on_the_far_host() {
    let mut m = remote_model(None);
    far_tree_with(&mut m, &[("src", true), ("src/a.rs", false)]);
    let _ = update(&mut m, key("<CR>"));
    let _ = update(&mut m, key("<Down>"));
    let scan = generation(&mut m);
    let prompt = update(&mut m, key("r"));
    assert_eq!(
        calls(&prompt),
        [RpcCall::TreeRenamePrompt {
            generation: scan,
            old_path: "/far/root/src/a.rs".to_owned(),
            current_name: "a.rs".to_owned(),
        }]
    );
    let effects = update(
        &mut m,
        Msg::TreeRenamePromptReply {
            generation: scan,
            old_path: "/far/root/src/a.rs".to_owned(),
            name: Some("b.rs".to_owned()),
        },
    );
    assert_eq!(
        calls(&effects),
        [RpcCall::RenameFile {
            old_path: "/far/root/src/a.rs".to_owned(),
            new_path: "/far/root/src/b.rs".to_owned(),
            generation: scan,
        }]
    );
}

/// The engine replaced mid-request never answers, so the replacement is
/// asked again and the git refresh it owed no longer holds later ones off.
#[test]
fn a_replaced_engine_is_asked_again_for_an_open_far_tree() {
    let mut m = remote_model(None);
    let _ = toggle_tree(&mut m);
    let (scan, git) = {
        let tree = m.tree_mut().expect("the tree is open");
        (tree.generation(), tree.git_generation())
    };
    let effects = update(&mut m, Msg::EngineAttached);
    let tree = m.tree_mut().expect("the tree is open");
    let (rescan, regit) = (tree.generation(), tree.git_generation());
    assert_ne!(rescan, scan);
    assert_ne!(regit, git);
    let sent = calls(&effects);
    for call in [
        RpcCall::ListFarTree {
            generation: rescan,
            root: String::new(),
        },
        RpcCall::FarGitStatus {
            generation: regit,
            root: String::new(),
        },
    ] {
        assert!(sent.contains(&call), "{effects:?}");
    }

    let mut local = Model::new().with_cwd("/local/cwd".into());
    let _ = toggle_tree(&mut local);
    let scan = generation(&mut local);
    let effects = update(&mut local, Msg::EngineAttached);
    assert_eq!(local_effects(&effects), 0, "{effects:?}");
    assert_eq!(
        generation(&mut local),
        scan,
        "a local tree asks nothing again"
    );
}

/// The root `--remote` named is resolved once: the folder the first
/// listing answers with, absolute and holding the file the value named, is
/// what every later open asks for, so a `:cd` in the far editor since then
/// moves nothing.
#[test]
fn the_root_the_first_listing_resolved_is_what_the_next_open_asks_for() {
    let mut m = remote_model(Some("repos/view/Cargo.toml"));
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let _ = answer(
        &mut m,
        listing(
            current,
            "/home/u/repos/view",
            &[("Cargo.toml", false)],
            false,
        ),
    );
    assert_eq!(m.remote_root.as_deref(), Some("/home/u/repos/view"));
    assert_eq!(root_asked_on_reopen(&mut m), "/home/u/repos/view");

    let mut unnamed = remote_model(None);
    let _ = toggle_tree(&mut unnamed);
    let current = generation(&mut unnamed);
    let _ = answer(&mut unnamed, listing(current, "/home/u", &[], false));
    assert_eq!(root_asked_on_reopen(&mut unnamed), "/home/u");
}

/// An answer for a scan since superseded neither fills the tree, nor says
/// a root is missing, nor replaces the root the session asks for.
#[test]
fn a_stale_listing_changes_nothing() {
    let mut m = remote_model(Some("rel"));
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    for stale in [
        listing(current + 1, "/elsewhere/rel", &[("x.rs", false)], false),
        missing(current + 1, "/elsewhere/rel"),
    ] {
        let effects = answer(&mut m, stale);
        assert!(effects.is_empty(), "{effects:?}");
        assert_eq!(m.remote_root.as_deref(), Some("rel"));
        let view = m.tree_mut().expect("the tree is open").view();
        assert!(view.rows.is_empty(), "{:?}", view.rows);
        assert_eq!(view.footer, None, "{:?}", view.footer);
        assert_eq!(view.title, "prod:rel");
    }
}

/// A root the far host does not have lists nothing and says so in one
/// line naming the host and the path it resolved, and that path is the
/// root asked for from then on.
#[test]
fn a_missing_root_shows_a_line_naming_the_host_and_path() {
    let mut m = remote_model(Some("gone"));
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let effects = answer(&mut m, missing(current, "/home/u/gone"));
    assert!(effects.is_empty(), "{effects:?}");
    let view = m.tree_mut().expect("the tree is open").view();
    assert!(view.rows.is_empty(), "{:?}", view.rows);
    assert_eq!(
        view.footer.as_deref(),
        Some("prod:/home/u/gone does not exist")
    );
    assert_eq!(view.title, "prod:/home/u/gone");
    assert_eq!(m.remote_root.as_deref(), Some("/home/u/gone"));

    // a later listing of the same root, once it exists, drops the line
    let current = generation(&mut m);
    let _ = answer(&mut m, listing(current, "/home/u/gone", &[], false));
    let view = m.tree_mut().expect("the tree is open").view();
    assert_eq!(view.footer, None, "{:?}", view.footer);
}

/// A folder that exists and holds nothing reads as empty, with no line
/// saying it is missing.
#[test]
fn an_empty_folder_shows_no_missing_line() {
    let mut m = remote_model(Some("/srv/empty"));
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let _ = answer(&mut m, listing(current, "/srv/empty", &[], false));
    let view = m.tree_mut().expect("the tree is open").view();
    assert!(view.rows.is_empty(), "{:?}", view.rows);
    assert_eq!(view.footer, None, "{:?}", view.footer);
}

/// A reattach to a far session (`--connect host:name`) names no root, so
/// the first open asks for an empty one, which the session's server answers
/// with the folder the session was started on, and that answer becomes the
/// root every later open asks for.
#[test]
fn a_session_with_no_named_root_takes_the_first_answer_as_its_root() {
    let mut m = remote_model(None);
    let effects = toggle_tree(&mut m);
    let asked: Vec<String> = calls(&effects)
        .into_iter()
        .filter_map(|call| match call {
            RpcCall::ListFarTree { root, .. } => Some(root),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [""]);
    assert_eq!(m.remote_root, None);
    let current = generation(&mut m);
    let _ = answer(&mut m, listing(current, "/home/u/src", &[], false));
    assert_eq!(m.remote_root.as_deref(), Some("/home/u/src"));
    assert_eq!(root_asked_on_reopen(&mut m), "/home/u/src");
}

/// A page in a far tree whose listing was cut moves by the rows its frame
/// shows above the line saying so.
#[test]
fn a_page_in_a_cut_far_listing_moves_by_the_rows_above_its_footer() {
    let mut m = remote_model(None);
    let _ = update(
        &mut m,
        Msg::Resized {
            width: 80,
            height: 24,
        },
    );
    let _ = toggle_tree(&mut m);
    let current = generation(&mut m);
    let names: Vec<String> = (0..60).map(|i| format!("f{i:02}.rs")).collect();
    let paths: Vec<(&str, bool)> = names.iter().map(|name| (name.as_str(), false)).collect();
    let _ = answer(&mut m, listing(current, "/srv/app", &paths, true));
    let height = m
        .focused_overlay()
        .map(|overlay| m.overlay_rect(overlay).height)
        .expect("the tree floats");
    assert!(height > 4, "a {height}-row frame shows too little to page");
    let _ = update(&mut m, key("<PageDown>"));
    let shown = usize::from(height) - 2 - 1;
    assert_eq!(
        m.tree_mut().expect("the tree is open").view().selected,
        Some(shown),
        "the two border rows and the footer row come off the {height}"
    );
}
