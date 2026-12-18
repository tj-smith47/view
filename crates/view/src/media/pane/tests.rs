#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

/// The picture a test run is asked for: a small tile, at the inline cap.
const VIDEO: Video = Video {
    px: (10, 10),
    fps: 12,
};

/// A libmpv the loader cannot find reads as unavailable: by the file
/// look startup makes, by the loader, and by a run, which ends at once
/// with the reason and starts no player.
#[test]
fn a_missing_libmpv_reads_as_unavailable() {
    let dir = view_test_support::ScratchDir::new("media-pane-missing").unwrap();
    let absent = ["libmpv-absent.so.9"];
    assert!(!installed_in(&[dir.path().to_path_buf()], &absent, None));
    assert!(!installed_in(
        &[dir.path().to_path_buf()],
        &absent,
        Some(b"libc.so.6\0libm.so.6\0")
    ));
    let why = libmpv::load(&absent)
        .err()
        .expect("an absent library loaded");
    assert!(why.contains("libmpv-absent.so.9"), "{why}");

    // a file of that name that is no library is found by the look and
    // refused by the loader, with its reason
    std::fs::write(dir.join("libmpv-absent.so.9"), b"not a library").unwrap();
    assert!(installed_in(&[dir.path().to_path_buf()], &absent, None));
    let broken = dir.join("libmpv-absent.so.9");
    let broken = broken.to_str().unwrap();
    assert!(libmpv::load(&[broken]).is_err());

    let (tx, rx) = mpsc::channel();
    let options = PaneOptions::SESSION.with_library(|| Err("not here".to_owned()));
    let run = start(
        3,
        vec![PathBuf::from("a.flac")],
        VIDEO,
        options,
        Box::new(move |msg| {
            let _ = tx.send(msg);
            true
        }),
    )
    .unwrap();
    let deadline = view_test_support::host_deadline(Duration::from_secs(5));
    match rx.recv_timeout(deadline) {
        Ok(Msg::MediaEnded {
            generation: 3,
            outcome: LoanOutcome::PaneUnavailable(why),
        }) => assert_eq!(why, "not here"),
        other => panic!("expected the run to end with the reason, got {other:?}"),
    }
    assert!(run.wait_done(deadline));
    assert!(
        matches!(
            rx.recv_timeout(deadline),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ),
        "a run that never started sent more than its end"
    );
}

/// Each of the tile's commands runs the mpv command a person would type
/// at mpv's own console for that key.
#[test]
fn a_command_maps_to_mpv_command_args() {
    let cases: &[(MediaCommand, &[&str])] = &[
        (MediaCommand::TogglePause, &["cycle", "pause"]),
        (
            MediaCommand::Seek { seconds: -5 },
            &["seek", "-5", "relative"],
        ),
        (
            MediaCommand::Seek { seconds: 60 },
            &["seek", "60", "relative"],
        ),
        (MediaCommand::Volume { percent: 2 }, &["add", "volume", "2"]),
        (
            MediaCommand::Volume { percent: -2 },
            &["add", "volume", "-2"],
        ),
        (MediaCommand::ToggleMute, &["cycle", "mute"]),
        (MediaCommand::Step { delta: 1 }, &["playlist-next"]),
        (MediaCommand::Step { delta: -1 }, &["playlist-prev"]),
        (
            MediaCommand::Step { delta: 3 },
            &["add", "playlist-pos", "3"],
        ),
    ];
    for &(cmd, words) in cases {
        assert_eq!(
            command_args(cmd).as_deref(),
            Some(&words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>()[..]),
            "{cmd:?}"
        );
    }
}

