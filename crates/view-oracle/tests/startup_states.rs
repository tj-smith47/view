//! The start the user sees: one screen, not two. The first frame view
//! draws a window's buffer text into must be the frame nvim's own TUI
//! first draws, and every screen nvim never showed must never reach the
//! terminal.
//!
//! What an editor draws while it sources depends on who is attached, and
//! on whether anyone is: view externalizes the cmdline, the messages and
//! the popupmenu, which a config can read and answer -- the user's does,
//! through noice's notification about exactly that, which nvim-notify
//! animates and the animation redraws. A TUI attach sets none of those,
//! gets no notification, and draws nothing before `VimEnter`. view attaches
//! after `VimEnter` and so is sent nothing to draw at all. The fixture
//! config here is that mechanism reduced to its two moving parts.
//!
//! Both sessions run under the same planted config, so nvim is the
//! reference rather than a second claim: the assertion is that the buffer
//! the config leaves behind on `VimEnter` never reaches either terminal.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use view_oracle::PtySession;

const COLS: u16 = 80;
const ROWS: u16 = 24;

/// What one wait may take on an idle host, before the load this run started
/// under widens it. A cold `view` spawn is the slow part; a healthy session
/// reaches its first frame in a fraction of this.
const BUDGET: Duration = Duration::from_secs(20);

/// The startup buffer's text, which the config replaces on `VimEnter`. On
/// the terminal it is proof of a frame drawn before the config finished
/// opening its windows -- the screen nvim's own TUI never writes.
const PRE_VIM_ENTER: &str = "PREVIMENTERBUFFER";

/// The scratch buffer the config's `VimEnter` autocommand opens in a
/// vsplit, and the window beside it: together, the first screen either
/// editor is allowed to show.
const SPLIT: &str = "POSTVIMENTERSPLIT";
const BESIDE_THE_SPLIT: &str = "POSTVIMENTERLEFT";

/// A session recording every byte from its own spawn, under the planted
/// config.
///
/// Recording is armed before anything drains, which is what makes the
/// stream complete: `PtySession` records from the next drain onward, and
/// the first frame is written long before the first `wait_for`.
fn recording(cmd: portable_pty::CommandBuilder) -> PtySession {
    let mut session = PtySession::spawn_configured(cmd, COLS, ROWS)
        .expect("PtySession::spawn_configured against the editor under test");
    session.record_raw_output();
    session
}

/// Writes a `view.toml` under `home` with each named `[native]` feature
/// switched off, `[engine] single_grid` as asked, and every other setting
/// left at its default.
///
/// The permutations this pin walks are the ones a noice / nvim-notify user
/// reaches: what a session leaves with nvim decides where a startup prompt
/// or error is *drawn*, and the pin has to cover every way that lands --
/// including `single_grid = true`, where nvim places no message grid and
/// composites its message area into the last row of grid 1.
fn plant_native_off(home: &std::path::Path, off: &[&str], single_grid: bool) {
    let dir = common::xdg_home(home, "XDG_CONFIG_HOME").join("view");
    std::fs::create_dir_all(&dir).expect("the isolated config home must be creatable");
    let mut text = String::from("[native]\n");
    for feature in off {
        text.push_str(feature);
        text.push_str(" = false\n");
    }
    if single_grid {
        text.push_str("\n[engine]\nsingle_grid = true\n");
    }
    std::fs::write(dir.join("view.toml"), text).expect("the isolated view.toml must be writable");
}

/// The `view` under test, on its `[native]` defaults -- the surfaces the
/// externalized attach takes are the whole reason this startup differs from
/// a TUI's.
fn view_session(home: &std::path::Path) -> PtySession {
    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    common::isolate_xdg_first_launch(&mut cmd, home);
    recording(cmd)
}

/// The pinned `nvim` under the same config, drawing its own screen: the
/// reference the bar is stated against.
fn nvim_session(home: &std::path::Path) -> PtySession {
    recording(common::reference_nvim(home))
}

