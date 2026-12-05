#![cfg(test)]
#![allow(clippy::duplicated_attributes)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use crate::model::Model;
use crate::msg::{Effect, FarGrepFailure, Key, Msg, RpcCall};
use crate::native::picker::{Picked, PickerItem, Source};
use crate::update::update;

fn invoke(model: &mut Model, verb: &str) -> Vec<Effect> {
    update(
        model,
        Msg::FeatureInvoke {
            generation: None,
            feature: "picker".to_string(),
            verb: verb.to_string(),
        },
    )
}

fn key(model: &mut Model, notation: &str) -> Vec<Effect> {
    update(
        model,
        Msg::Key(Key {
            notation: notation.to_string(),
        }),
    )
}

/// A session on `prod` rooted at `root`, with a local working folder no
/// far path shares.
fn remote_model(root: Option<&str>) -> Model {
    Model::new()
        .with_cwd("/local/cwd".into())
        .with_remote(Some("prod".to_string()))
        .with_remote_root(root.map(str::to_owned))
}

fn local_model() -> Model {
    Model::new().with_cwd("/local/cwd".into())
}

fn picker(model: &mut Model) -> &mut crate::native::picker::PickerState {
    model.picker_mut().expect("the picker is open")
}

/// Whether any effect starts a walk or a search of this machine's disk.
fn walks_this_machine(effects: &[Effect]) -> bool {
    effects.iter().any(|effect| {
        matches!(
            effect,
            Effect::PickerQuery {
                source: Source::Files { .. } | Source::LiveGrep { .. },
                ..
            } | Effect::PickerPreviewFallbackWindow { .. }
        )
    })
}

fn files(model: &mut Model, root: &str, names: &[&str], truncated: bool) -> Vec<Effect> {
    let generation = picker(model).opened_generation();
    update(
        model,
        Msg::FarPickerFiles {
            generation,
            root: root.to_string(),
            items: names.iter().map(|n| PickerItem::new(*n)).collect(),
            truncated,
            missing: false,
        },
    )
}

#[test]
fn the_files_picker_in_a_remote_session_asks_the_far_host_and_walks_nothing_here() {
    let mut m = remote_model(Some("/srv/app"));
    let effects = invoke(&mut m, "files");
    assert!(!walks_this_machine(&effects), "{effects:?}");
    let generation = picker(&mut m).opened_generation();
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::ListFarFiles { generation: g, root }) if *g == generation && root == "/srv/app"
        )),
        "{effects:?}"
    );
    // typed before the listing arrives, and still nothing walks here
    let typed = key(&mut m, "m");
    assert!(!walks_this_machine(&typed), "{typed:?}");
}