/// Where no PipeWire server answers, the player tries mpv's own sound
/// outputs with PipeWire left out; where one answers, mpv picks.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_host_where_no_pipewire_server_answers_skips_its_sound_output() {
    use std::ffi::OsString;
    use std::os::unix::net::UnixListener;

    let dir = view_test_support::ScratchDir::for_sockets("media-pipewire").unwrap();
    let env = |pairs: Vec<(&'static str, OsString)>| {
        move |key: &str| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.clone())
        }
    };
    let user = dir.join("user");
    let system = dir.join("system");
    std::fs::create_dir(&user).unwrap();
    std::fs::create_dir(&system).unwrap();
    let runtime = || ("XDG_RUNTIME_DIR", user.as_os_str().to_owned());
    let outputs = |pairs| audio_outputs(&[], None, &env(pairs), &system);
    let without = Some(WITHOUT_PIPEWIRE.to_owned());
    assert!(!WITHOUT_PIPEWIRE.split(',').any(|ao| ao == "pipewire"));

    // a socket file no server listens on is no server
    std::fs::write(user.join("pipewire-0"), b"").unwrap();
    assert_eq!(outputs(vec![runtime()]), without);
    std::fs::remove_file(user.join("pipewire-0")).unwrap();
    // a relative name is tried in the system folder as well, where a host
    // running PipeWire system-wide has its server
    let system_server = UnixListener::bind(system.join("pipewire-0")).unwrap();
    assert_eq!(outputs(vec![runtime()]), None);
    drop(system_server);
    std::fs::remove_file(system.join("pipewire-0")).unwrap();
    assert_eq!(outputs(vec![runtime()]), without);
    let _server = UnixListener::bind(user.join("pipewire-0")).unwrap();
    assert_eq!(outputs(vec![runtime()]), None);
    // an empty list names nothing here too, and mpv picks
    assert_eq!(
        audio_outputs(&[], Some(""), &env(vec![runtime()]), &system),
        None
    );

    let remote = |value: &str| ("PIPEWIRE_REMOTE", OsString::from(value));
    assert_eq!(
        outputs(vec![runtime(), remote("pipewire-elsewhere")]),
        without
    );
    let absolute = ("PIPEWIRE_REMOTE", user.join("pipewire-0").into_os_string());
    assert_eq!(outputs(vec![absolute]), None);
    // PipeWire's own list form names several sockets, each tried in turn
    let listed = remote(r#"[ "pipewire-0-manager", 'pipewire-0' ]"#);
    assert_eq!(outputs(vec![runtime(), listed]), None);
    let listed = remote("[pipewire-0-manager, pipewire-elsewhere]");
    assert_eq!(outputs(vec![runtime(), listed]), without);
}

/// With no `[media] audio_output` named, the player's own order decides,
/// with PipeWire left out where no PipeWire server answers.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn an_absent_audio_output_leaves_the_pipewire_rule_in_charge() {
    let dir = view_test_support::ScratchDir::for_sockets("media-ao-absent").unwrap();
    let runtime = dir.path().as_os_str().to_owned();
    let var = |key: &str| (key == "XDG_RUNTIME_DIR").then(|| runtime.clone());
    let without = Some(WITHOUT_PIPEWIRE.to_owned());
    assert_eq!(audio_outputs(&[], None, &var, dir.path()), without);
    // an empty list names nothing
    assert_eq!(audio_outputs(&[], Some(""), &var, dir.path()), without);
    // the variable is read through the config layer and nowhere here
    let named_var = |key: &str| match key {
        "XDG_RUNTIME_DIR" => Some(runtime.clone()),
        "VIEW_MEDIA_AUDIO_OUTPUT" => Some("alsa".into()),
        _ => None,
    };
    assert_eq!(audio_outputs(&[], None, &named_var, dir.path()), without);
}

/// The outputs `[media] audio_output` names are tried as the config wrote
/// them, on every platform and whatever PipeWire answers, and a run's own
/// `ao` decides alone.
#[test]
fn a_named_audio_output_is_tried_as_written() {
    let dir = view_test_support::ScratchDir::for_sockets("media-ao-named").unwrap();
    let var = |_: &str| None;
    assert_eq!(
        audio_outputs(&[], Some("alsa,null"), &var, dir.path()).as_deref(),
        Some("alsa,null")
    );
    assert_eq!(
        audio_outputs(&[("ao", "null")], Some("alsa"), &var, dir.path()),
        None
    );
}

