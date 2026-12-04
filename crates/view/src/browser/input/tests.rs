#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

fn events(notation: &str) -> Vec<(&'static str, Value)> {
    key_events(notation)
        .commands
        .into_iter()
        .map(|cmd| (cmd.method, cmd.params))
        .collect()
}

const KEY: &str = "Input.dispatchKeyEvent";

fn typed(key: &str, code: &str, vk: u32, text: &str, modifiers: u8) -> Vec<(&'static str, Value)> {
    vec![
        (
            KEY,
            json!({ "type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk,
                    "text": text, "unmodifiedText": text, "modifiers": modifiers }),
        ),
        (
            KEY,
            json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk,
                    "modifiers": modifiers }),
        ),
    ]
}

fn raw(key: &str, code: &str, vk: u32, modifiers: u8) -> Vec<(&'static str, Value)> {
    vec![
        (
            KEY,
            json!({ "type": "rawKeyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk,
                    "modifiers": modifiers }),
        ),
        (
            KEY,
            json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk,
                    "modifiers": modifiers }),
        ),
    ]
}

#[test]
fn key_notation_maps_to_dispatch_key_event() {
    assert_eq!(events("a"), typed("a", "KeyA", 65, "a", 0));
    assert_eq!(events("A"), typed("A", "KeyA", 65, "A", SHIFT));
    assert_eq!(events("7"), typed("7", "Digit7", 55, "7", 0));
    assert_eq!(events("!"), typed("!", "Digit1", 49, "!", SHIFT));
    assert_eq!(events("/"), typed("/", "Slash", 191, "/", 0));
    assert_eq!(events("~"), typed("~", "Backquote", 192, "~", SHIFT));
    assert_eq!(events(" "), typed(" ", "Space", 32, " ", 0));
    assert_eq!(events("<Space>"), typed(" ", "Space", 32, " ", 0));
    assert_eq!(events("<lt>"), typed("<", "Comma", 188, "<", SHIFT));
    assert_eq!(events("<Bslash>"), typed("\\", "Backslash", 220, "\\", 0));
    assert_eq!(events("<Bar>"), typed("|", "Backslash", 220, "|", SHIFT));
    assert_eq!(events("<CR>"), typed("Enter", "Enter", 13, "\r", 0));
    assert_eq!(
        events("<cr>"),
        typed("Enter", "Enter", 13, "\r", 0),
        "names in any case"
    );
    assert_eq!(events("<BS>"), raw("Backspace", "Backspace", 8, 0));
    assert_eq!(events("<Tab>"), raw("Tab", "Tab", 9, 0));
    assert_eq!(events("<S-Tab>"), raw("Tab", "Tab", 9, SHIFT));
    assert_eq!(events("<Esc>"), raw("Escape", "Escape", 27, 0));
    assert_eq!(events("<Up>"), raw("ArrowUp", "ArrowUp", 38, 0));
    assert_eq!(events("<Down>"), raw("ArrowDown", "ArrowDown", 40, 0));
    assert_eq!(events("<Left>"), raw("ArrowLeft", "ArrowLeft", 37, 0));
    assert_eq!(events("<Right>"), raw("ArrowRight", "ArrowRight", 39, 0));
    assert_eq!(
        events("<S-Right>"),
        raw("ArrowRight", "ArrowRight", 39, SHIFT)
    );
    assert_eq!(events("<Home>"), raw("Home", "Home", 36, 0));
    assert_eq!(events("<End>"), raw("End", "End", 35, 0));
    assert_eq!(events("<PageUp>"), raw("PageUp", "PageUp", 33, 0));
    assert_eq!(events("<PageDown>"), raw("PageDown", "PageDown", 34, 0));
    assert_eq!(events("<Del>"), raw("Delete", "Delete", 46, 0));
    assert_eq!(events("<Insert>"), raw("Insert", "Insert", 45, 0));
    assert_eq!(events("<F1>"), raw("F1", "F1", 112, 0));
    assert_eq!(events("<F5>"), raw("F5", "F5", 116, 0));
    assert_eq!(events("<F24>"), raw("F24", "F24", 135, 0));
    assert_eq!(events("<C-a>"), raw("a", "KeyA", 65, CTRL));
    assert_eq!(
        events("<c-A>"),
        raw("a", "KeyA", 65, CTRL),
        "Ctrl with a capital is nvim's <C-a>"
    );
    assert_eq!(events("<C-S-a>"), raw("A", "KeyA", 65, CTRL | SHIFT));
    assert_eq!(events("<M-x>"), raw("x", "KeyX", 88, ALT));
    assert_eq!(events("<A-x>"), raw("x", "KeyX", 88, ALT));
    assert_eq!(events("<D-s>"), raw("s", "KeyS", 83, META));
    assert_eq!(
        events("<C-CR>"),
        raw("Enter", "Enter", 13, CTRL),
        "Ctrl suppresses the text"
    );
    assert_eq!(
        events("<M-C-Up>"),
        raw("ArrowUp", "ArrowUp", 38, ALT | CTRL)
    );
    assert_eq!(events("<C-->"), raw("-", "Minus", 189, CTRL));
    assert_eq!(events("<C-Space>"), raw(" ", "Space", 32, CTRL));
    assert_eq!(
        events("<S-é>"),
        vec![("Input.insertText", json!({ "text": "é" }))]
    );

    let mut hi = typed("h", "KeyH", 72, "h", 0);
    hi.extend(typed("i", "KeyI", 73, "i", 0));
    assert_eq!(events("hi"), hi, "plain text is each key in turn");
    let mut mixed = typed("x", "KeyX", 88, "x", 0);
    mixed.extend(typed("Enter", "Enter", 13, "\r", 0));
    assert_eq!(events("x<CR>"), mixed);

    for text in ["é", "漢", "🙂", "ß"] {
        assert_eq!(
            events(text),
            vec![("Input.insertText", json!({ "text": text }))],
            "{text}"
        );
    }
    assert_eq!(events("a漢").len(), 3);
}