#[test]
fn the_far_listing_seeds_the_matcher_with_what_has_been_typed_since() {
    let mut m = remote_model(None);
    let _ = invoke(&mut m, "files");
    let _ = key(&mut m, "m");
    let current = picker(&mut m).generation();
    let effects = files(&mut m, "/home/u/app", &["src/main.rs"], false);
    match effects.as_slice() {
        [Effect::PickerQuery {
            generation,
            needle,
            source: Source::FarFiles { root },
            resolved: Some(items),
        }] => {
            assert_eq!(*generation, current);
            assert_eq!(needle, "m");
            assert_eq!(root, "/home/u/app");
            assert_eq!(items.len(), 1);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_far_pick_opens_under_the_far_root_on_slashes() {
    let mut m = remote_model(None);
    let _ = invoke(&mut m, "files");
    let _ = files(&mut m, "/home/u/app/", &["src/main.rs"], false);
    let p = picker(&mut m);
    let generation = p.generation();
    p.apply_results(generation, vec![PickerItem::new("src/main.rs")]);
    assert_eq!(
        p.selected_target(),
        Some(Picked::File {
            path: "/home/u/app/src/main.rs".to_string(),
            line: None,
        })
    );
}

#[test]
fn a_listing_cut_at_its_cap_says_so_in_the_title() {
    let mut m = remote_model(Some("/srv"));
    let _ = invoke(&mut m, "files");
    assert_eq!(picker(&mut m).view().title, "Files");
    let _ = files(&mut m, "/srv", &["a"], true);
    assert_eq!(
        picker(&mut m).view().title,
        "Files (listing stopped at 20000 entries)"
    );
}

#[test]
fn a_listing_for_an_earlier_session_is_dropped() {
    let mut m = remote_model(Some("/srv"));
    let _ = invoke(&mut m, "files");
    let stale = picker(&mut m).opened_generation();
    let _ = key(&mut m, "<Esc>");
    let _ = invoke(&mut m, "files");
    let effects = update(
        &mut m,
        Msg::FarPickerFiles {
            generation: stale,
            root: "/srv".to_string(),
            items: vec![PickerItem::new("old")],
            truncated: false,
            missing: false,
        },
    );
    assert!(effects.is_empty(), "{effects:?}");
}

#[test]
fn live_grep_in_a_remote_session_searches_the_far_host_per_query() {
    let mut m = remote_model(Some("/srv/app"));
    let opened = invoke(&mut m, "grep");
    assert!(!walks_this_machine(&opened), "{opened:?}");
    let effects = key(&mut m, "x");
    assert!(!walks_this_machine(&effects), "{effects:?}");
    let generation = picker(&mut m).generation();
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::FarGrep { generation: g, root, needle })
                if *g == generation && root == "/srv/app" && needle == "x"
        )),
        "{effects:?}"
    );
}

#[test]
fn a_far_grep_batch_feeds_its_own_query_and_a_stale_one_is_dropped() {
    let mut m = remote_model(None);
    let _ = invoke(&mut m, "grep");
    let _ = key(&mut m, "a");
    let stale = picker(&mut m).generation();
    let _ = key(&mut m, "b");
    let current = picker(&mut m).generation();
    let batch = |generation| Msg::FarGrepLines {
        generation,
        root: "/home/u".to_string(),
        items: vec![PickerItem::grep_match("x.rs", 7, "ab")],
        failure: None,
        done: false,
    };
    assert!(update(&mut m, batch(stale)).is_empty());
    let effects = update(&mut m, batch(current));
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::PickerQuery { generation, needle, resolved: Some(items), .. }]
                if *generation == current && needle == "ab" && items.len() == 1
        ),
        "{effects:?}"
    );
    let p = picker(&mut m);
    p.apply_results(current, vec![PickerItem::grep_match("x.rs", 7, "ab")]);
    assert_eq!(
        p.selected_target(),
        Some(Picked::File {
            path: "/home/u/x.rs".to_string(),
            line: Some(7),
        })
    );
}

/// The notices the far search raised in `m`, as text.
fn notices(m: &Model) -> Vec<String> {
    m.engine
        .messages
        .entries
        .iter()
        .map(|e| e.content().iter().map(|(_, t)| t.as_str()).collect())
        .collect()
}

/// Sends a final batch carrying `failure` for each of two queries.
fn fail_twice(m: &mut Model, failure: &FarGrepFailure) {
    for c in ["a", "b"] {
        let _ = key(m, c);
        let generation = picker(m).generation();
        let _ = update(
            m,
            Msg::FarGrepLines {
                generation,
                root: "/srv".to_string(),
                items: Vec::new(),
                failure: Some(Box::new(failure.clone())),
                done: true,
            },
        );
    }
}

#[test]
fn a_far_host_with_nothing_to_search_with_says_so_once() {
    let mut m = remote_model(Some("/srv"));
    let _ = invoke(&mut m, "grep");
    let before = notices(&m).len();
    let tried = ["rg", "git", "grep"].map(str::to_owned).to_vec();
    fail_twice(&mut m, &FarGrepFailure::NoProgram(tried));
    let told = notices(&m);
    assert_eq!(told.len(), before + 1, "{told:?}");
    assert_eq!(
        told.last().map(String::as_str),
        Some("view: live grep on prod could not start a search (tried rg, git, grep)")
    );
}

