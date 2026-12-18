#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use view_test_support::ScratchDir;

use super::writes::Writes;
use super::{mouse, profile, scroll, size_commands, Geometry};
use view_core::msg::BrowserScroll;

/// The `x` and `y` a mouse command puts the pointer at.
fn point(geometry: Geometry, cell: (u16, u16)) -> (f64, f64) {
    let (command, _) = mouse(geometry, cell, "left", "press").unwrap();
    (
        command.params["x"].as_f64().unwrap(),
        command.params["y"].as_f64().unwrap(),
    )
}

fn close(got: (f64, f64), want: (f64, f64)) -> bool {
    (got.0 - want.0).abs() < 1e-9 && (got.1 - want.1).abs() < 1e-9
}

#[test]
fn a_cell_lands_at_its_centre_when_the_pixels_do_not_divide_evenly() {
    let geometry = Geometry {
        page: (1357, 678),
        frame: (136, 68),
        cells: (160, 40),
    };
    let centre = |col: u16, row: u16| {
        (
            (f64::from(col) + 0.5) * 1357.0 / 160.0,
            (f64::from(row) + 0.5) * 678.0 / 40.0,
        )
    };
    for (col, row) in [(0, 0), (159, 0), (0, 39), (159, 39)] {
        let got = point(geometry, (col, row));
        assert!(close(got, centre(col, row)), "({col}, {row}): {got:?}");
    }
    let last = point(geometry, (159, 39));
    assert!(last.0 > 1350.0 && last.0 < 1357.0, "{last:?}");
    assert!(last.1 > 669.0 && last.1 < 678.0, "{last:?}");
    let past = point(geometry, (500, 500));
    assert!(
        close(past, centre(159, 39)),
        "a cell past the page: {past:?}"
    );
}

#[test]
fn a_tile_with_no_size_sends_no_pointer_command() {
    for (px, cells) in [
        ((0, 0), (0, 0)),
        ((800, 600), (0, 30)),
        ((0, 600), (80, 30)),
    ] {
        let geometry = Geometry {
            page: px,
            frame: px,
            cells,
        };
        assert!(mouse(geometry, (0, 0), "left", "press").is_none());
        assert!(scroll(geometry, BrowserScroll::Lines(1), None).is_none());
        assert!(scroll(geometry, BrowserScroll::Lines(1), Some((3, 3))).is_none());
    }
}

#[test]
fn only_a_move_is_marked_replaceable() {
    let geometry = Geometry {
        page: (800, 600),
        frame: (80, 60),
        cells: (80, 30),
    };
    for (button, action, moved) in [
        ("move", "move", true),
        ("left", "drag", true),
        ("left", "press", false),
        ("left", "release", false),
    ] {
        assert_eq!(
            mouse(geometry, (1, 1), button, action).unwrap().1,
            moved,
            "{button} {action}"
        );
    }
}

fn drain(writes: &Writes) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    // a closing push marks the end, since `next` waits on an empty queue
    assert!(writes.push(b"end".to_vec(), false));
    while let Some(bytes) = writes.next() {
        if bytes == b"end" {
            break;
        }
        out.push(bytes);
    }
    out
}

#[test]
fn a_waiting_move_is_replaced_and_nothing_else_moves() {
    let writes = Writes::default();
    assert!(
        !writes.push(b"early".to_vec(), false),
        "a closed queue took a write"
    );
    writes.open();
    for (bytes, replaceable) in [
        ("move1", true),
        ("move2", true),
        ("press", false),
        ("move3", true),
        ("move4", true),
        ("wheel", false),
        ("release", false),
        ("move5", true),
    ] {
        assert!(writes.push(bytes.as_bytes().to_vec(), replaceable));
    }
    let sent: Vec<String> = drain(&writes)
        .into_iter()
        .map(|bytes| String::from_utf8(bytes).unwrap())
        .collect();
    assert_eq!(
        sent,
        ["move2", "press", "move4", "wheel", "release", "move5"]
    );
    assert!(writes.push(b"move6".to_vec(), true));
    writes.close();
    assert!(
        writes.next().is_none(),
        "a closed queue still hands out writes"
    );
}