/// The events typing each character of `text` in turn.
fn literal(text: &str) -> Vec<(&'static str, Value)> {
    text.chars().flat_map(|c| events(&c.to_string())).collect()
}

#[test]
fn an_unknown_name_types_its_characters_and_an_unsendable_key_is_reported() {
    for notation in ["<Nope>", "<F0>", "<C->", "<>", "<S-Nope>", "<Ctrl-w>"] {
        let sent = key_events(notation);
        assert_eq!(sent.unsent, Vec::<String>::new(), "{notation:?}");
        assert_eq!(events(notation), literal(notation), "{notation:?}");
    }
    let mut around = literal("x");
    around.extend(literal("y"));
    let sent = key_events("x<C-é>y");
    assert_eq!(sent.unsent, vec!["<C-é>".to_string()]);
    assert_eq!(
        events("x<C-é>y"),
        around,
        "the keys around it are still sent"
    );
    for notation in ["<M-漢>", "<F25>", "<F37>", "<D-🙂>"] {
        let sent = key_events(notation);
        assert_eq!(sent.commands, Vec::new(), "{notation:?}");
        assert_eq!(sent.unsent, vec![notation.to_string()], "{notation:?}");
    }
    let empty = key_events("");
    assert!(empty.commands.is_empty() && empty.unsent.is_empty());
    assert_eq!(
        events("<"),
        typed("<", "Comma", 188, "<", SHIFT),
        "a lone < is the character"
    );
}