/// A position that moves alone is reported at most once per
/// [`STATUS_PACE`], and any other change at once.
#[test]
fn a_moving_position_is_reported_at_the_status_pace() {
    let start = Instant::now();
    let mut report = Report::new(2, false);
    assert_eq!(report.ready(start), None, "nothing was heard yet");
    report.take(VOLUME, Value::Double(80.0));
    report.take(TIME_POS, Value::Double(0.1));
    let first = report.ready(start).expect("the first status");
    report.delivered(true, start);
    assert_eq!((first.volume, first.position_ms, first.count), (80, 100, 2));
    report.take(TIME_POS, Value::Double(0.2));
    let soon = start + STATUS_PACE / 2;
    assert_eq!(report.ready(soon), None, "a moved position waits");
    assert_eq!(report.due(soon), Some(STATUS_PACE / 2));
    report.take(MUTE, Value::Flag(true));
    let muted = report.ready(soon).expect("a mute goes out at once");
    report.delivered(true, soon);
    assert!(muted.muted);
    assert_eq!(muted.position_ms, 200);
    report.take(TIME_POS, Value::Double(0.3));
    let later = soon + STATUS_PACE;
    assert_eq!(report.ready(later).map(|s| s.position_ms), Some(300));
    report.delivered(true, later);
    assert_eq!(report.ready(later), None, "nothing changed since");
}

/// A status the sink did not take is offered again [`STATUS_PACE`] later,
/// though nothing changed since: a paused player sends nothing that would
/// replace it.
#[test]
fn a_status_the_sink_did_not_take_is_offered_again() {
    let start = Instant::now();
    let mut report = Report::new(1, false);
    report.take(PAUSE, Value::Flag(false));
    assert!(report.ready(start).is_some());
    report.delivered(true, start);
    report.take(PAUSE, Value::Flag(true));
    let paused = report.ready(start).expect("a pause goes out at once");
    report.delivered(false, start);
    assert_eq!(
        report.due(start),
        Some(STATUS_PACE),
        "nothing waits to retry"
    );
    let soon = start + STATUS_PACE / 2;
    assert_eq!(report.ready(soon), None, "the retry came early");
    let later = start + STATUS_PACE;
    assert_eq!(report.ready(later), Some(paused.clone()));
    report.delivered(true, later);
    assert_eq!(report.due(later), None);
    assert_eq!(
        report.ready(later),
        None,
        "a taken status was offered again"
    );
}