/// Waits for the whole post-`VimEnter` layout -- both windows -- and
/// answers everything the session wrote up to that point.
///
/// Read off the parsed screen rather than the stream, because a frame is
/// written as damage: the scratch buffer's text replaces the startup
/// buffer's in the same column, and the columns those two share are not
/// re-sent. The screen is where "this layout is showing" is a fact; the
/// stream below is only asked what was never sent at all.
fn until_the_split(session: &mut PtySession, who: &str) -> Vec<u8> {
    for needle in [SPLIT, BESIDE_THE_SPLIT] {
        assert!(
            session.wait_for(needle, view_test_support::host_deadline(BUDGET)),
            "{who} never showed {needle}, so this config did not open the \
             layout the pin is about; screen:\n{}",
            session.screen()
        );
    }
    session.raw_output().to_vec()
}

/// Whether `needle` was ever written to the terminal.
fn wrote(stream: &[u8], needle: &str) -> bool {
    stream
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// The pin: the buffer a startup shows before its config has opened its
/// windows never reaches the terminal, at either editor.
///
/// The count of screens is what this reads, in the one form that cannot
/// race a sampler: a screen never written is a screen never counted, so the
/// stream carrying the post-`VimEnter` layout and not the buffer before it
/// is a start of exactly two states -- the blank one and the finished one.
///
/// Disconfirm: moving `Model::takes_attach` off the `VimEnter` follow-up
/// and back ahead of the child's own startup puts `PREVIMENTERBUFFER` into
/// view's stream while nvim's stays clean.
#[test]
fn the_buffer_before_vim_enter_reaches_neither_editors_terminal() {
    let view_paths = common::ScratchPaths::new("startup-states-view");
    let nvim_paths = common::ScratchPaths::new("startup-states-nvim");
    common::plant_nvim_config(&view_paths.isolated_home, "startup-states");
    common::plant_nvim_config(&nvim_paths.isolated_home, "startup-states");

    let mut under_test = view_session(&view_paths.isolated_home);
    let mut reference = nvim_session(&nvim_paths.isolated_home);

    let view_stream = until_the_split(&mut under_test, "view");
    let nvim_stream = until_the_split(&mut reference, "nvim");

    assert!(
        !wrote(&nvim_stream, PRE_VIM_ENTER),
        "nvim drew the pre-VimEnter buffer, so it is not the reference this \
         pin claims: the fixture's redraw is reaching a TUI attach"
    );
    assert!(
        !wrote(&view_stream, PRE_VIM_ENTER),
        "view wrote a screen nvim never showed -- the buffer its config \
         replaced on VimEnter"
    );
}

/// The same pin across the permutations that decide which surfaces nvim
/// keeps drawing into the grid, and so where a startup prompt or a startup
/// error appears -- and never whether the pre-`VimEnter` screen is shown.
/// The last leg is the narrowest one: with `single_grid = true` and both
/// message surfaces off nvim externalizes nothing, so its message area is
/// the last row of grid 1 and the half-built buffer sits in the rows above
/// it.
///
/// Every leg is a session the fixture really does flush a half-built screen
/// to: the config's mid-source flush is gated on the attach being a remote
/// one, which every permutation is, so no leg can pass by drawing nothing.
/// The legs run to completion and report together, because "which
/// permutations regress" is the question and a walk that stops at the first
/// answers it for one.
///
/// Disconfirm: attaching ahead of the child's startup on any of these
/// switch sets puts `PREVIMENTERBUFFER` into that leg's stream while the
/// defaults leg above stays clean.
#[test]
fn the_late_attach_covers_every_native_permutation() {
    let mut regressed = Vec::new();
    for (off, single_grid) in [
        (&["notifications"][..], false),
        (&["palette"][..], false),
        (&["notifications", "palette"][..], false),
        (&["notifications", "palette"][..], true),
    ] {
        let paths = common::ScratchPaths::new("startup-states-permutation");
        common::plant_nvim_config(&paths.isolated_home, "startup-states");
        plant_native_off(&paths.isolated_home, off, single_grid);

        let mut under_test = view_session(&paths.isolated_home);
        let stream = until_the_split(&mut under_test, "view");

        if wrote(&stream, PRE_VIM_ENTER) {
            regressed.push(format!("{off:?} single_grid = {single_grid}"));
        }
    }
    assert!(
        regressed.is_empty(),
        "view wrote the pre-VimEnter screen with these [native] switches off: {}",
        regressed.join("; ")
    );
}

/// The prompt the late attach must not hide, typed through the binary: a startup
/// `vim.fn.input()` on the two attach sets that leave it to nvim's own
/// message area -- the multigrid both-off set, where nvim places a message
/// grid for it, and `single_grid = true`, where nvim composites it into
/// grid 1 -- with `cmdheight` at 2 so the prompt sits a row above a blank
/// last row on both. Each leg waits for the prompt on view's screen,
/// answers it, and reaches the post-`VimEnter` layout; nvim under the same
/// config is the reference that the prompt is what a TUI shows.
///
/// A prompt is drawn before `VimEnter`, which is the hook view's attach
/// hangs off, so the only thing that can carry it to the terminal is
/// `runtime::ATTACH_DEADLINE` -- and reaching the deadline is exactly what
/// this pin measures. The session's own record is what says which path ran:
/// the deadline logs `attach deadline reached before vim_enter`, and the
/// assertion is that it did, rather than a wall clock a loaded host can
/// stretch. The time from view's first byte to the prompt is measured and
/// printed alongside.
///
/// Disconfirm: dropping the `Msg::AttachDeadline` arm from
/// `view_core::update` leaves the prompt unreachable and both legs time out
/// waiting for it.
#[test]
fn a_startup_prompt_reaches_the_terminal_on_the_attach_deadline() {
    let nvim_paths = common::ScratchPaths::new("startup-prompt-nvim");
    common::plant_nvim_config(&nvim_paths.isolated_home, "startup-prompt");
    let mut reference = nvim_session(&nvim_paths.isolated_home);
    assert!(
        reference.wait_for(PROMPT, view_test_support::host_deadline(BUDGET)),
        "nvim never showed the startup prompt, so it is not the reference \
         this pin claims; screen:\n{}",
        reference.screen()
    );
    reference
        .send(b"\r")
        .expect("the reference pty accepts the answer");
    let _ = until_the_split(&mut reference, "nvim");

    let mut regressed = Vec::new();
    for single_grid in [false, true] {
        let paths = common::ScratchPaths::new("startup-prompt-view");
        common::plant_nvim_config(&paths.isolated_home, "startup-prompt");
        plant_native_off(
            &paths.isolated_home,
            &["notifications", "palette"],
            single_grid,
        );
        let view_log = paths.isolated_home.join("view.log");
        let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
        common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
        cmd.env("VIEW_LOG", &view_log);
        let spawned = std::time::Instant::now();
        let mut under_test = recording(cmd);

        let first_byte = until_the_first_chunk(&mut under_test);
        let first_byte_after_spawn = spawned.elapsed();
        assert!(
            under_test.wait_for(PROMPT, view_test_support::host_deadline(BUDGET)),
            "view never showed the startup prompt with single_grid = \
             {single_grid}; screen:\n{}",
            under_test.screen()
        );
        let prompt_after_first_byte = first_byte.elapsed();
        println!(
            "single_grid = {single_grid}: first byte {first_byte_after_spawn:?} after the spawn, \
             prompt {prompt_after_first_byte:?} after the first byte"
        );
        under_test
            .send(b"\r")
            .expect("the pty under test accepts the answer");
        let _ = until_the_split(&mut under_test, "view");

        let log = std::fs::read_to_string(&view_log).unwrap_or_default();
        if !log.contains(ATTACH_DEADLINE_REACHED) {
            regressed.push(format!(
                "single_grid = {single_grid}: the prompt reached the terminal \
                 {prompt_after_first_byte:?} after the first byte without the \
                 deadline that is the only thing able to carry it"
            ));
        }
    }
    assert!(
        regressed.is_empty(),
        "the startup prompt did not reach the terminal by the attach \
         deadline: {}",
        regressed.join("; ")
    );
}

/// The buffer shape nearest to a prompt's, held: one line of text with
/// nothing drawn beneath it (`cmdheight` and `laststatus` at 0, blank
/// end-of-buffer fill) under the single-grid attach, where nvim composites
/// its message area into the same grid the buffer is on. The row reads as
/// a prompt would -- text on the cursor's row, blank rows below -- and only
/// the cursor's own cell says otherwise: a buffer's sits on its first
/// character while sourcing, a prompt's on the blank cell after the text.
///
/// The home is warmed by a first session before the one measured: a cold
/// state directory makes view box its theme-cache notice over the top rows
/// at this width, and the one row the fixture draws is the first, so a
/// frame let through would be covered on the terminal and never reach the
/// stream. The warmed session paints no notice and the row is bare.
///
/// Disconfirm: reading the cursor's row and the rows below it instead of
/// the cursor's cell puts `ONLYLINE` into view's stream before the layout
/// while nvim's stays clean.
#[test]
fn a_one_line_buffer_over_blank_rows_reaches_neither_editors_terminal() {
    let view_paths = common::ScratchPaths::new("startup-eob-view");
    let nvim_paths = common::ScratchPaths::new("startup-eob-nvim");
    common::plant_nvim_config(&view_paths.isolated_home, "startup-eob");
    common::plant_nvim_config(&nvim_paths.isolated_home, "startup-eob");
    plant_native_off(
        &view_paths.isolated_home,
        &["notifications", "palette"],
        true,
    );
    warm_the_home(&view_paths.isolated_home);

    let mut under_test = view_session(&view_paths.isolated_home);
    let mut reference = nvim_session(&nvim_paths.isolated_home);

    let view_stream = until_the_split(&mut under_test, "view");
    let nvim_stream = until_the_split(&mut reference, "nvim");

    assert!(
        !wrote(&nvim_stream, ONLY_LINE),
        "nvim drew the one-line buffer before VimEnter, so it is not the \
         reference this pin claims"
    );
    assert!(
        !wrote(&view_stream, ONLY_LINE),
        "view wrote the one-line buffer nvim never showed: a screen with the \
         cursor on its first character was read as a prompt"
    );
}

/// Runs one session under `home` to completion of its startup and out
/// again, so the theme cache and the first-run record exist for the next.
///
/// The cache is written when the highlight probe confirms, which is
/// ordered after the layout and not before it, so the session waits on the
/// file rather than on the screen.
fn warm_the_home(home: &std::path::Path) {
    let mut session = view_session(home);
    let _ = until_the_split(&mut session, "view (warming)");
    warm_out(home, session);
}

/// [`warm_the_home`] for a fixture whose config opens no layout of its own,
/// so there is no second window to wait for on the way.
///
/// The theme cache is the readiness this is for either way, and it is
/// ordered after the highlight probe rather than after any screen, so
/// dropping the layout wait drops nothing the caller needed.
fn warm_the_home_without_a_layout(home: &std::path::Path) {
    let session = view_session(home);
    warm_out(home, session);
}

fn warm_out(home: &std::path::Path, mut session: PtySession) {
    let cache = common::xdg_home(home, "XDG_STATE_HOME").join("view");
    let written = || {
        std::fs::read_dir(&cache).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with("theme-"))
        })
    };
    let deadline = std::time::Instant::now() + view_test_support::host_deadline(BUDGET);
    while !written() && std::time::Instant::now() < deadline {
        std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(25)));
    }
    assert!(
        written(),
        "the warming session never wrote a theme cache under {}",
        cache.display()
    );
    session
        .send(b"\x1b:qa!\r")
        .expect("the warming pty accepts the quit");
    let _ = session.wait_for_exit(view_test_support::host_deadline(BUDGET));
}