#[test]
fn a_far_search_that_failed_says_so_naming_the_host_and_the_error() {
    let mut m = remote_model(Some("/srv"));
    let _ = invoke(&mut m, "grep");
    let before = notices(&m).len();
    let failure = FarGrepFailure::Failed {
        program: "rg".to_string(),
        code: 2,
        stderr: "rg: ./secret: Permission denied (os error 13)\nmore\n".to_string(),
    };
    fail_twice(&mut m, &failure);
    let told = notices(&m);
    assert_eq!(told.len(), before + 1, "{told:?}");
    assert_eq!(
        told.last().map(String::as_str),
        Some("view: live grep on prod failed: rg: ./secret: Permission denied (os error 13)")
    );

    let mut m = remote_model(Some("/srv"));
    let _ = invoke(&mut m, "grep");
    let silent = FarGrepFailure::Failed {
        program: "grep".to_string(),
        code: 2,
        stderr: String::new(),
    };
    fail_twice(&mut m, &silent);
    assert_eq!(
        notices(&m).last().map(String::as_str),
        Some("view: live grep on prod failed: grep exited 2")
    );
}

#[test]
fn closing_a_far_grep_ends_the_search_on_the_far_host() {
    let mut m = remote_model(Some("/srv"));
    let _ = invoke(&mut m, "grep");
    let _ = key(&mut m, "a");
    let effects = key(&mut m, "<Esc>");
    assert!(
        effects.iter().any(|e| matches!(e, Effect::PickerClose)),
        "{effects:?}"
    );
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::FarGrep { needle, .. }) if needle.is_empty()
        )),
        "{effects:?}"
    );
}

#[test]
fn the_preview_of_a_far_file_no_buffer_holds_is_read_on_the_far_host() {
    let mut m = remote_model(Some("/srv"));
    let _ = invoke(&mut m, "files");
    let _ = files(&mut m, "/srv", &["a.rs"], false);
    let p = picker(&mut m);
    let generation = p.generation();
    p.apply_results(generation, vec![PickerItem::new("a.rs")]);
    let (preview, path) = p.refresh_preview().expect("a selection");
    let effects = update(
        &mut m,
        Msg::PickerPreviewReply {
            generation: preview,
            path: path.clone(),
            loaded: false,
            lines: Vec::new(),
        },
    );
    assert!(!walks_this_machine(&effects), "{effects:?}");
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::FarPreviewWindow { path: p, .. }) if p == "/srv/a.rs"
        )),
        "{effects:?}"
    );
}

#[test]
fn a_local_session_keeps_its_local_sources_and_preview() {
    for (verb, expected) in [
        (
            "files",
            Source::Files {
                root: PathBuf::from("/local/cwd"),
            },
        ),
        (
            "grep",
            Source::LiveGrep {
                root: PathBuf::from("/local/cwd"),
            },
        ),
    ] {
        let mut m = local_model();
        let effects = invoke(&mut m, verb);
        assert!(
            matches!(effects.as_slice(), [Effect::PickerQuery { source, needle, resolved: None, .. }]
                if *source == expected && needle.is_empty()),
            "{verb}: {effects:?}"
        );
        let typed = key(&mut m, "q");
        assert!(
            matches!(typed.as_slice(), [Effect::PickerQuery { source, .. }] if *source == expected),
            "{verb}: {typed:?}"
        );
        let closed = key(&mut m, "<Esc>");
        assert!(
            matches!(closed.as_slice(), [Effect::PickerClose]),
            "{verb}: {closed:?}"
        );
    }
    let mut m = local_model();
    let _ = invoke(&mut m, "files");
    let p = picker(&mut m);
    let generation = p.generation();
    p.apply_results(generation, vec![PickerItem::new("a.rs")]);
    let (preview, path) = p.refresh_preview().expect("a selection");
    let effects = update(
        &mut m,
        Msg::PickerPreviewReply {
            generation: preview,
            path,
            loaded: false,
            lines: Vec::new(),
        },
    );
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::PickerPreviewFallbackWindow { .. }]
        ),
        "{effects:?}"
    );
    let mut m = local_model();
    let effects = invoke(&mut m, "buffers");
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Rpc(RpcCall::ListBuffers { .. })]
        ),
        "{effects:?}"
    );
}

