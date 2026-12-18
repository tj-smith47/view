//! A zoomed window, read off the screen view paints: the windows the zoom
//! squeezed to a column are too narrow for a frame, and nothing of theirs
//! shows beside the zoomed tile's frame. nvim's own `~` fill, separator
//! and truncated statusline once stood in the columns and the status row
//! around it.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use view_oracle::{PtySession, QueryPolicy};

const BUDGET: Duration = Duration::from_secs(20);
const SIZES: [(u16, u16); 2] = [(120, 40), (263, 88)];
/// view's tree, windowed.
const TREE: &[u8] = b"\x1b:View tree\r";
/// An empty window that keeps its width when the windows are evened out,
/// as a sidebar plugin's window does.
const FIXED_SIDEBAR: &[u8] = b"\x1b:topleft 20vnew | setlocal winfixwidth\r";

/// A tile's frame, as the rows and columns of its box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    top: u16,
    left: u16,
    bottom: u16,
    right: u16,
}

fn glyph(screen: &vt100::Screen, row: u16, col: u16) -> String {
    screen
        .cell(row, col)
        .map_or_else(String::new, |cell| cell.contents().to_string())
}

/// Every gapped frame on screen, found from its top-left corner.
fn frames(screen: &vt100::Screen, cols: u16, rows: u16) -> Vec<Frame> {
    let is = |row: u16, col: u16, set: &str| set.contains(glyph(screen, row, col).as_str());
    let mut found = Vec::new();
    for top in 0..rows {
        for left in 0..cols {
            if glyph(screen, top, left) != "╭" {
                continue;
            }
            let right = (left + 1..cols).find(|&c| is(top, c, "╮"));
            let bottom = (top + 1..rows).find(|&r| is(r, left, "╰"));
            if let (Some(right), Some(bottom)) = (right, bottom) {
                found.push(Frame {
                    top,
                    left,
                    bottom,
                    right,
                });
            }
        }
    }
    found
}

/// The frame that spans the screen but for the ring and the columns the
/// zoom left its neighbours, where one stands.
fn zoomed(screen: &vt100::Screen, cols: u16, rows: u16) -> Option<Frame> {
    frames(screen, cols, rows)
        .into_iter()
        .find(|frame| frame.right - frame.left + 8 >= cols)
}

/// The first cell from the top frame row down that lies outside every
/// frame and holds anything but a blank, columns in `lines` aside, or
/// `None` where every one is blank.
fn stray(screen: &vt100::Screen, cols: u16, rows: u16, lines: &[u16]) -> Option<String> {
    let found = frames(screen, cols, rows);
    let top = found.iter().map(|frame| frame.top).min()?;
    for row in top..rows {
        for col in (0..cols).filter(|col| !lines.contains(col)) {
            let inside = found.iter().any(|frame| {
                (frame.top..=frame.bottom).contains(&row)
                    && (frame.left..=frame.right).contains(&col)
            });
            let g = glyph(screen, row, col);
            if !inside && !g.trim().is_empty() {
                return Some(format!("{g:?} at row {row} col {col} beside {found:?}"));
            }
        }
    }
    None
}

/// The columns outside every frame that carry a line down the frames'
/// rows: the mark a window too narrow for a frame shows in its slot.
fn quiet_lines(screen: &vt100::Screen, cols: u16, rows: u16) -> Vec<u16> {
    let found = frames(screen, cols, rows);
    let (Some(top), Some(bottom)) = (
        found.iter().map(|frame| frame.top).min(),
        found.iter().map(|frame| frame.bottom).max(),
    ) else {
        return Vec::new();
    };
    (0..cols)
        .filter(|&col| {
            !found
                .iter()
                .any(|frame| (frame.left..=frame.right).contains(&col))
                && (top..=bottom).all(|row| glyph(screen, row, col) == "│")
        })
        .collect()
}

/// Whether `frame`'s bottom edge carries the cursor position nvim reports
/// for its window, which it shows once that window's status has arrived.
fn titled(screen: &vt100::Screen, frame: Frame) -> bool {
    // a branch name stands before the position when the test runs inside
    // a checkout
    (frame.left..=frame.right)
        .map(|col| glyph(screen, frame.bottom, col))
        .collect::<String>()
        .contains(" 1:1 ")
}