/// The one line the startup-eob fixture's buffer holds.
const ONLY_LINE: &str = "ONLYLINE";

/// The prompt the startup-prompt fixture draws.
const PROMPT: &str = "PROMPTHERE:";

/// The `VIEW_LOG` line the runtime writes when it attaches on its own
/// deadline rather than on the child's `VimEnter`.
const ATTACH_DEADLINE_REACHED: &str = "attach deadline reached before vim_enter";

/// Blocks until the session has written anything at all, and answers the
/// instant it did: the first byte view's terminal saw, which is the origin
/// the prompt's arrival is measured from.
///
/// The predicate is evaluated once against the screen as it stands before
/// any wait, then once per chunk absorbed; the first byte is the second
/// evaluation.
fn until_the_first_chunk(session: &mut PtySession) -> std::time::Instant {
    let mut evaluations = 0;
    assert!(
        session.wait_for_screen(view_test_support::host_deadline(BUDGET), |_| {
            evaluations += 1;
            evaluations > 1
        }),
        "view wrote nothing at all; screen:\n{}",
        session.screen()
    );
    std::time::Instant::now()
}

/// A replacement engine runs the same startup, so it owes the same late
/// attach: with `[supervision] auto_restart` on, an engine killed
/// mid-session is respawned, sources the same config, and must not paint
/// the buffer it holds before its own `VimEnter`.
///
/// Disconfirm: dropping `Model::rearm_attach` from
/// `recovery::restart_engine` fails the wait: the replacement is never
/// attached, and the screen keeps the held frame.
#[test]
#[cfg(target_os = "linux")]
fn a_restarted_engine_attaches_after_its_own_vim_enter() {
    let paths = common::ScratchPaths::new("startup-states-restart");
    common::plant_nvim_config(&paths.isolated_home, "startup-states");

    let mut under_test = view_session(&paths.isolated_home);
    let first = until_the_split(&mut under_test, "view");
    assert!(
        !wrote(&first, PRE_VIM_ENTER),
        "the first start already failed the pin this restart extends"
    );
    // the typed line moves the scratch text down a row, so the replacement's
    // own frame writes it again where the held frame shows the typed line
    let mark = hold_a_line(&mut under_test, "view");
    let session_pid = under_test.pid().expect("the session under test has a pid");
    let engine = engine_child_of(session_pid).expect("view spawned an nvim child");

    // from the kill onward, never the whole stream: the layout the first
    // start left stays on the screen through the restart, so a screen-side
    // wait for it would be answered by the dead engine's frame and this
    // would assert against a restart that never happened
    kill(engine);
    // whichever lands first, so a replacement that paints the pre-VimEnter
    // screen fails on that rather than on the wait: without the re-arm it writes
    // `PREVIMENTERBUFFER` and never gets as far as rewriting the layout
    let after = until_either(&mut under_test, mark, [PRE_VIM_ENTER, SPLIT]);
    assert!(
        !wrote(&after, PRE_VIM_ENTER),
        "the replacement engine painted the screen its VimEnter had not \
         reached yet"
    );
    assert!(
        wrote(&after, SPLIT),
        "no replacement engine drew its own screen, so this asserted nothing \
         about a restart"
    );
}