/// The rows the picker shows, as plain text.
fn row_text(model: &mut Model) -> Vec<String> {
    picker(model)
        .view()
        .rows
        .iter()
        .map(|row| row.iter().map(|span| span.text.as_str()).collect())
        .collect()
}

/// The Files listing's absolute root is the root the session asks for
/// from then on, the tree's included.
#[test]
fn the_files_listing_root_is_what_the_next_session_asks_for() {
    let mut m = remote_model(Some("app/README.md"));
    let _ = invoke(&mut m, "files");
    let _ = files(&mut m, "/home/u/app", &["README.md"], false);
    assert_eq!(m.remote_root.as_deref(), Some("/home/u/app"));
    let _ = key(&mut m, "<Esc>");
    let effects = invoke(&mut m, "files");
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::ListFarFiles { root, .. }) if root == "/home/u/app"
        )),
        "{effects:?}"
    );
}

/// A Files listing of a root the far host does not have shows one row
/// naming the host and the path, with nothing to open, and an empty folder
/// shows no such row.
#[test]
fn a_missing_files_root_says_so_where_the_results_would_stand() {
    let mut m = remote_model(Some("gone"));
    let _ = invoke(&mut m, "files");
    let generation = picker(&mut m).opened_generation();
    let _ = update(
        &mut m,
        Msg::FarPickerFiles {
            generation,
            root: "/home/u/gone".to_string(),
            items: Vec::new(),
            truncated: false,
            missing: true,
        },
    );
    assert_eq!(row_text(&mut m), ["prod:/home/u/gone does not exist"]);
    assert_eq!(picker(&mut m).selected_target(), None);
    assert_eq!(picker(&mut m).view().selected, None);

    let mut empty = remote_model(Some("/srv/empty"));
    let _ = invoke(&mut empty, "files");
    let _ = files(&mut empty, "/srv/empty", &[], false);
    assert!(
        row_text(&mut empty).is_empty(),
        "{:?}",
        row_text(&mut empty)
    );
}

/// A far search of a root the far host does not have shows the same row,
/// and no notice.
#[test]
fn a_missing_grep_root_says_so_where_the_results_would_stand() {
    let mut m = remote_model(Some("/srv/gone"));
    let _ = invoke(&mut m, "grep");
    let _ = key(&mut m, "x");
    let generation = picker(&mut m).generation();
    let effects = update(
        &mut m,
        Msg::FarGrepLines {
            generation,
            root: "/srv/gone".to_string(),
            items: Vec::new(),
            failure: Some(Box::new(FarGrepFailure::Missing)),
            done: true,
        },
    );
    assert!(effects.is_empty(), "{effects:?}");
    assert_eq!(row_text(&mut m), ["prod:/srv/gone does not exist"]);
}

/// A reattach to a far session names no root, so the first Files session
/// asks for an empty one, and the folder the server answers with becomes
/// the root the next session asks for.
#[test]
fn a_files_session_with_no_named_root_takes_the_first_answer_as_its_root() {
    let mut m = remote_model(None);
    let effects = invoke(&mut m, "files");
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::ListFarFiles { root, .. }) if root.is_empty()
        )),
        "{effects:?}"
    );
    let _ = files(&mut m, "/home/u/src", &["a.rs"], false);
    assert_eq!(m.remote_root.as_deref(), Some("/home/u/src"));
    let _ = key(&mut m, "<Esc>");
    let effects = invoke(&mut m, "files");
    assert!(
        effects.iter().any(|e| matches!(
            e,
            Effect::Rpc(RpcCall::ListFarFiles { root, .. }) if root == "/home/u/src"
        )),
        "{effects:?}"
    );
}