/// The screen from the first frame's top row down, as text.
fn below_the_pill(screen: &vt100::Screen, cols: u16, rows: u16) -> String {
    let top = frames(screen, cols, rows)
        .iter()
        .map(|frame| frame.top)
        .min()
        .unwrap_or(0);
    (top..rows)
        .map(|row| {
            (0..cols)
                .map(|col| glyph(screen, row, col))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// view in gapped tiles at `size` with the window `sidebar` opens on the
/// left and `alpha.txt` and `beta.txt` side by side, the cursor in
/// `beta.txt`.
fn sidebar_beside_two_files(
    name: &str,
    size: (u16, u16),
    sidebar: &[u8],
) -> (common::ScratchPaths, PtySession) {
    let (cols, rows) = size;
    let paths = common::ScratchPaths::new(name);
    // a folder of its own: the tree lists it, and a sibling test writing a
    // file beside these would change the screen the zoom has to put back
    let dir = paths.isolated_home.join("files");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("alpha.txt"), "alpha line\n").unwrap();
    std::fs::write(dir.join("beta.txt"), "beta line\n").unwrap();
    let mut cmd = portable_pty::CommandBuilder::new(common::view_bin_path());
    cmd.cwd(&dir);
    cmd.args(["--panes", "tiles", "alpha.txt"]);
    common::isolate_xdg_first_launch(&mut cmd, &paths.isolated_home);
    let toml = common::xdg_home(&paths.isolated_home, "XDG_CONFIG_HOME").join("view/view.toml");
    std::fs::write(
        toml,
        "[ui]\ngaps = true\n\n[ui.surfaces.tree]\nplacement = \"windowed\"\n",
    )
    .unwrap();
    let mut session =
        PtySession::spawn_configured_with(cmd, cols, rows, QueryPolicy::AnswerFullTier).unwrap();
    assert!(
        session.wait_for("alpha line", BUDGET),
        "{name}: view never showed the file; screen:\n{}",
        session.screen()
    );
    session.send(sidebar).unwrap();
    assert!(
        session.wait_for_screen(BUDGET, |screen| frames(screen, cols, rows).len() >= 2),
        "{name}: the sidebar never opened beside the file; screen:\n{}",
        session.screen()
    );
    session.send(b"\x17l").unwrap();
    session.send(b"\x1b:vsplit beta.txt\r").unwrap();
    assert!(
        session.wait_for_screen(BUDGET, |screen| {
            frames(screen, cols, rows).len() >= 3 && screen.contents().contains("beta line")
        }),
        "{name}: beta.txt never opened beside alpha.txt; screen:\n{}",
        session.screen()
    );
    (paths, session)
}

/// Waits for the zoomed frame to carry its title, then fails naming the
/// first cell beside it that holds anything.
fn assert_nothing_beside_the_zoom(session: &mut PtySession, what: &str, size: (u16, u16)) {
    let (cols, rows) = size;
    assert!(
        session.wait_for_screen(BUDGET, |screen| {
            zoomed(screen, cols, rows).is_some_and(|frame| titled(screen, frame))
        }),
        "{what} at {cols}x{rows}: the zoomed frame was never titled; screen:\n{}",
        session.screen()
    );
    let found = session.with_screen(|screen| stray(screen, cols, rows, &[]));
    assert!(
        found.is_none(),
        "{what} at {cols}x{rows}: {found:?}; screen:\n{}",
        session.screen()
    );
}

/// The zoom verb and its second press, at both sizes: nothing stands beside
/// the zoomed frame, and the press that ends the zoom puts back the screen
/// the first one left.
#[test]
fn nothing_but_the_zoomed_tile_shows_while_a_zoom_stands() {
    for size in SIZES {
        let (cols, rows) = size;
        let (_paths, mut session) =
            sidebar_beside_two_files(&format!("zoom-paint-{cols}"), size, TREE);
        let three = |screen: &vt100::Screen| frames(screen, cols, rows).len() == 3;
        // both files' frames carry their name and cursor position once
        // nvim has reported each window's status
        let titled = |screen: &vt100::Screen| {
            let text = screen.contents();
            // the tree lists its folder a moment after its frame is drawn
            let listed = text
                .lines()
                .any(|line| line.starts_with(" │") && line.contains("alpha.txt"));
            three(screen)
                && listed
                && text.contains("╭ beta.txt")
                && text.matches(" 1:1 ─").count() == 2
        };
        assert!(
            session.wait_for_screen(BUDGET, titled),
            "the frames at {cols}x{rows} were never titled; screen:\n{}",
            session.screen()
        );
        let before = session.with_screen(|screen| below_the_pill(screen, cols, rows));
        session.send(b"\x1b:View window zoom\r").unwrap();
        assert_nothing_beside_the_zoom(&mut session, "the zoom verb", size);
        session.send(b"\x1b:View window zoom\r").unwrap();
        assert!(
            session.wait_for_screen(BUDGET, |screen| {
                three(screen) && below_the_pill(screen, cols, rows) == before
            }),
            "the second press at {cols}x{rows} did not put the screen back; \
             before:\n{before}\nscreen:\n{}",
            session.screen()
        );
    }
}

/// A window widened by hand with `<C-w>|` squeezes its neighbours to one
/// column each, and each shows as a line down its slot with nothing of
/// its own text. The zoom key then evens the windows out, the sidebar that
/// keeps its width left one column wide and still a line in the first
/// columns, and a second press zooms, with nothing beside the zoomed
/// frame.
#[test]
fn a_window_squeezed_by_hand_shows_as_a_line_until_a_zoom() {
    for size in SIZES {
        let (cols, rows) = size;
        let (_paths, mut session) =
            sidebar_beside_two_files(&format!("zoom-paint-bar-{cols}"), size, FIXED_SIDEBAR);
        session.send(b"\x17|").unwrap();
        let lined = |screen: &vt100::Screen, frames_shown: usize| {
            let found = frames(screen, cols, rows);
            let lines = quiet_lines(screen, cols, rows);
            found.len() == frames_shown
                && found.iter().all(|&frame| titled(screen, frame))
                && lines.iter().any(|&col| col <= 2)
                && stray(screen, cols, rows, &lines).is_none()
        };
        let report = |session: &mut PtySession| {
            session.with_screen(|screen| {
                let lines = quiet_lines(screen, cols, rows);
                (lines.clone(), stray(screen, cols, rows, &lines))
            })
        };
        assert!(
            session.wait_for_screen(BUDGET, |screen| lined(screen, 1)),
            "<C-w>| at {cols}x{rows}: {:?}; screen:\n{}",
            report(&mut session),
            session.screen()
        );
        session.send(b"\x1b:View window zoom\r").unwrap();
        assert!(
            session.wait_for_screen(BUDGET, |screen| lined(screen, 2)),
            "the zoom key after <C-w>| at {cols}x{rows}: {:?}; screen:\n{}",
            report(&mut session),
            session.screen()
        );
        session.send(b"\x1b:View window zoom\r").unwrap();
        assert_nothing_beside_the_zoom(&mut session, "the second press after <C-w>|", size);
    }
}
