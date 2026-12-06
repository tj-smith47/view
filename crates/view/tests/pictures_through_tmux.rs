//! A picture opened inside tmux reaches the terminal behind it when tmux lets
//! it through and every terminal attached to tmux draws it, and a tmux
//! inside another tmux leaves it in half blocks.
//!
//! The pty is the terminal tmux runs in, attached under `TERM=xterm-kitty`
//! with tmux's own terminal features, as a kitty user's is. It answers the
//! questions tmux passes on to it, as kitty does, and records every byte
//! tmux writes to it.
//!
//! Each tmux server is a private one, named for this process and test, with
//! its socket in a scratch directory, and is ended by that name. A host with
//! no `tmux` or no `xterm-kitty` terminfo entry says so and passes, and
//! fails instead where [`REQUIRE_TMUX`] is set.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use portable_pty::CommandBuilder;
use view_oracle::{PtySession, QueryPolicy};
use view_test_support::ScratchDir;

const COLS: u16 = 100;
const ROWS: u16 = 30;

/// How long view may take to reach the picture it opened.
const STARTUP_BUDGET: Duration = Duration::from_secs(20);

/// Past the last time view asks the terminal behind tmux again unprompted,
/// two seconds after its probe.
const LATE_WINDOW: Duration = Duration::from_millis(2500);

/// The graphics query view sends through tmux, as tmux writes it to its
/// terminal.
const ASK: &[u8] = b"\x1b_Gi=34,";

/// The most times view asks it unprompted: once in its probe and four
/// times after.
const UNPROMPTED_ASKS: usize = 5;

/// The fewest times a terminal that never answers has been asked by
/// [`LATE_WINDOW`]: tmux can drop the probe's own query, and one write
/// stands for the repeats a busy host let come due together.
const FEWEST_UNPROMPTED_ASKS: usize = 2;

/// The most times view asks it in a session: unprompted, and four times
/// more after each of four focus gains or resizes.
const MOST_ASKS: usize = UNPROMPTED_ASKS + 16;

/// The cell a picture is shown through.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The two glyphs a half-block cell draws.
const HALF_BLOCKS: [char; 2] = ['\u{2580}', '\u{2584}'];

/// What opens a picture transmission at the terminal behind tmux.
const TRANSMIT: &[u8] = b"\x1b_Ga=t";

/// Set on a host that runs these tests, where a skip would hide them never
/// running.
const REQUIRE_TMUX: &str = "VIEW_TMUX_TEST_REQUIRE";