/// A line typed into the scratch window before the engine dies. The
/// replacement's scratch window never holds it, so the screen showing it is
/// the dead engine's last frame and the screen without it is the
/// replacement's.
#[cfg(target_os = "linux")]
const HELD: &str = "HELDFRAMELINE";

/// Types [`HELD`] above the scratch window's text, waits for the end of a
/// frame showing it, and answers the recording's length there.
///
/// The frame that draws the typed line writes the scratch text again a row
/// lower, so a mark inside it leaves [`SPLIT`] in the dead engine's tail
/// after the mark.
#[cfg(target_os = "linux")]
fn hold_a_line(session: &mut PtySession, who: &str) -> usize {
    session
        .send(format!("O{HELD}\x1b").as_bytes())
        .expect("the typed line reaches the session");
    let mut mark = 0;
    assert!(
        session.wait_for_frame(view_test_support::host_deadline(BUDGET), |screen, raw| {
            mark = raw.len();
            screen.contents().contains(HELD)
        }),
        "{who}: no frame showing the typed line ended; screen:\n{}",
        session.screen()
    );
    mark
}

/// From the engine's death to the replacement's first frame, every screen
/// the terminal shows carries the windows the person was looking at, under
/// both grid modes.
///
/// Read per chunk the terminal absorbs, so a frame written between the
/// restart and the replacement's first window cannot pass unseen.
///
/// Disconfirm: making `EngineModel::painted_grids` answer the live registry
/// while a frame is held fails both legs on a screen with neither window's
/// text.
#[test]
#[cfg(target_os = "linux")]
fn a_restart_keeps_the_last_frame_until_the_replacement_draws() {
    for single_grid in [false, true] {
        let paths = common::ScratchPaths::new("startup-states-held");
        common::plant_nvim_config(&paths.isolated_home, "startup-states");
        plant_native_off(&paths.isolated_home, &[], single_grid);
        let mut under_test = view_session(&paths.isolated_home);
        let _ = until_the_split(&mut under_test, "view");
        hold_a_line(&mut under_test, &format!("single_grid={single_grid}"));
        let session_pid = under_test.pid().expect("the session under test has a pid");
        let engine = engine_child_of(session_pid).expect("view spawned an nvim child");
        kill(engine);

        let mut blank = None;
        let replaced =
            under_test.wait_for_screen(view_test_support::host_deadline(BUDGET), |screen| {
                let text = screen.contents();
                if !text.contains(SPLIT) && !text.contains(BESIDE_THE_SPLIT) {
                    blank.get_or_insert(text.clone());
                }
                !text.contains(HELD) && text.contains(SPLIT)
            });
        assert_eq!(
            blank, None,
            "single_grid={single_grid}: a screen between the restart and the \
             replacement's first frame showed neither window"
        );
        assert!(
            replaced,
            "single_grid={single_grid}: the replacement never drew its own \
             frame; screen:\n{}",
            under_test.screen()
        );
    }
}

