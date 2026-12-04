//! Creating and deleting a file on the far host, run by a local nvim
//! standing in for the far one: the chunk is the same text whichever host
//! runs it.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use view_core::msg::Msg;
use view_engine::process::{Engine, EngineConfig};
use view_engine::{DamagePump, SinkCutover};
use view_test_support::ScratchDir;

/// The base of the wait for an answer to come back.
const WAIT: Duration = Duration::from_secs(20);

/// A spawned editor with its pump running, ended on drop.
struct Live {
    engine: Engine,
    rx: Receiver<Msg>,
    _pump: (DamagePump, SinkCutover),
}

fn live() -> Live {
    let mut engine = Engine::spawn(EngineConfig::isolated()).unwrap();
    let (tx, rx) = mpsc::sync_channel(4096);
    let pump = engine.start_pump(tx);
    engine
        .handle
        .ui_attach(80, 24, view_engine::UI_EXT_OPTIONS)
        .unwrap();
    Live {
        engine,
        rx,
        _pump: pump,
    }
}

impl Live {
    fn create(&self, generation: u64, root: &Path, path: &str) -> bool {
        self.engine
            .handle
            .far_create_file(generation, root.to_str().unwrap(), path)
            .unwrap();
        self.answer(generation, |msg| match msg {
            Msg::TreeCreateFileResult { generation: g, ok } => Some((g, ok)),
            _ => None,
        })
    }

    fn delete(&self, generation: u64, root: &Path, path: &str) -> bool {
        self.engine
            .handle
            .far_delete_file(generation, root.to_str().unwrap(), path)
            .unwrap();
        self.answer(generation, |msg| match msg {
            Msg::TreeDeleteFileResult { generation: g, ok } => Some((g, ok)),
            _ => None,
        })
    }

    fn answer(&self, generation: u64, read: impl Fn(Msg) -> Option<(u64, bool)>) -> bool {
        let deadline = Instant::now() + view_test_support::host_deadline(WAIT);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left).map(&read) {
                Ok(Some((g, ok))) if g == generation => return ok,
                Ok(_) => {}
                Err(e) => panic!("no answer for generation {generation}: {e}"),
            }
        }
    }
}

fn at(root: &Path, rel: &str) -> String {
    format!("{}/{rel}", root.to_str().unwrap())
}

#[test]
fn a_far_create_makes_an_empty_file_and_refuses_what_the_local_create_does() {
    let scratch = ScratchDir::new("far-files-create").unwrap();
    let root = scratch.path().join("root");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("kept.txt"), "kept\n").unwrap();
    let outside = scratch.path().join("outside.txt");
    let live = live();

    assert!(live.create(1, &root, &at(&root, "src/new.rs")));
    assert_eq!(std::fs::read(root.join("src/new.rs")).unwrap(), b"");

    let odd = "with space 'single' \"double\".txt";
    assert!(live.create(2, &root, &at(&root, odd)));
    assert!(root.join(odd).is_file());

    assert!(!live.create(3, &root, &at(&root, "kept.txt")), "exists");
    assert_eq!(std::fs::read(root.join("kept.txt")).unwrap(), b"kept\n");

    assert!(
        !live.create(4, &root, &at(&root, "gone/new.rs")),
        "missing folder"
    );
    assert!(!root.join("gone").exists());

    assert!(
        !live.create(5, &root, &at(&root, "folder/")),
        "trailing slash"
    );
    assert!(!root.join("folder").exists());

    let climbs = at(&root, "../outside.txt");
    assert!(!live.create(6, &root, &climbs), "climbs out of the root");
    let elsewhere = outside.to_str().unwrap();
    assert!(!live.create(7, &root, elsewhere), "outside the root");
    assert!(!outside.exists());

    assert!(
        !live.create(8, Path::new(""), "/new.rs"),
        "no root resolved"
    );
}

#[test]
fn a_far_delete_removes_a_file_and_refuses_what_the_local_delete_does() {
    let scratch = ScratchDir::new("far-files-delete").unwrap();
    let root = scratch.path().join("root");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let odd = "with space 'single' \"double\".txt";
    std::fs::write(root.join(odd), "one\n").unwrap();
    std::fs::write(root.join("src/a.rs"), "one\n").unwrap();
    let outside = scratch.path().join("outside.txt");
    std::fs::write(&outside, "one\n").unwrap();
    std::os::unix::fs::symlink(root.join("src"), root.join("link")).unwrap();
    let live = live();

    assert!(live.delete(1, &root, &at(&root, odd)));
    assert!(!root.join(odd).exists());

    assert!(!live.delete(2, &root, &at(&root, odd)), "already gone");

    assert!(!live.delete(3, &root, &at(&root, "src")), "a folder");
    assert!(root.join("src/a.rs").is_file());

    assert!(live.delete(4, &root, &at(&root, "link")), "a link");
    assert!(root.join("src/a.rs").is_file(), "what it points at stays");

    assert!(!live.delete(5, &root, &at(&root, "../outside.txt")));
    assert!(!live.delete(6, &root, outside.to_str().unwrap()));
    assert!(outside.is_file());
}