fn repo_file(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// A private tmux server for one test, ended by its name when dropped.
struct Server {
    name: String,
    sockets: ScratchDir,
}

impl Server {
    fn new(label: &str) -> Self {
        Self {
            name: format!("view-{label}-{}", std::process::id()),
            sockets: ScratchDir::for_sockets(label).unwrap(),
        }
    }

    /// `tmux -L <name> -f <fixture conf>` with the given arguments.
    fn args(&self, rest: &[&str]) -> Vec<String> {
        let conf = repo_file("scripts/test-fixtures/pictures-tmux/tmux.conf");
        let mut args = vec![
            "-L".to_owned(),
            self.name.clone(),
            "-f".to_owned(),
            conf.to_str().unwrap().to_owned(),
        ];
        args.extend(rest.iter().map(|arg| (*arg).to_owned()));
        args
    }

    /// A command builder that runs tmux outside any tmux the host is in,
    /// with its socket under the scratch directory.
    fn builder(&self, rest: &[&str]) -> CommandBuilder {
        let mut cmd = CommandBuilder::new("tmux");
        cmd.args(self.args(rest));
        cmd.env_remove("TMUX");
        cmd.env_remove("TMUX_PANE");
        // tmux reads which colours the terminal takes from its terminfo
        // entry and from `COLORTERM`, so both are the kitty user's
        cmd.env("TERM", "xterm-kitty");
        cmd.env_remove("COLORTERM");
        cmd.env("TMUX_TMPDIR", self.sockets.path());
        cmd
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .args(["-L", &self.name, "kill-server"])
            .env_remove("TMUX")
            .env("TMUX_TMPDIR", self.sockets.path())
            .output();
    }
}

/// Whether this host has `tmux` and the `xterm-kitty` terminfo entry the
/// pty attaches under, printing what is missing. Where [`REQUIRE_TMUX`] is
/// set a missing one fails the test.
fn has_tmux() -> bool {
    let ran = |program: &str, arg: &str| {
        Command::new(program)
            .arg(arg)
            .output()
            .is_ok_and(|output| output.status.success())
    };
    let missing = if !ran("tmux", "-V") {
        "no tmux on this host, so there is no tmux to show a picture through"
    } else if !ran("infocmp", "xterm-kitty") {
        "no xterm-kitty terminfo entry on this host, so tmux cannot attach as kitty does"
    } else {
        return true;
    };
    assert!(
        std::env::var_os(REQUIRE_TMUX).is_none(),
        "{missing}, and {REQUIRE_TMUX} says this host runs these tests"
    );
    eprintln!("skipped: {missing}");
    false
}

/// Whether any cell of `screen` holds one of `glyphs`.
fn holds(screen: &vt100::Screen, glyphs: &[char]) -> bool {
    let (rows, cols) = screen.size();
    (0..rows).any(|row| {
        (0..cols).any(|col| {
            screen
                .cell(row, col)
                .is_some_and(|cell| cell.contents().chars().any(|c| glyphs.contains(&c)))
        })
    })
}

/// How many times `needle` stands in `hay`.
fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

/// Waits until `session`'s screen holds one of `glyphs`.
fn wait_for_glyph(session: &mut PtySession, glyphs: &[char]) -> bool {
    session.wait_for_screen(view_test_support::host_deadline(STARTUP_BUDGET), |screen| {
        holds(screen, glyphs)
    })
}

fn picture() -> String {
    repo_file("scripts/acceptance/fixtures/image/quadrants.png")
        .to_str()
        .unwrap()
        .to_owned()
}

/// Opens the picture in view inside a private tmux whose terminal answers
/// as `policy` says, and asserts it reaches that terminal as pixels.
fn a_picture_reaches_the_terminal_behind_tmux(label: &str, policy: QueryPolicy) {
    if !has_tmux() {
        return;
    }
    let server = Server::new(label);
    let picture = picture();
    let view = env!("CARGO_BIN_EXE_view");
    let cmd = server.builder(&["new-session", view, &picture]);
    let mut session = PtySession::spawn_configured_with(cmd, COLS, ROWS, policy).unwrap();
    session.record_raw_output();
    assert!(
        wait_for_glyph(&mut session, &[PLACEHOLDER]),
        "the picture never showed through placeholder cells; screen:\n{}",
        session.screen()
    );
    let raw = session.raw_output().to_vec();
    assert!(
        raw.windows(TRANSMIT.len()).any(|w| w == TRANSMIT),
        "the terminal behind tmux was sent no picture"
    );
    assert!(
        !raw.windows(7).any(|w| w == b"\x1bPtmux;"),
        "tmux passed a wrapped command on still wrapped"
    );
    session.kill();
}

/// A terminal that answers the placeholder feature query with `U=1` and
/// gives tmux no name: its answer stands in for the name of the one
/// terminal attached.
#[test]
fn a_picture_inside_tmux_reaches_a_terminal_that_answers_the_feature_query() {
    a_picture_reaches_the_terminal_behind_tmux("tmuxgfx-on", QueryPolicy::AnswerFullTierBehindTmux);
}

/// kitty 0.45.0 answers no feature query, and tmux keeps its name from its
/// answer to tmux's own version question. Nothing but `allow-passthrough on`
/// is set.
#[test]
fn a_picture_inside_tmux_reaches_kitty_0_45_with_tmuxs_own_features() {
    a_picture_reaches_the_terminal_behind_tmux(
        "tmuxgfx-kitty",
        QueryPolicy::AnswerKitty045BehindTmux,
    );
}

/// tmux drops the wrapped queries it reads beside view's alternate-screen
/// entry, so the terminal behind it never sees them. The pty stands for
/// that terminal: it leaves the query unanswered until told to answer, by
/// which time the picture is on screen in half blocks and view has asked
/// every time it asks unprompted. The resize then makes view ask again.
#[test]
fn a_picture_drawn_in_half_blocks_turns_to_pixels_once_a_repeated_query_is_answered() {
    if !has_tmux() {
        return;
    }
    let server = Server::new("tmuxgfx-repeat");
    let picture = picture();
    let view = env!("CARGO_BIN_EXE_view");
    let cmd = server.builder(&["new-session", view, &picture]);
    let mut session = PtySession::spawn_configured_with(
        cmd,
        COLS,
        ROWS,
        QueryPolicy::AnswerKitty045BehindTmuxOnRelease,
    )
    .unwrap();
    session.record_raw_output();
    assert!(
        wait_for_glyph(&mut session, &HALF_BLOCKS),
        "the picture never showed in half blocks; screen:\n{}",
        session.screen()
    );
    assert!(
        !session.wait_for_screen(LATE_WINDOW, |screen| holds(screen, &[PLACEHOLDER])),
        "pixels with no answer: {}",
        session.screen()
    );
    let raw = session.raw_output().to_vec();
    let unprompted = count(&raw, ASK);
    assert!(
        (FEWEST_UNPROMPTED_ASKS..=UNPROMPTED_ASKS).contains(&unprompted),
        "a terminal that never answered was asked {unprompted} times"
    );
    assert!(
        !raw.windows(TRANSMIT.len()).any(|w| w == TRANSMIT),
        "a picture was sent to a terminal that never answered"
    );

    session.answer_withheld_queries();
    let shown = session
        .resize_until(
            COLS,
            ROWS - 1,
            view_test_support::host_deadline(STARTUP_BUDGET),
            |session| {
                session.wait_for_screen(Duration::from_millis(500), |screen| {
                    holds(screen, &[PLACEHOLDER])
                })
            },
        )
        .unwrap();
    let raw = session.raw_output().to_vec();
    let asked = count(&raw, ASK);
    assert!(
        shown,
        "the picture stayed in half blocks after the terminal answered, asked {unprompted} \
         times before and {asked} in all; screen:\n{}",
        session.screen()
    );
    assert!(asked > unprompted, "the answer came to no new query");
    assert!(asked <= MOST_ASKS, "asked {asked} times");
    assert!(
        raw.windows(TRANSMIT.len()).any(|w| w == TRANSMIT),
        "the terminal behind tmux was sent no picture"
    );
    // the frame that brings the pixels arrives row by row
    assert!(
        session.wait_for_screen(view_test_support::host_deadline(STARTUP_BUDGET), |screen| {
            !holds(screen, &HALF_BLOCKS)
        }),
        "half blocks stayed beside the pixels; screen:\n{}",
        session.screen()
    );
    session.kill();
}

#[test]
fn a_picture_inside_tmux_inside_tmux_is_drawn_in_half_blocks() {
    if !has_tmux() {
        return;
    }
    let outer = Server::new("tmuxgfx-outer");
    let inner = Server::new("tmuxgfx-inner");
    let picture = picture();
    let view = env!("CARGO_BIN_EXE_view");
    let scratch = ScratchDir::new("tmuxgfx-nested-doctor").unwrap();
    let report = scratch.path().join("doctor.txt");
    // the doctor first, in the same nested pane, then the picture
    let pane = format!(
        "{view} doctor terminal >'{}' 2>&1; exec {view} '{picture}'",
        report.display()
    );
    let mut inner_args = vec!["env".to_owned(), "-u".to_owned(), "TMUX".to_owned()];
    inner_args.push(format!("TMUX_TMPDIR={}", inner.sockets.path().display()));
    inner_args.push("tmux".to_owned());
    inner_args.extend(inner.args(&["new-session", &pane]));
    let inner_refs: Vec<&str> = inner_args.iter().map(String::as_str).collect();
    let mut rest = vec!["new-session"];
    rest.extend(inner_refs);
    let cmd = outer.builder(&rest);
    let mut session =
        PtySession::spawn_configured_with(cmd, COLS, ROWS, QueryPolicy::AnswerFullTierBehindTmux)
            .unwrap();
    session.record_raw_output();
    assert!(
        wait_for_glyph(&mut session, &HALF_BLOCKS),
        "the picture never showed in half blocks; screen:\n{}",
        session.screen()
    );
    // the late answers view still takes after its first frame
    assert!(
        !session.wait_for_screen(LATE_WINDOW, |screen| holds(screen, &[PLACEHOLDER])),
        "{}",
        session.screen()
    );
    let raw = session.raw_output().to_vec();
    assert!(
        !raw.windows(TRANSMIT.len()).any(|w| w == TRANSMIT),
        "a picture reached the terminal through two tmuxes"
    );
    let doctor = std::fs::read_to_string(&report).unwrap();
    let row: Vec<&str> = doctor
        .lines()
        .skip_while(|line| !line.contains(" tmux pictures "))
        .take(6)
        .map(str::trim)
        .collect();
    assert!(
        row.first().is_some_and(|line| line.starts_with("note ")),
        "{doctor}"
    );
    assert!(
        row.join(" ").contains("gave no answer"),
        "the doctor named another reason: {doctor}"
    );
    session.kill();
    drop(inner);
}