/// The slot hands a call to the run it names and to no other, and a stop
/// of the run it holds sends nothing back.
#[test]
fn the_slot_answers_only_the_run_it_holds() {
    let options = PaneOptions::SESSION
        .with_extra(&[("ao", "null")])
        .with_library(|| Err("absent".to_owned()));
    let slot = PlayerSlot::new(options);
    let (tx, rx) = mpsc::channel();
    let sink = move || -> Sink {
        let tx = tx.clone();
        Box::new(move |msg| {
            let _ = tx.send(msg);
            true
        })
    };
    let refused = slot.call(
        MediaCall::Start {
            generation: 9,
            paths: vec![PathBuf::from("a.flac")],
            px: (10, 10),
            fps: 12,
        },
        sink(),
    );
    assert!(refused.is_none());
    let deadline = view_test_support::host_deadline(Duration::from_secs(5));
    match rx.recv_timeout(deadline) {
        Ok(Msg::MediaEnded {
            generation: 9,
            outcome: LoanOutcome::PaneUnavailable(why),
        }) => {
            assert_eq!(why, "absent");
        }
        other => panic!("expected the run to end, got {other:?}"),
    }
    let _ = slot.call(MediaCall::Stop { generation: 8 }, sink());
    assert!(
        slot.run.lock().unwrap().is_some(),
        "a stop for another run took this one"
    );
    let _ = slot.call(
        MediaCall::Resize {
            generation: 9,
            px: (10, 10),
            fps: 3,
        },
        sink(),
    );
    let fps = slot
        .run
        .lock()
        .unwrap()
        .as_ref()
        .map(|run| run.shared.fps.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(fps, Some(3), "the run kept its starting frame rate");
    let _ = slot.call(MediaCall::Stop { generation: 9 }, sink());
    assert!(slot.run.lock().unwrap().is_none());
    assert!(rx.try_recv().is_err(), "a stop answered");
}

use super::libmpv::stand_in::{self, Script};

const STAND_IN: PaneOptions = PaneOptions::SESSION.with_library(stand_in::library);

fn bound() -> Duration {
    view_test_support::host_deadline(Duration::from_secs(5))
}

fn forward(tx: &mpsc::Sender<Msg>) -> Sink {
    let tx = tx.clone();
    Box::new(move |msg| {
        let _ = tx.send(msg);
        true
    })
}

fn start_in(slot: &PlayerSlot, generation: u64, tx: &mpsc::Sender<Msg>) {
    let refused = slot.call(
        MediaCall::Start {
            generation,
            paths: vec![PathBuf::from("a.flac")],
            px: (10, 10),
            fps: 12,
        },
        forward(tx),
    );
    assert!(refused.is_none());
}

fn waited_once(script: &Script) -> bool {
    script.waits > 0
}

fn pause_sets(script: &Script) -> Vec<String> {
    script
        .commands
        .iter()
        .filter(|words| words[..2] == ["set", "pause"])
        .map(|words| words[2].clone())
        .collect()
}

/// A hold reads `pause` from the player when it is asked for: music the
/// person paused a moment ago, before the player reported it, stays
/// paused through the suspend and after it.
#[test]
fn a_hold_reads_the_pause_the_player_has() {
    let _serial = stand_in::serial(Script::default());
    let slot = PlayerSlot::new(STAND_IN);
    let (tx, _rx) = mpsc::channel();
    start_in(&slot, 1, &tx);
    assert!(stand_in::until(bound(), waited_once));
    stand_in::with(|script| script.paused = true);
    assert!(
        !slot.hold_for_suspend(),
        "a hold paused music already paused"
    );
    slot.resume_after_suspend();
    slot.stop_bounded();
    assert!(stand_in::until(bound(), |s| s.destroyed == 1));
    assert_eq!(stand_in::with(|s| pause_sets(s)), Vec::<String>::new());
}

/// Space and then `<C-z>` at once: the hold comes after the pause in the
/// order they were typed, so it finds the music paused and leaves it so.
#[test]
fn a_hold_after_a_pause_key_leaves_the_music_paused() {
    let _serial = stand_in::serial(Script::default());
    let slot = PlayerSlot::new(STAND_IN);
    let (tx, _rx) = mpsc::channel();
    start_in(&slot, 1, &tx);
    assert!(stand_in::until(bound(), waited_once));
    let _ = slot.call(
        MediaCall::Command {
            generation: 1,
            cmd: MediaCommand::TogglePause,
        },
        forward(&tx),
    );
    let _ = slot.hold_for_suspend();
    slot.resume_after_suspend();
    slot.stop_bounded();
    assert!(stand_in::until(bound(), |s| s.destroyed == 1));
    assert!(stand_in::with(|s| s.paused), "the music played on");
}

/// A hold pauses playing music and the resume plays it again; a player
/// that does not answer the hold within its bound does not keep the
/// suspend waiting, and the resume still plays again what the hold
/// paused once the player got to it.
#[test]
fn a_hold_pauses_within_its_bound_and_the_resume_plays_again() {
    let _serial = stand_in::serial(Script::default());
    let slot: &'static PlayerSlot = Box::leak(Box::new(PlayerSlot::new(STAND_IN)));
    let (tx, _rx) = mpsc::channel();
    start_in(slot, 1, &tx);
    assert!(stand_in::until(bound(), waited_once));
    assert!(slot.hold_for_suspend());
    slot.resume_after_suspend();
    // the resume has returned, and not only reached the player, before the
    // commands hang: one caught between the two would hang in its place
    assert!(stand_in::until(bound(), |s| pause_sets(s) == ["yes", "no"]
        && s.returned == s.commands.len()));

    // a player stuck in a command answers no hold
    stand_in::with(|script| script.hang_commands = true);
    let _ = slot.call(
        MediaCall::Command {
            generation: 1,
            cmd: MediaCommand::ToggleMute,
        },
        forward(&tx),
    );
    assert!(stand_in::until(bound(), |s| s.commands.last()
        == Some(&vec!["cycle".to_owned(), "mute".to_owned()])));
    let (held_tx, held) = mpsc::channel();
    std::thread::spawn(move || {
        let asked = Instant::now();
        let paused = slot.hold_for_suspend();
        let _ = held_tx.send((paused, asked.elapsed()));
    });
    let answer = held.recv_timeout(bound());
    stand_in::with(|script| script.hang_commands = false);
    let (paused, waited) = answer.expect("the hold waited on a stuck player");
    assert!(!paused);
    assert!(waited < bound(), "the hold took {waited:?}");
    slot.resume_after_suspend();
    assert!(stand_in::until(bound(), |s| pause_sets(s) == ["yes", "no", "yes", "no"]));
    slot.stop_bounded();
    assert!(stand_in::until(bound(), |s| s.destroyed == 1));
}

/// The player is told to read no config before any other option and
/// before it initializes, and is never told to read one. Every forced
/// option is set ahead of the initialize as well.
#[test]
fn the_player_reads_no_config_and_is_told_so_before_it_initializes() {
    let _serial = stand_in::serial(Script {
        hang_init: true,
        ..Script::default()
    });
    let slot: &'static PlayerSlot = Box::leak(Box::new(PlayerSlot::new(STAND_IN)));
    let (tx, _rx) = mpsc::channel();
    start_in(slot, 1, &tx);
    let set = |script: &Script| {
        FORCED
            .iter()
            .chain(CONTAINED)
            .all(|&(name, value)| script.options.iter().any(|(n, v)| n == name && v == value))
    };
    assert!(stand_in::until(bound(), set));
    let (before, initialized) = stand_in::with(|s| (s.options.clone(), s.initialized));
    assert!(!initialized, "the player initialized before {before:?}");
    assert_eq!(
        before.first(),
        Some(&("config".to_owned(), "no".to_owned())),
        "{before:?}"
    );
    stand_in::with(|script| script.hang_init = false);
    assert!(stand_in::until(bound(), waited_once));
    let all = stand_in::with(|s| s.options.clone());
    assert!(
        all.iter()
            .filter(|(name, _)| name == "config")
            .all(|(_, v)| v == "no"),
        "{all:?}"
    );
    slot.stop_bounded();
    assert!(stand_in::until(bound(), |s| s.destroyed == 1));
}

/// The player reads which sound output it opened. A run whose player fell
/// back to the null output, which neither the forced options nor the
/// caller asked for, reports that it plays without sound; a run told to use
/// the null output reports nothing of the kind.
#[test]
fn a_null_sound_output_nobody_asked_for_reads_as_silent() {
    const NULL: &[(&str, &str)] = &[("ao", "null")];
    for (options, silent) in [(STAND_IN, true), (STAND_IN.with_extra(NULL), false)] {
        let _serial = stand_in::serial(Script {
            ao: Some(c"null"),
            ..Script::default()
        });
        let slot = PlayerSlot::new(options);
        let (tx, rx) = mpsc::channel();
        start_in(&slot, 1, &tx);
        let status = loop {
            match rx.recv_timeout(bound()) {
                Ok(Msg::MediaStatus { status, .. }) => break status,
                Ok(_) => {}
                Err(err) => panic!("silent {silent}: no status came: {err}"),
            }
        };
        assert!(
            stand_in::with(|s| s.observed.iter().any(|(name, _)| name == "current-ao")),
            "the sound output is not read"
        );
        assert_eq!(status.silent, silent, "{status:?}");
        slot.stop_bounded();
        assert!(stand_in::until(bound(), |s| s.destroyed == 1));
    }
}

/// Nothing reaches the player from another thread before it is set up:
/// a hold asked for while it initializes waits for it in the order.
#[test]
fn nothing_reaches_a_player_before_it_is_initialized() {
    let _serial = stand_in::serial(Script {
        hang_init: true,
        ..Script::default()
    });
    let slot = PlayerSlot::new(STAND_IN);
    let (tx, rx) = mpsc::channel();
    start_in(&slot, 1, &tx);
    assert!(stand_in::until(bound(), |s| s
        .options
        .iter()
        .any(|(name, _)| name == "config")));
    let (held_tx, held) = mpsc::channel();
    let slot: &'static PlayerSlot = Box::leak(Box::new(slot));
    std::thread::spawn(move || {
        let _ = held_tx.send(slot.hold_for_suspend());
    });
    let answer = held.recv_timeout(bound());
    stand_in::with(|script| script.hang_init = false);
    assert_eq!(answer, Ok(false), "a hold reached a player still starting");
    assert!(stand_in::until(bound(), waited_once));
    assert_eq!(stand_in::with(|s| s.before_init), 0);

    // a run stopped while its player starts plays nothing and says
    // nothing
    stand_in::with(|script| script.hang_init = true);
    start_in(slot, 2, &tx);
    assert!(stand_in::until(bound(), |s| !s.initialized && s.destroyed == 1));
    let _ = slot.call(MediaCall::Stop { generation: 2 }, forward(&tx));
    let waits = stand_in::with(|s| s.waits);
    stand_in::with(|script| script.hang_init = false);
    assert!(stand_in::until(bound(), |s| s.destroyed == 2));
    assert_eq!(
        stand_in::with(|s| s.waits),
        waits,
        "a stopped run waited on its player"
    );
    assert!(
        rx.try_iter()
            .all(|msg| !matches!(msg, Msg::MediaEnded { generation: 2, .. })),
        "a stopped run said it ended"
    );
}

/// Quitting while a player plays waits [`STOP_BOUND`] for it and no
/// longer, even when the player hangs on its way out.
#[test]
fn quitting_waits_the_bound_for_a_player_that_hangs() {
    let _serial = stand_in::serial(Script {
        hang_destroy: true,
        ticking: true,
        ..Script::default()
    });
    let slot = PlayerSlot::new(STAND_IN);
    let (tx, _rx) = mpsc::channel();
    start_in(&slot, 1, &tx);
    assert!(stand_in::until(bound(), waited_once));
    let quit_at = Instant::now();
    slot.stop_bounded();
    let quit_took = quit_at.elapsed();
    let destroyed = stand_in::with(|s| s.destroyed);
    stand_in::with(|script| script.hang_destroy = false);
    assert_eq!(destroyed, 0, "the player was gone before the quit returned");
    assert!(quit_took >= STOP_BOUND, "the quit waited {quit_took:?}");
    assert!(quit_took < bound(), "the quit waited {quit_took:?}");
    assert!(stand_in::until(bound(), |s| s.destroyed == 1));
}

/// A run whose worker panics ends with a reason, and its player is
/// destroyed.
#[test]
fn a_panicking_run_ends_with_a_reason() {
    let _serial = stand_in::serial(Script {
        ticking: true,
        ..Script::default()
    });
    let (tx, rx) = mpsc::channel();
    let run = start(
        5,
        vec![PathBuf::from("a.flac")],
        VIDEO,
        STAND_IN,
        Box::new(move |msg| {
            assert!(!matches!(msg, Msg::MediaStatus { .. }), "a status");
            let _ = tx.send(msg);
            true
        }),
    )
    .unwrap();
    match rx.recv_timeout(bound()) {
        Ok(Msg::MediaEnded {
            generation: 5,
            outcome: LoanOutcome::PlayerFailed(why),
        }) => assert_eq!(why, "the player stopped unexpectedly"),
        other => panic!("expected the run to end with a reason, got {other:?}"),
    }
    assert!(run.wait_done(bound()));
    assert_eq!(stand_in::with(|s| s.destroyed), 1);
}

/// Once a run is stopped, nothing of it reaches the sink: a message from a
/// run whose stop has returned is never handed over, whether the run was
/// replaced or stopped alone.
#[test]
fn nothing_of_a_run_arrives_after_its_stop_returns() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let _serial = stand_in::serial(Script {
        ticking: true,
        ..Script::default()
    });
    let slot = PlayerSlot::new(STAND_IN);
    let (tx, rx) = mpsc::channel();
    let stopped_through = Arc::new(AtomicU64::new(0));
    let late = Arc::new(Mutex::new(Vec::new()));
    let sink = || -> Sink {
        let (tx, stopped_through, late) =
            (tx.clone(), Arc::clone(&stopped_through), Arc::clone(&late));
        Box::new(move |msg| {
            if let Msg::MediaStatus { generation, .. } | Msg::MediaEnded { generation, .. } = &msg {
                if *generation <= stopped_through.load(Ordering::SeqCst) {
                    late.lock().unwrap().push(msg.clone());
                }
            }
            let _ = tx.send(msg);
            true
        })
    };
    let start = |generation| {
        let call = MediaCall::Start {
            generation,
            paths: vec![PathBuf::from("a.flac")],
            px: (10, 10),
            fps: 12,
        };
        assert!(slot.call(call, sink()).is_none());
    };
    let playing = |generation| loop {
        match rx.recv_timeout(bound()) {
            Ok(Msg::MediaStatus {
                generation: got, ..
            }) if got == generation => return,
            Ok(_) => {}
            Err(err) => panic!("run {generation} never played: {err:?}"),
        }
    };
    for round in 0..20 {
        let old = 2 * round + 1;
        start(old);
        playing(old);
        start(old + 1);
        stopped_through.store(old, Ordering::SeqCst);
        playing(old + 1);
        slot.stop_bounded();
        stopped_through.store(old + 1, Ordering::SeqCst);
    }
    assert!(stand_in::until(bound(), |s| s.created == s.destroyed));
    let late = late.lock().unwrap();
    assert!(late.is_empty(), "after their stop: {late:?}");
}

