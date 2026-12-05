//! Every native list a person moves a selection in answers one set of
//! movement keys: the whole set where the list takes no typed text, and the
//! keys that type nothing where letters belong to a query.

use super::*;
use crate::update::list_keys::ListMove;

/// Which set of keys a list answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    /// No typed query: letters move the selection too.
    Plain,
    /// A typed query: letters edit it, and only keys that type nothing
    /// move the selection.
    Query,
}

/// One selection list, opened with `rows` rows and holding the keyboard.
struct List {
    name: &'static str,
    family: Family,
    /// The source file, under `src/`, whose handler answers the list's
    /// keys. [`every_list_answering_movement_keys_is_walked`] reads it.
    source: &'static str,
    /// How many rows the list is opened with.
    rows: usize,
    open: fn(usize) -> Model,
    selected: fn(&Model) -> Option<usize>,
    /// How many rows the list shows, which a page is measured in.
    shown: fn(&Model) -> usize,
    /// What a key sequence beginning with `g` can be in this list.
    g_sequence: GSequence,
}

/// The kind of key sequence beginning with `g` that reaches nvim from a
/// list, which its `g` waits for before it arms a `gg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GSequence {
    /// A user's own mapping, and view's own invocations: the list has a
    /// window of its own, where nvim's cursor is.
    User,
    /// Only view's own invocations, the sequences a floating list holds a
    /// key for.
    View,
    /// None at all. The list of agents swallows every key it does not
    /// name, and the picker's `g` types into its query.
    Neither,
}

/// Every selection list. A list added to view joins by adding a row here,
/// and [`every_list_answering_movement_keys_is_walked`] fails until it does.
const LISTS: &[List] = &[
    List {
        name: "floating tree",
        family: Family::Plain,
        source: "update/tree_keys.rs",
        rows: 60,
        open: floating_tree,
        selected: tree_selected,
        shown: |m| framed_rows(m, 2),
        g_sequence: GSequence::View,
    },
    List {
        name: "tree in its own window",
        family: Family::Plain,
        source: "update/tree_keys.rs",
        rows: 60,
        open: windowed_tree,
        selected: tree_selected,
        shown: |m| window_rows(m, crate::native::geometry::NativeSurface::Tree),
        g_sequence: GSequence::User,
    },
    List {
        name: "key log",
        family: Family::Plain,
        source: "update/key_log.rs",
        rows: 60,
        open: key_log,
        selected: |m| {
            m.overlays().iter().find_map(|overlay| match &overlay.kind {
                OverlayKind::KeyLog(view) => view.view().selected,
                _ => None,
            })
        },
        shown: |m| framed_rows(m, crate::native::key_log::FRAME_ROWS),
        g_sequence: GSequence::View,
    },
    List {
        name: "floating message history",
        family: Family::Plain,
        source: "update/surfaces.rs",
        rows: 60,
        open: floating_history,
        selected: history_row,
        shown: |m| framed_rows(m, 4),
        g_sequence: GSequence::View,
    },
    List {
        name: "message history in its own window",
        family: Family::Plain,
        source: "update/surfaces.rs",
        rows: 60,
        open: windowed_history,
        selected: history_row,
        shown: |m| window_rows(m, crate::native::geometry::NativeSurface::Notifications),
        g_sequence: GSequence::User,
    },
    List {
        name: "list of agents",
        family: Family::Plain,
        source: "update/fleet.rs",
        rows: crate::native::fleet::MAX_AGENTS,
        open: agents,
        selected: |m| m.fleet().list_row(&m.agent_rows()),
        shown: |m| m.agent_rows().len(),
        g_sequence: GSequence::Neither,
    },
    List {
        name: "picker",
        family: Family::Query,
        source: "update/picker_keys.rs",
        rows: 60,
        open: picker,
        selected: |m| {
            m.overlays().iter().find_map(|overlay| match &overlay.kind {
                OverlayKind::Picker(p) => p.view().selected,
                _ => None,
            })
        },
        shown: |m| framed_rows(m, 4),
        g_sequence: GSequence::Neither,
    },
];