#[test]
fn shift_types_the_shifted_character() {
    assert_eq!(events("<S-1>"), typed("!", "Digit1", 49, "!", SHIFT));
    assert_eq!(events("<S-0>"), typed(")", "Digit0", 48, ")", SHIFT));
    assert_eq!(events("<S-/>"), typed("?", "Slash", 191, "?", SHIFT));
    assert_eq!(events("<S-;>"), typed(":", "Semicolon", 186, ":", SHIFT));
    assert_eq!(events("<S-!>"), typed("!", "Digit1", 49, "!", SHIFT));
    assert_eq!(events("<C-S-2>"), raw("@", "Digit2", 50, CTRL | SHIFT));
}

#[test]
fn command_chords_carry_their_editing_command() {
    let commands = |notation: &str| events(notation)[0].1.get("commands").cloned();
    for (notation, command) in [
        ("<D-a>", "selectAll"),
        ("<D-c>", "copy"),
        ("<D-x>", "cut"),
        ("<D-v>", "paste"),
        ("<D-z>", "undo"),
        ("<D-S-z>", "redo"),
        ("<D-Left>", "moveToLeftEndOfLine"),
        ("<D-Right>", "moveToRightEndOfLine"),
        ("<D-Up>", "moveToBeginningOfDocument"),
        ("<D-Down>", "moveToEndOfDocument"),
        ("<D-BS>", "deleteToBeginningOfLine"),
    ] {
        assert_eq!(commands(notation), Some(json!([command])), "{notation}");
        assert_eq!(events(notation)[1].1.get("commands"), None, "{notation}");
    }
    for notation in ["<C-a>", "<D-q>", "<D-C-a>", "a", "<M-v>"] {
        assert_eq!(commands(notation), None, "{notation}");
    }
}

#[test]
fn a_drag_holds_its_buttons_and_a_double_click_counts_two() {
    let left = MouseButton::Left.bit();
    let drag = mouse_at(
        (1, 1),
        (8.0, 16.0),
        1.0,
        MouseButton::Left,
        MouseKind::Moved,
        left,
        0,
    );
    assert_eq!(
        drag.params,
        json!({ "type": "mouseMoved", "x": 12.0, "y": 24.0, "button": "left", "buttons": 1,
                "modifiers": 0 })
    );
    let second = mouse_at(
        (1, 1),
        (8.0, 16.0),
        1.0,
        MouseButton::Left,
        MouseKind::Pressed,
        left,
        2,
    );
    assert_eq!(second.params["clickCount"], 2);
    let up = mouse_at(
        (1, 1),
        (8.0, 16.0),
        1.0,
        MouseButton::Left,
        MouseKind::Released,
        MouseButton::Right.bit(),
        2,
    );
    assert_eq!(
        (
            up.params["clickCount"].clone(),
            up.params["buttons"].clone()
        ),
        (json!(2), json!(2))
    );
}

/// The quoted members of `const NAME` in `source`, up to the `];` that
/// closes it.
fn quoted_members(source: &str, name: &str) -> Vec<String> {
    let start = source
        .find(&format!("const {name}"))
        .unwrap_or_else(|| panic!("{name} not found"));
    let body = &source[start..];
    let body = &body[body.find('=').unwrap()..body.find("];").unwrap()];
    body.split('"')
        .skip(1)
        .step_by(2)
        .map(String::from)
        .collect()
}