/// A player that has the terminal on after the forced options are set
/// again ends the run with the reason, before it plays.
#[test]
fn a_terminal_left_on_ends_the_run() {
    let _serial = stand_in::serial(Script {
        terminal: true,
        ..Script::default()
    });
    let (tx, rx) = mpsc::channel();
    let run = start(
        6,
        vec![PathBuf::from("a.flac")],
        VIDEO,
        STAND_IN,
        forward(&tx),
    )
    .unwrap();
    match rx.recv_timeout(bound()) {
        Ok(Msg::MediaEnded {
            generation: 6,
            outcome: LoanOutcome::PlayerFailed(why),
        }) => assert!(why.contains("terminal"), "{why}"),
        other => panic!("expected the run to end with the reason, got {other:?}"),
    }
    assert!(run.wait_done(bound()));
    let loaded = stand_in::with(|s| s.commands.iter().any(|w| w[0] == "loadfile"));
    assert!(!loaded, "a player with the terminal on loaded a file");
}

/// A render tick draws the frame at the pixels it is asked for, sets every
/// pixel's alpha, numbers it on the run's one stream, and draws into a
/// buffer a frame let go of earlier, never into one still held.
#[test]
fn a_render_tick_builds_a_live_frame_at_tile_pixels() {
    let mut frames = render::Frames::new(77);
    let mut drawn = Vec::new();
    let mut draw = |width: u32, height: u32, rgba: &mut [u8]| -> Result<(), String> {
        drawn.push((width, height, rgba.len()));
        for (at, byte) in rgba.iter_mut().enumerate() {
            *byte = if at % 4 == 3 { 0 } else { at as u8 };
        }
        Ok(())
    };
    let first = frames.build((8, 6), &mut draw).expect("a frame");
    assert_eq!((first.stream, first.seq), (77, 1));
    assert_eq!((first.image.width, first.image.height), (8, 6));
    assert_eq!(first.image.rgba.len(), 8 * 6 * 4);
    assert!(first
        .image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .all(|px| px[3] == 255));
    assert_eq!(first.image.rgba[5], 5);
    let held = Arc::clone(&first.image.rgba);
    drop(first);

    let mut seqs = Vec::new();
    for _ in 0..render::RING {
        let frame = frames.build((4, 2), &mut draw).expect("a frame");
        assert!(
            !Arc::ptr_eq(&frame.image.rgba, &held),
            "a held frame was drawn over"
        );
        seqs.push(frame.seq);
    }
    assert_eq!(
        seqs,
        (2..=u64::try_from(render::RING).unwrap() + 1).collect::<Vec<_>>()
    );
    assert_eq!(held.len(), 8 * 6 * 4, "a held frame changed");
    drop(held);
    let mut last = None;
    for _ in 0..render::RING {
        last = frames.build((4, 2), &mut draw);
    }
    let last = last.expect("a frame");
    assert_eq!(last.image.rgba.len(), 4 * 2 * 4);
    assert!(
        frames.build((0, 2), &mut draw).is_none(),
        "an empty tile drew"
    );
    assert!(
        frames
            .build((3, 3), |_, _, _| Err("refused".to_owned()))
            .is_none(),
        "a refused draw sent a frame"
    );
    assert_eq!(drawn.last().map(|d| (d.0, d.1)), Some((4, 2)));
}