/// The keys a list with no typed query answers, and the move each makes.
/// `gg` is pressed as the two `g` events the input layer delivers.
const PLAIN: &[(&str, ListMove)] = &[
    ("j", ListMove::Step(1)),
    ("<Down>", ListMove::Step(1)),
    ("k", ListMove::Step(-1)),
    ("<Up>", ListMove::Step(-1)),
    ("<C-d>", ListMove::HalfPage(1)),
    ("<C-u>", ListMove::HalfPage(-1)),
    ("<PageDown>", ListMove::Page(1)),
    ("<PageUp>", ListMove::Page(-1)),
    ("gg", ListMove::First),
    ("<Home>", ListMove::First),
    ("G", ListMove::Last),
    ("<End>", ListMove::Last),
];

/// The keys a list with a typed query answers, and the move each makes.
const QUERY: &[(&str, ListMove)] = &[
    ("<Down>", ListMove::Step(1)),
    ("<C-n>", ListMove::Step(1)),
    ("<Up>", ListMove::Step(-1)),
    ("<C-p>", ListMove::Step(-1)),
    ("<PageDown>", ListMove::Page(1)),
    ("<PageUp>", ListMove::Page(-1)),
    ("<Home>", ListMove::First),
    ("<End>", ListMove::Last),
];

/// Letters a query list types into its query, where a list with no query
/// moves its selection with them.
const QUERY_LETTERS: [&str; 4] = ["j", "k", "g", "G"];

/// Source files that write one of [`MOVEMENT_MARKS`] and are no selection
/// list, with their grounds.
const NOT_SELECTION_LISTS: &[(&str, &str)] = &[
    (
        "update/list_keys.rs",
        "the shared reading of the movement keys itself",
    ),
    (
        "update/resize.rs",
        "resize mode: the arrows and hjkl move a window's border",
    ),
    ("update/media.rs", "the media tile: the arrows seek"),
    (
        "update/route.rs",
        "the agent transcript's page keys scroll its text, and a key that reaches past a waiting permission",
    ),
    (
        "update/hand_off.rs",
        "nvim's window commands: `<C-w><C-d>` splits to a definition",
    ),
    ("update/browser.rs", "the browser tile: the keys scroll the page"),
    (
        "update/ai.rs",
        "the agent panel: `<C-d>` clears the crash banner",
    ),
];

fn real_presses(key: &str) -> Vec<&str> {
    if key.starts_with('<') {
        return vec![key];
    }
    key.char_indices()
        .map(|(at, ch)| &key[at..at + ch.len_utf8()])
        .collect()
}

#[test]
fn every_selection_list_answers_its_familys_movement_keys() {
    for list in LISTS {
        let keys = match list.family {
            Family::Plain => PLAIN,
            Family::Query => QUERY,
        };
        let (first, last) = match list.family {
            Family::Plain => ("gg", "G"),
            Family::Query => ("<Home>", "<End>"),
        };
        for &(key, to) in keys {
            let mut m = (list.open)(list.rows);
            let n = list.rows;
            let down = to.delta(1) > 0;
            let seat = if down { first } else { last };
            for press_ in real_presses(seat) {
                let _ = press(&mut m, press_);
            }
            let start = if down { 0 } else { n - 1 };
            assert_eq!(
                (list.selected)(&m),
                Some(start),
                "{}: the walk could not seat the selection at {start}",
                list.name
            );
            let shown = (list.shown)(&m);
            assert!(shown > 0, "{}: the list shows no rows", list.name);
            let expected = start.saturating_add_signed(to.delta(shown)).min(n - 1);
            for press_ in real_presses(key) {
                let _ = press(&mut m, press_);
            }
            assert_eq!(
                (list.selected)(&m),
                Some(expected),
                "{}: `{key}` ({to:?}, {shown} rows shown) from row {start}",
                list.name
            );
        }
        if list.family == Family::Query {
            for letter in QUERY_LETTERS {
                let mut m = (list.open)(list.rows);
                let before = (list.selected)(&m);
                let _ = press(&mut m, letter);
                assert_eq!(
                    m.picker_mut().map(|p| p.query().to_string()),
                    Some(letter.to_string()),
                    "{}: `{letter}` belongs to the query",
                    list.name
                );
                assert_eq!((list.selected)(&m), before, "{}: `{letter}`", list.name);
            }
        }
    }
}

/// What a source that answers the movement keys writes: a call to the
/// shared reading, or one of the keys in a match or a key table of its own.
const MOVEMENT_MARKS: [&str; 4] = ["list_keys::plain(", "\"<Down>\"", "\"<C-d>\"", "\"j\" =>"];

