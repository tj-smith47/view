//! Picking a waiting agent from the agent list, read off the terminal: the
//! file its question names opens with the cursor on the line, and the
//! question stays in the panel.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::PathBuf;
use std::time::Duration;

use view_oracle::PtySession;

const COLS: u16 = 132;
const ROWS: u16 = 30;
const BUDGET: Duration = Duration::from_secs(30);

fn stub_agent_bin() -> PathBuf {
    static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| common::built_bin("view-ai", "view-ai-stub-agent", &["test-support"]))
        .clone()
}

fn row_text(screen: &vt100::Screen, row: u16) -> String {
    (0..COLS)
        .filter_map(|col| screen.cell(row, col).map(vt100::Cell::contents))
        .collect()
}

fn every_row(screen: &vt100::Screen) -> String {
    (0..ROWS)
        .map(|row| row_text(screen, row))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of the row the terminal cursor stands on.
fn cursor_row(screen: &vt100::Screen) -> String {
    row_text(screen, screen.cursor_position().0)
}

fn wait(session: &mut PtySession, what: &str, ready: impl Fn(&vt100::Screen) -> bool) {
    assert!(
        session.wait_for_screen(BUDGET, ready),
        "{what}; screen:\n{}",
        session.screen()
    );
}

/// Two agents, the second asking about `src/main.rs` line 12: `a` over
/// its question opens the list with the waiting agent on top, and `<CR>`
/// opens the file with the cursor on line 12 while the question stays in
/// the panel. `<leader>ai` comes back to the question, which `1` answers.
#[test]
fn jumping_to_a_waiting_agent_lands_on_its_line() {
    let paths = common::ScratchPaths::new("fleet-jump");
    let work = paths.isolated_home.join("work");
    std::fs::create_dir_all(work.join("src")).unwrap();
    let text: String = (1..=40).map(|n| format!("line {n}\n")).collect();
    std::fs::write(work.join("src").join("main.rs"), text).unwrap();
    std::fs::write(work.join("notes.txt"), "notes\n").unwrap();
    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    cmd.cwd(&work);
    cmd.arg("notes.txt");
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    let config = common::xdg_home(&paths.isolated_home, "XDG_CONFIG_HOME")
        .join("view")
        .join("view.toml");
    std::fs::write(
        &config,
        format!(
            "[ai]\nagent = [{:?}, {:?}]\n",
            stub_agent_bin().to_string_lossy(),
            paths.isolated_home.join("resume").to_string_lossy()
        ),
    )
    .unwrap();
    let mut session = PtySession::spawn_configured(cmd, COLS, ROWS)
        .expect("PtySession::spawn_configured against target/debug/view");
    wait(&mut session, "view never painted the file", |s| {
        every_row(s).contains("notes")
    });

    session.send(b"\x1b:View ai open\r").unwrap();
    wait(&mut session, "no trust prompt", |s| {
        every_row(s).contains("Trust ")
    });
    session.send(b"y").unwrap();
    wait(&mut session, "the panel never took the keyboard", |s| {
        every_row(s).contains(": Esc returns")
    });
    session.send(b"hi\r").unwrap();
    wait(&mut session, "the first turn never showed", |s| {
        every_row(s).contains("❯ hi")
    });
    session.send(b"\x1b").unwrap();
    wait(&mut session, "Escape never left the composer", |s| {
        !every_row(s).contains(": Esc returns")
    });
    session.send(b"\x1b:View ai new\r").unwrap();
    wait(&mut session, "the second agent never opened", |s| {
        every_row(s).contains("Agent 2")
    });
    session.send(b"ask-at src/main.rs:12\r").unwrap();
    wait(&mut session, "the question never showed", |s| {
        every_row(s).contains("Allow once")
    });

    session.send(b"a").unwrap();
    wait(&mut session, "the list never opened", |s| {
        every_row(s).contains("Agents")
    });
    session.send(b"\r").unwrap();
    wait(
        &mut session,
        "the cursor never reached line 12 with the question beside it",
        |s| {
            cursor_row(s).contains("line 12")
                && every_row(s).contains("main.rs")
                && every_row(s).contains("Allow once")
        },
    );

    session.send(b"\\ai").unwrap();
    wait(
        &mut session,
        "<leader>ai never came back to the question",
        |s| {
            let rows = every_row(s);
            // The title is the sign the panel reads the keyboard: a `1`
            // sent before it reaches the editor as a count.
            rows.contains("Allow once")
                && rows.contains(": Esc returns")
                && !cursor_row(s).contains("line 12")
        },
    );
    session.send(b"1").unwrap();
    wait(&mut session, "the question was never answered", |s| {
        !every_row(s).contains("Allow once")
    });
}