/// Frames that come faster than the cap are taken without being drawn,
/// and the newest of them is drawn once the cap allows; a quiet player
/// draws nothing more.
#[test]
fn frames_above_the_cap_are_dropped_latest_wins() {
    use render::Pace;
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let mut pacer = render::Pacer::new(10);
    assert_eq!(pacer.take(true, false, t0), Pace::Render);
    assert_eq!(pacer.wait(t0), None, "a drawn frame left one waiting");
    assert_eq!(pacer.take(true, false, ms(30)), Pace::Skip);
    assert_eq!(pacer.take(true, false, ms(60)), Pace::Skip);
    assert_eq!(pacer.wait(ms(60)), Some(Duration::from_millis(40)));
    assert_eq!(
        pacer.take(false, false, ms(80)),
        Pace::Idle,
        "drawn before the cap"
    );
    assert_eq!(
        pacer.take(false, false, ms(100)),
        Pace::Render,
        "the newest never drew"
    );
    assert_eq!(pacer.take(false, false, ms(150)), Pace::Idle);
    assert_eq!(pacer.wait(ms(150)), None);
    assert_eq!(
        pacer.take(true, false, ms(250)),
        Pace::Render,
        "a frame after a quiet spell waited"
    );
}

/// A pacer told a lower rate holds the next frame to it, counted from the
/// frame it drew last.
#[test]
fn a_retuned_pacer_holds_frames_to_its_new_rate() {
    use render::Pace;
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let mut pacer = render::Pacer::new(10);
    assert_eq!(pacer.take(true, false, t0), Pace::Render);
    pacer.retune(2);
    assert_eq!(pacer.take(true, false, ms(150)), Pace::Skip);
    assert_eq!(pacer.wait(ms(150)), Some(Duration::from_millis(350)));
    assert_eq!(pacer.take(false, false, ms(500)), Pace::Render);
    pacer.retune(10);
    assert_eq!(pacer.take(true, false, ms(600)), Pace::Render);
}