/// A list that answers the movement keys reaches them through
/// `list_keys::plain`, or names one of [`MOVEMENT_MARKS`] in a key table or
/// a match of its own. Each source doing either is a row of [`LISTS`] or
/// of [`NOT_SELECTION_LISTS`], so a new list is walked or excused by name.
#[test]
fn every_list_answering_movement_keys_is_walked() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found: Vec<String> = Vec::new();
    let mut stack = vec![src.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("the crate's own source tree") {
            let path = entry.expect("a readable directory entry").path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            // a `tests.rs` or a file under a `tests` directory is test code
            // whole, with no boundary line of its own to cut at
            if path.extension().is_none_or(|ext| ext != "rs")
                || path.file_name().is_some_and(|name| name == "tests.rs")
                || path.components().any(|part| part.as_os_str() == "tests")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("a readable source file");
            // cut at the test module: a test-only key table above it is the
            // list's own documented keys, and is read with the handler
            let production = text
                .split("\n#[cfg(test)]\nmod ")
                .next()
                .unwrap_or_default();
            if MOVEMENT_MARKS.iter().any(|mark| production.contains(mark)) {
                let relative = path.strip_prefix(&src).expect("under src");
                found.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    assert!(
        found.len() >= 4,
        "the walk found nothing, so it proves nothing: {found:?}"
    );
    for file in &found {
        assert!(
            LISTS.iter().any(|list| list.source == file)
                || NOT_SELECTION_LISTS.iter().any(|(name, _)| name == file),
            "{file} answers the movement keys and is neither a row of LISTS nor of \
             NOT_SELECTION_LISTS"
        );
    }
    for named in LISTS
        .iter()
        .map(|list| list.source)
        .chain(NOT_SELECTION_LISTS.iter().map(|(name, _)| *name))
    {
        assert!(
            found.iter().any(|file| file == named),
            "{named} is named and answers no movement key"
        );
    }
}

/// The rows a framed overlay holding the keyboard shows, past `chrome`.
fn framed_rows(m: &Model, chrome: u16) -> usize {
    m.focused_overlay().map_or(0, |overlay| {
        usize::from(m.overlay_rect(overlay).height.saturating_sub(chrome))
    })
}

/// The rows the window of `surface` shows.
fn window_rows(m: &Model, surface: crate::native::geometry::NativeSurface) -> usize {
    m.engine
        .grids()
        .native_window_size(surface)
        .map_or(0, |(_, height)| usize::from(height))
}

fn tree_entries(rows: usize) -> Vec<crate::native::tree::TreeEntry> {
    (0..rows)
        .map(|i| crate::native::tree::TreeEntry::new(format!("f{i:02}.rs").into(), false, 0))
        .collect()
}

fn scan_of(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::TreeScan { generation, .. } => Some(*generation),
            _ => None,
        })
        .expect("opening the tree must issue its scan")
}

fn floating_tree(rows: usize) -> Model {
    let mut m = Model::with_term_size(80, 24);
    let effects = update(&mut m, tree_toggle());
    let _ = update(
        &mut m,
        Msg::TreeScanResult {
            generation: scan_of(&effects),
            entries: tree_entries(rows),
        },
    );
    m
}

fn windowed_tree(rows: usize) -> Model {
    let mut m = windowed_tree_model();
    let effects = update(&mut m, tree_toggle());
    let _ = update(
        &mut m,
        Msg::TreeScanResult {
            generation: scan_of(&effects),
            entries: tree_entries(rows),
        },
    );
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: opened_generation(&effects),
            surface: crate::native::geometry::NativeSurface::Tree,
            win: TREE_WIN,
        },
    );
    let _ = update(&mut m, tree_window_placed());
    m
}

fn tree_selected(m: &Model) -> Option<usize> {
    m.overlays().iter().find_map(|overlay| match &overlay.kind {
        OverlayKind::Tree(tree) => tree.view().selected,
        _ => None,
    })
}

fn key_log(rows: usize) -> Model {
    let mut m = Model::with_term_size(80, 24);
    // the focus that enters the log logs its own row
    for i in 1..rows {
        m.key_log.log.push(crate::native::key_log::Fired::User {
            lhs: format!("#{i}"),
            owner: None,
        });
    }
    let _ = update(&mut m, feature_invoke("keys", "focus"));
    m
}