/// The file the restart-sidebar fixture opens, and the tree it reopens
/// beside it after the attach.
#[cfg(target_os = "linux")]
const MAIN_FILE: &str = "RESTARTMAINFILE";
#[cfg(target_os = "linux")]
const SIDEBAR: &str = "RESTARTSIDEBAR";

/// The columns of every frame edge on the top rows, where no notice
/// stands at this size: the layout a screen shows.
#[cfg(target_os = "linux")]
fn frame_columns(screen: &vt100::Screen) -> Vec<Vec<u16>> {
    (1..7)
        .map(|row| {
            (0..COLS)
                .filter(|&col| {
                    screen
                        .cell(row, col)
                        .is_some_and(|cell| matches!(cell.contents(), "╭" | "╮" | "│" | "╰" | "╯"))
                })
                .collect()
        })
        .collect()
}

/// The titles the restart-sidebar fixture's two tiles carry.
#[cfg(target_os = "linux")]
const TITLES: [&str; 2] = ["restartmain", "restarttree"];

/// Across a restart under a config that reopens its tree after the attach,
/// every screen the terminal shows keeps the tree's tile and the file's
/// tile where they stood, each with its title and the tree with the rows
/// it last showed, including the ones drawn before the config has reopened
/// the tree.
///
/// Read per chunk the terminal absorbs, so the file's frame across the
/// whole width cannot pass unseen, and neither can a frame with no title.
///
/// Disconfirm: handing the screen to the live registry at the
/// replacement's first window (`EngineModel::settle_held` answering
/// `Held::Nothing` at once) fails on the file's tile spanning the tree's
/// columns; reading tile titles off the live statuses alone
/// (`Model::painted_status`) fails on a screen with no title.
#[test]
#[cfg(target_os = "linux")]
fn a_restart_keeps_the_tiles_where_they_stood_until_the_config_reopens_its_tree() {
    let paths = common::ScratchPaths::new("startup-states-sidebar");
    common::plant_nvim_config(&paths.isolated_home, "restart-sidebar");
    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    cmd.env("VIEW_UI_PANES", "tiles");
    let mut under_test = recording(cmd);
    for needle in [MAIN_FILE, SIDEBAR] {
        assert!(
            under_test.wait_for(needle, view_test_support::host_deadline(BUDGET)),
            "the fixture never showed {needle}; screen:\n{}",
            under_test.screen()
        );
    }
    hold_a_line(&mut under_test, "view");
    let settled = frame_columns(under_test.screen_raw());
    assert!(
        settled.iter().all(|row| row.len() >= 3),
        "the settled screen shows no two tiles side by side; screen:\n{}",
        under_test.screen()
    );
    let session_pid = under_test.pid().expect("the session under test has a pid");
    let engine = engine_child_of(session_pid).expect("view spawned an nvim child");
    let dead_tree = format!("{SIDEBAR} {engine}");
    assert!(
        TITLES
            .iter()
            .chain([&dead_tree.as_str()])
            .all(|needle| under_test.screen().contains(needle)),
        "the settled screen lacks a title or the tree's line; screen:\n{}",
        under_test.screen()
    );
    kill(engine);

    let mut moved = None;
    let mut bare = None;
    let mut before_the_tree = false;
    let reopened = under_test.wait_for_screen(view_test_support::host_deadline(BUDGET), |screen| {
        let text = screen.contents();
        if frame_columns(screen) != settled {
            moved.get_or_insert(text.clone());
        }
        if !TITLES.iter().all(|title| text.contains(title)) || !text.contains(SIDEBAR) {
            bare.get_or_insert(text.clone());
        }
        let replaced = !text.contains(HELD) && text.contains(MAIN_FILE);
        before_the_tree |= replaced && text.contains(&dead_tree);
        replaced && text.contains(SIDEBAR) && !text.contains(&dead_tree)
    });
    assert_eq!(
        moved, None,
        "a screen between the restart and the tree's return moved the tiles"
    );
    assert_eq!(
        bare, None,
        "a screen between the restart and the tree's return lost a title or \
         the tree's rows"
    );
    assert!(
        reopened,
        "the replacement never reopened the tree; screen:\n{}",
        under_test.screen()
    );
    assert!(
        before_the_tree,
        "no screen showed the replacement's file before its tree, so this \
         asserted nothing about the wait for the config"
    );
}