#[test]
fn a_name_already_taken_is_passed_over() {
    let dir = ScratchDir::new("browser-names").unwrap();
    std::fs::create_dir(dir.join("run-taken")).unwrap();
    let mut names = ["run-taken", "run-free"].into_iter();
    let made = profile::new_dir(dir.path(), || names.next().unwrap().to_owned()).unwrap();
    assert_eq!(made, dir.join("run-free"));
    let always_taken = profile::new_dir(dir.path(), || "run-taken".to_owned());
    assert_eq!(
        always_taken.unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
}

#[test]
fn a_kept_profile_is_used_only_as_a_folder_this_user_owns() {
    assert!(profile::usable_profile(true, 1000, 1000));
    assert!(
        !profile::usable_profile(true, 0, 1000),
        "another user's folder"
    );
    assert!(
        !profile::usable_profile(false, 1000, 1000),
        "a link or a file"
    );
}

/// The kept profile is one browser's at a time: a run waits for the one
/// before it to let go, starts once it has, and gives up while it holds on.
#[test]
fn the_kept_profile_waits_for_the_browser_before_it() {
    let dir = ScratchDir::new("browser-kept-wait").unwrap();
    let mut before = Some(profile::Profile::make(dir.path(), true, &mut |_| true).unwrap());
    let held = profile::Profile::make(dir.path(), true, &mut |_| false);
    assert!(
        held.as_ref().is_err_and(|why| why.contains("in use")),
        "a second browser was handed a profile in use: {:?}",
        held.as_ref().err()
    );
    let mut waits = 0;
    let after = profile::Profile::make(dir.path(), true, &mut |_| {
        waits += 1;
        if let Some(before) = before.take() {
            before.finish();
        }
        true
    });
    assert!(after.is_ok(), "{:?}", after.as_ref().err());
    // a child another test forks holds a copy of the lock until it execs,
    // so the tries after the release are counted by the host
    assert!(waits >= 1, "the profile in use was not waited for");
    assert!(dir.join("profile").is_dir(), "the kept profile was removed");
}

/// Makes the run folder `name` under `root`, its lock file free.
fn run_folder(root: &Path, name: &str) -> std::path::PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(dir.join("Default")).unwrap();
    std::fs::write(dir.join("view.lock"), b"").unwrap();
    dir
}

#[test]
fn the_sweep_removes_only_run_folders_no_view_holds() {
    let dir = ScratchDir::new("browser-sweep").unwrap();
    let held = run_folder(dir.path(), "run-held");
    let lock = std::fs::File::open(held.join("view.lock")).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    let free = run_folder(dir.path(), "run-free");
    let young = dir.join("run-young");
    std::fs::create_dir(&young).unwrap();
    let old = dir.join("run-old");
    std::fs::create_dir(&old).unwrap();
    let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::open(&old)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    let notes = run_folder(dir.path(), "notes");
    let elsewhere = ScratchDir::new("browser-sweep-target").unwrap();
    let target = run_folder(elsewhere.path(), "kept");
    let link = dir.join("run-x");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    profile::sweep(dir.path());

    assert!(held.is_dir(), "a folder a running view holds was removed");
    assert!(!free.exists(), "a folder whose lock is free was kept");
    assert!(young.is_dir(), "a folder being made was removed");
    assert!(!old.exists(), "an old folder with no lock file was kept");
    assert!(notes.is_dir(), "a folder that is no run folder was removed");
    assert!(target.join("Default").is_dir(), "the sweep followed a link");
    assert!(link.symlink_metadata().is_ok(), "the link was removed");
    drop(lock);
}

#[test]
fn the_page_is_laid_out_at_its_own_size_and_frames_are_limited_to_the_tiles() {
    // a terminal without pictures: an 80 by 24 cell tile draws 80 by 48
    // half-block pixels over a page laid out at 800 by 480
    let geometry = Geometry {
        page: (800, 480),
        frame: (80, 48),
        cells: (80, 24),
    };
    let [metrics, screencast] = size_commands(geometry);
    assert_eq!(metrics.method, "Emulation.setDeviceMetricsOverride");
    assert_eq!(
        (&metrics.params["width"], &metrics.params["height"]),
        (&800.into(), &480.into())
    );
    assert_eq!(screencast.method, "Page.startScreencast");
    assert_eq!(
        (
            &screencast.params["maxWidth"],
            &screencast.params["maxHeight"]
        ),
        (&80.into(), &48.into())
    );
    // a cell maps into the page's pixels, never the frame's
    assert!(close(point(geometry, (40, 12)), (405.0, 250.0)));
    let wheel = scroll(geometry, BrowserScroll::HalfPages(1), None).unwrap();
    assert_eq!(wheel.params["deltaY"].as_f64(), Some(240.0));
    assert_eq!(
        (wheel.params["x"].as_f64(), wheel.params["y"].as_f64()),
        (Some(405.0), Some(250.0))
    );
}