fn record_notices(m: &mut Model, rows: usize) {
    let _ = m
        .engine
        .messages
        .resolve_startup_hold(crate::native::toast::HoldOutcome::Release);
    for i in 0..rows {
        let family = format!("view: line {i} ");
        let _ = m
            .engine
            .record_native_notice_once(&family, format!("{family}is standing."));
    }
}

fn floating_history(rows: usize) -> Model {
    let mut m = Model::with_term_size(80, 24);
    record_notices(&mut m, rows);
    open_history(&mut m);
    m
}

fn windowed_history(rows: usize) -> Model {
    let mut m = windowed_notifications_model();
    record_notices(&mut m, rows);
    let effects = update(&mut m, notifications_toggle());
    let _ = update(
        &mut m,
        Msg::NativeWindowOpened {
            generation: opened_generation(&effects),
            surface: crate::native::geometry::NativeSurface::Notifications,
            win: NOTIFICATIONS_WIN,
        },
    );
    let _ = update(&mut m, notifications_window_placed());
    m
}

fn history_row(m: &Model) -> Option<usize> {
    m.overlays().iter().find_map(|overlay| match &overlay.kind {
        OverlayKind::MessageHistory(state) => state.view(m.utc_offset_secs()).selected,
        _ => None,
    })
}

fn agents(rows: usize) -> Model {
    let mut m = fleet_model();
    while m.fleet().count() < rows {
        let _ = m
            .fleet_mut()
            .add(crate::native::ai_panel::AiPanelState::new());
    }
    assert_eq!(m.fleet().count(), rows, "the fleet did not grow to {rows}");
    let _ = update(&mut m, feature_invoke("ai", "agents"));
    m
}

fn picker(rows: usize) -> Model {
    let mut m = Model::with_term_size(80, 24);
    let _ = update(&mut m, feature_invoke("picker", "files"));
    let generation = m.picker_mut().expect("the picker opens").generation();
    let items = (0..rows)
        .map(|i| crate::native::picker::PickerItem::new(format!("f{i:02}.rs")))
        .collect();
    let _ = update(&mut m, Msg::PickerResults { generation, items });
    m
}

/// A `<C-w>` held in the tree's window makes the key after it a window
/// command, `<C-d>` and `<C-u>` included: neither moves the selection.
#[test]
fn a_held_ctrl_w_takes_the_half_page_keys_as_window_commands() {
    for follower in ["<C-d>", "<C-u>", "j", "G"] {
        let mut m = windowed_tree(60);
        let _ = press(&mut m, "<C-d>");
        let before = tree_selected(&m);
        let _ = press(&mut m, "<C-w>");
        let _ = press(&mut m, follower);
        assert_eq!(
            tree_selected(&m),
            before,
            "`<C-w>{follower}` moved the tree"
        );
        assert_eq!(m.pending_chord, None, "`<C-w>{follower}` left a chord held");
    }
}

/// Any key after a lone `g` spends it, so `ga` asks for a name the way `a`
/// does and the next `g` is a first `g` again.
#[test]
fn a_key_after_a_lone_g_in_the_tree_spends_it() {
    let mut m = floating_tree(60);
    let _ = press(&mut m, "G");
    let _ = press(&mut m, "g");
    let effects = press(&mut m, "a");
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Rpc(RpcCall::TreeCreatePrompt { .. }))),
        "{effects:?}"
    );
    let _ = press(&mut m, "g");
    assert_eq!(
        tree_selected(&m),
        Some(59),
        "a spent `g` made this one a `gg`"
    );
    let _ = press(&mut m, "g");
    assert_eq!(tree_selected(&m), Some(0));
}

/// Whether the documented `key` is a movement key, which the walks below
/// hold to moving the selection: a page step sets `dirty` even where it
/// moves nothing.
fn moves_the_selection(key: &str) -> bool {
    real_presses(key)
        .first()
        .is_some_and(|first| crate::update::list_keys::plain(first, false).is_some())
}

/// The walk behind `TREE_KEYS`: every key it documents, pressed as the key
/// events the input layer builds, does something in both placements.
#[test]
fn every_documented_tree_key_answers_a_real_keystroke() {
    for (key, what) in crate::update::tree_keys::TREE_KEYS {
        for open in [floating_tree as fn(usize) -> Model, windowed_tree] {
            let mut m = open(60);
            // from the middle, so a key moving either way has somewhere to go
            let _ = press(&mut m, "<C-d>");
            let before = tree_selected(&m);
            m.dirty = false;
            let mut effects = Vec::new();
            for notation in real_presses(key) {
                effects = press(&mut m, notation);
            }
            if moves_the_selection(key) {
                assert_ne!(
                    tree_selected(&m),
                    before,
                    "`{key}` ({what}) is documented and moves nothing"
                );
            } else {
                assert!(
                    !effects.is_empty() || m.dirty,
                    "`{key}` ({what}) is documented but does nothing when pressed"
                );
            }
        }
    }
}