#[test]
fn every_named_key_the_notation_has_is_mapped() {
    let source = include_str!("../../../../view-core/src/native/keys.rs");
    let names = quoted_members(source, "NAMED_KEYS");
    assert!(
        names.len() >= 16 && names.iter().any(|n| n == "CR"),
        "{names:?}"
    );
    let unmapped: &[&str] = &[];
    for name in &names {
        let notation = format!("<{name}>");
        assert_eq!(
            key_events(&notation).commands.is_empty(),
            unmapped.contains(&name.as_str()),
            "{notation} is neither mapped nor listed as unmapped"
        );
    }
    for name in quoted_members(source, "NAMED_PRINTABLES") {
        if name.starts_with('<') {
            assert!(!key_events(&name).commands.is_empty(), "{name}");
        }
    }
    for n in 1..=24 {
        assert!(!key_events(&format!("<F{n}>")).commands.is_empty(), "F{n}");
    }
    for c in ' '..='~' {
        let events = events(&c.to_string());
        assert!(
            events.iter().all(|(method, _)| *method == KEY) && events.len() == 2,
            "every printable ASCII character is a US key: {c:?}"
        );
    }
    for prefix in ["S-", "C-", "M-", "A-", "D-"] {
        let bits = events(&format!("<{prefix}Tab>"))[0].1["modifiers"]
            .as_u64()
            .unwrap();
        let want = match prefix {
            "S-" => SHIFT,
            "C-" => CTRL,
            "D-" => META,
            _ => ALT,
        };
        assert_eq!(bits, u64::from(want), "{prefix}");
    }
}

#[test]
fn cell_to_css_pixel_mapping_honours_scale() {
    assert_eq!(
        css_point((0, 0), (8.0, 16.0), 1.0),
        (4.0, 8.0),
        "the centre of the first cell"
    );
    assert_eq!(css_point((10, 5), (8.0, 16.0), 2.0), (42.0, 44.0));
    assert_eq!(
        css_point((10, 5), (8.0, 16.0), 0.0),
        (84.0, 88.0),
        "an unusable scale reads as 1"
    );
    assert_eq!(css_point((10, 5), (8.0, 16.0), f64::NAN), (84.0, 88.0));
    assert_eq!(css_point((10, 5), (8.0, 16.0), -2.0), (84.0, 88.0));
    let far = css_point(
        (u16::MAX, u16::MAX),
        (f64::from(u32::MAX), f64::from(u32::MAX)),
        1.0,
    );
    assert!(far.0.is_finite() && far.1.is_finite());

    let press = mouse_at(
        (10, 5),
        (8.0, 16.0),
        2.0,
        MouseButton::Left,
        MouseKind::Pressed,
        1,
        1,
    );
    assert_eq!(press.method, "Input.dispatchMouseEvent");
    assert_eq!(
        press.params,
        json!({ "type": "mousePressed", "x": 42.0, "y": 44.0, "button": "left", "buttons": 1,
                "clickCount": 1, "modifiers": 0 })
    );
    let release = mouse_at(
        (10, 5),
        (8.0, 16.0),
        2.0,
        MouseButton::Right,
        MouseKind::Released,
        0,
        1,
    );
    assert_eq!(
        release.params,
        json!({ "type": "mouseReleased", "x": 42.0, "y": 44.0, "button": "right", "buttons": 0,
                "clickCount": 1, "modifiers": 0 })
    );
    let middle = mouse_at(
        (0, 0),
        (8.0, 16.0),
        1.0,
        MouseButton::Middle,
        MouseKind::Pressed,
        4,
        1,
    );
    assert_eq!(middle.params["buttons"], 4);
    let moved = mouse_at(
        (1, 1),
        (8.0, 16.0),
        1.0,
        MouseButton::None,
        MouseKind::Moved,
        0,
        0,
    );
    assert_eq!(
        moved.params,
        json!({ "type": "mouseMoved", "x": 12.0, "y": 24.0, "button": "none", "buttons": 0,
                "modifiers": 0 })
    );
    let wheel = wheel_at((1, 1), (8.0, 16.0), 1.0, (0.0, 120.0));
    assert_eq!(
        wheel.params,
        json!({ "type": "mouseWheel", "x": 12.0, "y": 24.0, "deltaX": 0.0, "deltaY": 120.0,
                "modifiers": 0 })
    );
    let bad = wheel_at((1, 1), (8.0, 16.0), 1.0, (f64::NAN, f64::INFINITY));
    assert_eq!(
        (bad.params["deltaX"].clone(), bad.params["deltaY"].clone()),
        (json!(0.0), json!(0.0))
    );
}