/// Waits until any of `needles` is written past `mark` in the recorded
/// stream, and answers everything written from `mark` on.
#[cfg(target_os = "linux")]
fn until_either(session: &mut PtySession, mark: usize, needles: [&str; 2]) -> Vec<u8> {
    let deadline = std::time::Instant::now() + view_test_support::host_deadline(BUDGET);
    loop {
        let written = session.raw_output()[mark..].to_vec();
        if needles.iter().any(|needle| wrote(&written, needle)) {
            return written;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "nothing the restart could have written arrived; screen:\n{}",
            session.screen()
        );
        // drains for the interval; the predicate is never the answer here
        let _ = session.wait_for_screen(Duration::from_millis(50), |_| false);
    }
}

/// The pid of the `nvim` the session under test spawned.
#[cfg(target_os = "linux")]
fn engine_child_of(pid: u32) -> Option<u32> {
    view_test_support::child_pids(pid)
        .into_iter()
        .find(|child| {
            std::fs::read_to_string(format!("/proc/{child}/comm"))
                .is_ok_and(|comm| comm.trim() == "nvim")
        })
}

/// Ends `pid` the way a wedged engine ends: only a pid this test read off
/// the session it spawned, never a name.
#[cfg(target_os = "linux")]
fn kill(pid: u32) {
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(pid).expect("a pid read from /proc fits an i32")),
        nix::sys::signal::Signal::SIGKILL,
    );
}