/// The walk behind `AGENT_LIST_KEYS`: every key it documents, pressed as
/// the key events the input layer builds, does something in the open list.
#[test]
fn every_documented_agent_list_key_answers_a_real_keystroke() {
    for (key, what) in crate::update::fleet::AGENT_LIST_KEYS {
        let mut m = agents(4);
        let _ = press(&mut m, "j");
        let before = (m.fleet().list_row(&m.agent_rows()), m.fleet().count());
        m.dirty = false;
        let mut effects = Vec::new();
        for notation in real_presses(key) {
            effects = press(&mut m, notation);
        }
        let after = (m.fleet().list_row(&m.agent_rows()), m.fleet().count());
        if moves_the_selection(key) {
            assert_ne!(
                after.0, before.0,
                "`{key}` ({what}) is documented and moves nothing"
            );
        } else {
            assert!(
                before != after || !effects.is_empty() || m.dirty,
                "`{key}` ({what}) is documented but does nothing when pressed"
            );
        }
    }
}

/// How long the walk's nvim waits for the rest of a key sequence.
const G_TIMEOUT: Duration = Duration::from_millis(700);

/// Teaches `m` a key sequence beginning with `g` of the kind `list` holds,
/// and answers the two keys that spell it, `None` where no such sequence
/// can reach nvim from the list.
fn teach_g_sequence(m: &mut Model, list: &List) -> Option<[&'static str; 2]> {
    let keys = match list.g_sequence {
        GSequence::Neither => return None,
        GSequence::User => {
            m.submit_hold
                .learn_user_keys(&["gb".to_string()], Some(G_TIMEOUT));
            ["g", "b"]
        }
        GSequence::View => {
            m.submit_hold.learn_user_keys(&[], Some(G_TIMEOUT));
            let _ = update(
                m,
                Msg::MappingsClaimed {
                    claimed: vec![crate::native::mappings::MappingClaim::new(
                        "window", "gz", false,
                    )
                    .with_keys(Some("gz".to_string()))],
                    colon_mapped: false,
                    generation: 0,
                },
            );
            ["g", "z"]
        }
    };
    Some(keys)
}

/// The keys `effects` sends nvim, in order.
fn inputs(effects: &[Effect]) -> Vec<&str> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Rpc(RpcCall::Input { notation }) => Some(notation.as_str()),
            _ => None,
        })
        .collect()
}

/// The bound the key sequence `effects` holds is waited on for, and its
/// generation.
fn sequence_expiry(effects: &[Effect]) -> Option<(Duration, u64)> {
    effects.iter().find_map(|effect| match effect {
        Effect::ScheduleSequenceExpiry { after, generation } => Some((*after, *generation)),
        _ => None,
    })
}