/// A frame the loop's channel refused is drawn and sent again once the
/// cap allows, though the player has no new frame: a paused video's one
/// frame is never lost to a full channel.
#[test]
fn a_refused_frame_is_drawn_again_at_the_cap() {
    use render::Pace;
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let mut pacer = render::Pacer::new(10);
    assert_eq!(pacer.take(true, false, t0), Pace::Render);
    pacer.refused();
    assert_eq!(pacer.wait(t0), Some(Duration::from_millis(100)));
    assert_eq!(pacer.take(false, false, ms(50)), Pace::Idle);
    assert_eq!(pacer.take(false, false, ms(100)), Pace::Render);
    assert_eq!(pacer.wait(ms(100)), None, "a sent frame was drawn again");
}

/// A redraw asked for before the player has a frame draws nothing, so the
/// tile never shows a black frame ahead of the first picture; once a frame
/// came, a redraw draws it again.
#[test]
fn a_redraw_before_the_first_frame_draws_nothing() {
    use render::Pace;
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let mut pacer = render::Pacer::new(10);
    assert_eq!(pacer.take(false, true, t0), Pace::Idle);
    assert_eq!(pacer.wait(t0), None);
    assert_eq!(pacer.take(true, false, ms(10)), Pace::Render);
    assert_eq!(pacer.take(false, true, ms(200)), Pace::Render);
}

/// The memory a frame is drawn into starts on a 64-byte boundary and each
/// of its rows on one too, whatever the frame's width, and a frame read
/// back from it is the frame's own pixels, packed.
#[test]
fn frames_are_drawn_into_aligned_rows() {
    let mut target = super::super::libmpv::SwTarget::default();
    for width in [1u32, 15, 16, 17, 77] {
        let (stride, rows) = target.rows(width, 3).expect("a target");
        assert_eq!(stride % 64, 0, "{width}");
        assert!(stride >= width as usize * 4, "{width}");
        assert_eq!(rows.as_ptr().align_offset(64), 0, "{width}");
        assert_eq!(rows.len(), stride * 3);
        for (at, byte) in rows.iter_mut().enumerate() {
            *byte = (at % stride) as u8;
        }
        let mut packed = vec![0; width as usize * 4 * 3];
        target.copy_into(width, 3, &mut packed);
        let row: Vec<u8> = (0..width as usize * 4).map(|at| at as u8).collect();
        assert_eq!(packed, row.repeat(3), "{width}");
    }
    assert!(target.rows(0, 3).is_none());
}