/// The text the test types into the empty window, which is the only thing
/// on the whole screen a window grid ever holds under the
/// `startup-content` fixture.
const CONTENT_TYPED: &str = "CONTENTLANDED";

/// The two `VIEW_LOG` lines the paint loop writes for the two frames a
/// person lives through: the chrome over an empty window, and the window
/// carrying text.
const CHROME_FRAME: &str = "chrome frame written";
const CONTENT_FRAME: &str = "first content frame written";

/// The census line the loop writes for each batch it drains, which is what
/// the content line's `redraws=` counts.
const REDRAW_CENSUS: &str = "engine redraw batch=";

/// The content line is written for the frame that carries a window's text,
/// and never for the chrome frame before it.
///
/// The call site is what this pins, which neither the registry's own unit
/// tests nor the four pins above reach: reverting the loop's condition to
/// `model.chrome_painted` -- the frame view's first flush produced, which
/// is the chrome -- leaves every one of them passing.
///
/// The home is warmed first, so the measured session paints no first-run
/// notice over the rows the typed text lands on.
///
/// Ordered by construction rather than by a clock. The fixture's window is
/// empty and draws no end-of-buffer fill, no status line and no intro, so
/// every cell of the window grid is blank until the test types; the wait
/// is on the chrome line reaching the log, and only then does the typing
/// start. The discriminator is the redraw counter the content line
/// carries, read against the census lines standing above the chrome line:
/// the counter is every batch drained so far, so a content line written on
/// the chrome frame's own pass carries exactly the census lines that
/// preceded that line, and one written for the text this test typed
/// carries at least one more, because the text arrived in a batch of its
/// own. Counted off the log rather than held in a constant, since how many
/// batches a config takes to reach its chrome frame is the config's
/// business.
///
/// Disconfirm: point the loop's condition back at `model.chrome_painted`
/// and this fails with the two counts equal while the whole rest of the
/// suite stays green.
#[test]
fn the_content_line_is_written_for_the_frame_carrying_window_text() {
    let paths = common::ScratchPaths::new("startup-content");
    common::plant_nvim_config(&paths.isolated_home, "startup-content");
    warm_the_home_without_a_layout(&paths.isolated_home);

    let view_log = paths.isolated_home.join("view.log");
    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    cmd.env("VIEW_LOG", &view_log);
    let mut under_test = recording(cmd);

    let read_log = || std::fs::read_to_string(&view_log).unwrap_or_default();
    let deadline = std::time::Instant::now() + view_test_support::host_deadline(BUDGET);
    while !read_log().contains(CHROME_FRAME) && std::time::Instant::now() < deadline {
        std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(10)));
    }
    let at_the_chrome_frame = read_log();
    assert!(
        at_the_chrome_frame.contains(CHROME_FRAME),
        "view never logged the chrome frame, so this run says nothing about \
         the line written after it; log:\n{at_the_chrome_frame}\nscreen:\n{}",
        under_test.screen()
    );

    under_test
        .send(format!("i{CONTENT_TYPED}\x1b").as_bytes())
        .expect("the pty under test accepts the typing");
    assert!(
        under_test.wait_for(CONTENT_TYPED, view_test_support::host_deadline(BUDGET)),
        "the text typed into the empty window never reached the terminal; \
         screen:\n{}",
        under_test.screen()
    );

    let deadline = std::time::Instant::now() + view_test_support::host_deadline(BUDGET);
    while !read_log().contains(CONTENT_FRAME) && std::time::Instant::now() < deadline {
        std::thread::sleep(view_test_support::host_deadline(Duration::from_millis(10)));
    }
    let log = read_log();
    let line = log
        .lines()
        .find(|line| line.contains(CONTENT_FRAME))
        .unwrap_or_else(|| {
            panic!("view painted {CONTENT_TYPED} and logged no content frame; log:\n{log}")
        });
    let redraws: usize = line
        .split("redraws=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|count| count.parse().ok())
        .unwrap_or_else(|| panic!("the content line carries no redraw count: {line}"));
    let at_the_chrome_line = log
        .lines()
        .take_while(|line| !line.contains(CHROME_FRAME))
        .filter(|line| line.contains(REDRAW_CENSUS))
        .count();
    assert!(
        redraws > at_the_chrome_line,
        "the content line was written for the chrome frame's own pass, \
         before any window held text: it counts {redraws} batches drained \
         against the {at_the_chrome_line} census lines standing above the \
         chrome line: {line}\nlog:\n{log}"
    );
}