/// A `g` that begins a key sequence reaching nvim from a list waits for it
/// the way any other prefix key does, and the sequence goes to nvim whole.
/// A `g` that turns out to begin nothing is the first `g` of a `gg`
/// whether the second `g` or the timeout ends the wait.
#[test]
fn a_g_beginning_a_key_sequence_waits_for_it_and_gg_still_selects_the_first_row() {
    let mut taught = 0;
    for list in LISTS {
        let last = list.rows - 1;
        let mut m = (list.open)(list.rows);
        let Some([first, second]) = teach_g_sequence(&mut m, list) else {
            continue;
        };
        taught += 1;
        let _ = press(&mut m, "G");
        let held = press(&mut m, first);
        assert_eq!((list.selected)(&m), Some(last), "{}: `g` moved", list.name);
        assert_eq!(
            sequence_expiry(&held).map(|(after, _)| after),
            Some(G_TIMEOUT),
            "{}: the held `g` waits on nvim's own timeout: {held:?}",
            list.name
        );
        assert!(inputs(&held).is_empty(), "{}: {held:?}", list.name);
        let sent = press(&mut m, second);
        assert_eq!(
            inputs(&sent),
            [first, second],
            "{}: `{first}{second}` reaches nvim whole",
            list.name
        );

        let mut m = (list.open)(list.rows);
        let _ = teach_g_sequence(&mut m, list);
        let _ = press(&mut m, "G");
        let _ = press(&mut m, "g");
        let effects = press(&mut m, "g");
        assert_eq!((list.selected)(&m), Some(0), "{}: `gg`", list.name);
        assert!(inputs(&effects).is_empty(), "{}: {effects:?}", list.name);

        let mut m = (list.open)(list.rows);
        let _ = teach_g_sequence(&mut m, list);
        let _ = press(&mut m, "G");
        let held = press(&mut m, "g");
        let (_, generation) = sequence_expiry(&held).expect("the held `g` waits");
        let _ = update(&mut m, Msg::SequenceExpired { generation });
        assert_eq!(
            (list.selected)(&m),
            Some(last),
            "{}: the timeout",
            list.name
        );
        let _ = press(&mut m, "g");
        assert_eq!(
            (list.selected)(&m),
            Some(0),
            "{}: a `g` that outwaited the timeout is the first of a `gg`",
            list.name
        );
    }
    assert_eq!(taught, 5, "every list but the agents and the picker");
}

/// With no key sequence beginning with `g`, a `g` waits on nothing.
#[test]
fn a_g_no_sequence_begins_arms_its_gg_at_once() {
    for list in LISTS.iter().filter(|list| list.family == Family::Plain) {
        let mut m = (list.open)(list.rows);
        let _ = press(&mut m, "G");
        let effects = press(&mut m, "g");
        assert_eq!(
            sequence_expiry(&effects),
            None,
            "{}: {effects:?}",
            list.name
        );
        let _ = press(&mut m, "g");
        assert_eq!((list.selected)(&m), Some(0), "{}: `gg`", list.name);
    }
}

/// A `g` the list holds is spent by a line typed on nvim's command line,
/// which goes past the list's own keys.
#[test]
fn a_line_typed_on_the_command_line_spends_a_pending_g() {
    for list in LISTS
        .iter()
        .filter(|list| list.g_sequence != GSequence::Neither)
    {
        let last = list.rows - 1;
        let mut m = (list.open)(list.rows);
        m.engine.mode.current = "normal".to_string();
        let _ = press(&mut m, "G");
        let _ = press(&mut m, "g");
        let mut typed = Vec::new();
        for key in [":", "w", "<CR>"] {
            typed.extend(press(&mut m, key));
        }
        assert_eq!(inputs(&typed), [":", "w", "<CR>"], "{}", list.name);
        let _ = press(&mut m, "g");
        assert_eq!(
            (list.selected)(&m),
            Some(last),
            "{}: `g:w<CR>g` is no `gg`",
            list.name
        );
    }
}

/// A `g` the tree holds is spent when the keyboard leaves its window, by a
/// click or anything else that moves nvim's cursor.
#[test]
fn leaving_the_trees_window_spends_a_pending_g() {
    let mut m = windowed_tree(60);
    let _ = press(&mut m, "G");
    let _ = press(&mut m, "g");
    for grid in [2, TREE_GRID] {
        let _ = update(
            &mut m,
            Msg::Redraw(vec![
                UiEvent::GridCursorGoto {
                    grid,
                    row: 0,
                    col: 0,
                },
                UiEvent::Flush,
            ]),
        );
    }
    assert_eq!(
        m.focus(),
        Focus::Pane(crate::native::geometry::NativeSurface::Tree)
    );
    let _ = press(&mut m, "g");
    assert_eq!(tree_selected(&m), Some(59), "the `g` outlived the focus");
}

/// A `g` the list of agents holds is spent when the list closes, so the
/// list opens again holding none. It opens on its first row, where a `gg`
/// moves nothing, so the walk reads the list's own state.
#[test]
fn closing_the_list_of_agents_spends_a_pending_g() {
    let mut m = agents(4);
    let _ = press(&mut m, "j");
    let _ = press(&mut m, "g");
    let _ = update(&mut m, feature_invoke("ai", "agents"));
    assert_eq!(m.fleet().list_selected(), None, "the list closed");
    let _ = update(&mut m, feature_invoke("ai", "agents"));
    assert!(m.fleet().list_selected().is_some(), "the list opened");
    assert!(!m.fleet_mut().take_g(), "the `g` outlived the list");
}
