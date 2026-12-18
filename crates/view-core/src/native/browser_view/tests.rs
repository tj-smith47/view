#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

#[test]
fn a_bare_word_becomes_https() {
    for (typed, opened) in [
        ("docs.rs", "https://docs.rs"),
        ("rust", "https://rust"),
        ("intranet:8080/x?q=1", "https://intranet:8080/x?q=1"),
        ("  docs.rs/std  ", "https://docs.rs/std"),
        ("例え.jp", "https://例え.jp"),
        ("HTTPS://Docs.rs/std", "https://Docs.rs/std"),
        ("http://[::1]:3000/", "http://[::1]:3000/"),
        ("About:Blank", BLANK),
        ("example.com?q=a b", "https://example.com?q=a%20b"),
        ("docs.rs/a b/c", "https://docs.rs/a%20b/c"),
        (
            "https://docs.rs/search?q=hash map",
            "https://docs.rs/search?q=hash%20map",
        ),
        ("https://example.com/a|b\"c", "https://example.com/a|b\"c"),
    ] {
        assert_eq!(admit_url(typed).as_deref(), Ok(opened), "{typed:?}");
    }
}

#[test]
fn a_bare_loopback_host_opens_over_http() {
    for (typed, opened) in [
        ("localhost", "http://localhost"),
        ("localhost:3000", "http://localhost:3000"),
        ("LocalHost:3000/app?x=1", "http://LocalHost:3000/app?x=1"),
        ("127.0.0.1:8080/path", "http://127.0.0.1:8080/path"),
        ("127.1.2.3", "http://127.1.2.3"),
        ("[::1]:8080", "http://[::1]:8080"),
        ("[::1]/x", "http://[::1]/x"),
        ("https://localhost:3000", "https://localhost:3000"),
        ("128.0.0.1", "https://128.0.0.1"),
        ("localhost.example.com", "https://localhost.example.com"),
    ] {
        assert_eq!(admit_url(typed).as_deref(), Ok(opened), "{typed:?}");
    }
}

#[test]
fn a_malformed_address_is_refused_naming_its_problem() {
    for (typed, problem) in [
        ("::1", "IPv6"),
        ("fe80::1", "IPv6"),
        ("2001:db8::1/x", "IPv6"),
        ("user:pass@example.com", "user name or password"),
        ("https://user:pass@example.com/", "user name or password"),
        ("example.com:", "no port"),
        ("example.com:/path", "no port"),
        ("example.com:80a", "no host"),
        ("docs rs", "no host"),
    ] {
        let refused = admit_url(typed);
        assert!(
            matches!(refused, Err(UrlRefusal::Malformed { .. })),
            "{typed:?}: {refused:?}"
        );
        let said = refused.unwrap_err().to_string();
        assert!(said.contains(problem), "{typed:?}: {said}");
        assert!(!said.contains("refuses"), "{typed:?}: {said}");
    }
}

/// A scheme word with nothing after its colon but digits reads as the
/// scheme it names, and is refused as one, never opened as a host.
#[test]
fn a_known_scheme_word_before_digits_is_refused_as_that_scheme() {
    for (typed, scheme) in [
        ("javascript:1", "javascript"),
        ("JavaScript:1", "javascript"),
        ("data:1", "data"),
        ("file:1", "file"),
    ] {
        assert_eq!(
            admit_url(typed),
            Err(UrlRefusal::Scheme(scheme.to_owned())),
            "{typed:?}"
        );
    }
    assert_eq!(
        admit_url("myhost:8080").as_deref(),
        Ok("https://myhost:8080")
    );
}

#[test]
fn format_characters_in_the_title_and_address_are_not_painted() {
    let mut state = BrowserState::open("https://docs.rs".to_owned());
    assert!(state.take_page(
        state.generation(),
        "https://docs.rs/\u{202e}fdp.exe".to_owned(),
        "safe\u{2066}\u{202e}gnp.exe\u{200b}\u{feff}".to_owned()
    ));
    let mut title = String::new();
    state.write_title(&mut title);
    assert_eq!(title, "safegnp.exe");
    let edge: String = state
        .edge_groups(80)
        .iter()
        .flatten()
        .map(|span| span.text.as_str())
        .collect();
    assert_eq!(edge, "https://docs.rs/fdp.exe");
    // the address the tile holds is the page's, so `yy` copies it as is
    assert_eq!(state.url(), "https://docs.rs/\u{202e}fdp.exe");
}

#[test]
fn an_address_is_typed_on_the_edge_and_its_text_is_kept_whole() {
    let mut state = BrowserState::open("https://docs.rs".to_owned());
    assert!(state.set_mode(BrowseMode::Address));
    for key in ["a", "<Bar>", "b", "\"", "<Space>", "<lt>", "x", "<BS>"] {
        let _ = state.edit_address(key);
    }
    assert_eq!(state.typed(), "a|b\" <");
    let read = |state: &BrowserState, budget: u16| -> Vec<String> {
        state
            .edge_groups(budget)
            .iter()
            .map(|group| group.iter().map(|span| span.text.as_str()).collect())
            .collect()
    };
    assert_eq!(read(&state, 40), ["open", "a|b\" <"]);
    state.paste_address("https://example.com/long/path\n");
    assert_eq!(state.typed(), "a|b\" <https://example.com/long/path");
    // the end of what is typed stays in view as it grows
    let cut = read(&state, 12);
    assert_eq!(cut, ["open", "…g/path"]);
    let _ = state.edit_address("<C-u>");
    assert_eq!(state.typed(), "");
    // `<C-a>` types nothing, and leaving the mode drops the text
    assert!(!state.edit_address("<C-a>"));
    let _ = state.edit_address("q");
    assert!(state.set_mode(BrowseMode::Normal));
    assert_eq!(state.typed(), "");
}

#[test]
fn javascript_file_chrome_and_devtools_urls_are_refused() {
    for (typed, scheme) in [
        ("javascript:alert(1)", "javascript"),
        ("JaVaScRiPt:alert(1)", "javascript"),
        ("  javascript:alert(1)", "javascript"),
        ("file:///etc/passwd", "file"),
        ("FILE:///etc/passwd", "file"),
        ("chrome://settings", "chrome"),
        ("devtools://devtools/bundled/inspector.html", "devtools"),
        ("data:text/html,<script>alert(1)</script>", "data"),
        ("view-source:https://docs.rs", "view-source"),
        ("blob:https://docs.rs/1234", "blob"),
        ("about:config", "about"),
        ("chrome-extension://abc/x", "chrome-extension"),
    ] {
        assert_eq!(
            admit_url(typed),
            Err(UrlRefusal::Scheme(scheme.to_owned())),
            "{typed:?}"
        );
    }
    for typed in [
        "\u{1}javascript:alert(1)",
        "java\nscript:alert(1)",
        "javascript:\0alert(1)",
        "https://docs.rs\n",
        "\u{7f}https://docs.rs",
        "https://docs.rs/\u{9b}x",
        "\tjavascript:alert(1)",
    ] {
        assert_eq!(
            admit_url(typed),
            Err(UrlRefusal::ControlCharacter),
            "{typed:?}"
        );
    }
    for typed in [
        "https://",
        "https:docs.rs",
        "//docs.rs",
        "https://good.example@evil.example/",
        "https://evil.example\\@good.example",
        "docs rs",
        "/etc/passwd",
    ] {
        assert!(
            matches!(admit_url(typed), Err(UrlRefusal::Malformed { .. })),
            "{typed:?}: {:?}",
            admit_url(typed)
        );
    }
    assert_eq!(admit_url("   "), Err(UrlRefusal::Empty));
}

#[test]
fn every_refusal_reads_as_a_notice_a_person_can_act_on() {
    let scheme = UrlRefusal::Scheme("javascript".to_owned()).to_string();
    assert!(scheme.starts_with("The browser "), "{scheme}");
    assert!(scheme.contains("http, https"), "{scheme}");
    assert!(scheme.contains("javascript:"), "{scheme}");
    let malformed = admit_url("https://").unwrap_err().to_string();
    assert!(malformed.contains("https://host/path"), "{malformed}");
    let long = admit_url(&format!("{} x", "a".repeat(500)))
        .unwrap_err()
        .to_string();
    assert!(long.chars().count() < 200, "{long}");
    assert!(UrlRefusal::Empty.to_string().contains(":View browser open"));
    assert!(UrlRefusal::ControlCharacter
        .to_string()
        .contains("control character"));
}

#[test]
fn the_edge_carries_the_address_cut_to_fit_and_the_insert_mark() {
    let mut state = BrowserState::open("https://docs.rs/std/collections/index.html".to_owned());
    let read = |state: &BrowserState, budget: u16| -> Vec<String> {
        state
            .edge_groups(budget)
            .iter()
            .map(|group| group.iter().map(|span| span.text.as_str()).collect())
            .collect()
    };
    assert_eq!(
        read(&state, 80),
        ["https://docs.rs/std/collections/index.html"]
    );
    for budget in [0_u16, 1, 5, 12, 30] {
        let width: u16 = read(&state, budget)
            .iter()
            .map(|group| text_width(group).saturating_add(1))
            .sum::<u16>()
            .saturating_sub(1);
        assert!(width <= budget, "{budget}: {:?}", read(&state, budget));
    }
    assert_eq!(read(&state, 12), ["https://doc…"]);
    assert!(state.set_mode(BrowseMode::Insert));
    assert_eq!(read(&state, 20), ["insert", "https://docs…"]);
    let mut title = String::new();
    state.write_title(&mut title);
    assert_eq!(title, "https://docs.rs/std/collections/index.html");
    assert!(state.take_page(
        state.generation(),
        "https://docs.rs/".to_owned(),
        "Docs.rs".to_owned()
    ));
    title.clear();
    state.write_title(&mut title);
    assert_eq!(title, "Docs.rs");
}

#[test]
fn a_page_is_laid_out_at_a_real_cell_size_with_a_floor_and_a_cap() {
    const HALF: (u32, u32) = (1, 2);
    assert_eq!(
        page_size((80, 24), None, (10, 20)),
        (800, 480),
        "ten by twenty a cell"
    );
    assert_eq!(page_size((80, 24), Some((9, 18)), (9, 18)), (720, 432));
    assert_eq!(
        page_size((80, 24), Some((0, 18)), (10, 20)),
        (800, 480),
        "no cell"
    );
    assert_eq!(page_size((0, 24), None, (10, 20)), (0, 0));
    // half blocks: a cell's width in pixels, and twice that a row
    assert_eq!(page_size((80, 24), Some((8, 17)), HALF), (640, 384));
    assert_eq!(page_size((80, 24), None, HALF), (800, 480));
    // a tile too small to see is scaled up with its shape kept
    let small = page_size((8, 3), None, (10, 20));
    assert_eq!(small, (266, 200));
    assert!(small.0.min(small.1) >= PAGE_MIN_SIDE);
    // a huge tile is scaled down to the cap with its shape kept
    let huge = page_size((400, 100), Some((20, 40)), (20, 40));
    assert!(u64::from(huge.0) * u64::from(huge.1) <= PAGE_MAX_PIXELS);
    let ratio = |(w, h): (u32, u32)| f64::from(w) / f64::from(h);
    assert!((ratio(huge) - 2.0).abs() < 0.01, "{huge:?}");
}

#[test]
fn the_floor_holds_past_the_cap_and_the_long_side_gives_way() {
    for long in [(200_u16, 1_u16), (1, 200)] {
        let cell = (u32::from(long.0), u32::from(long.1));
        let pages = [
            page_size(long, None, (10, 20)),
            page_size((80, 24), Some(cell), cell),
            page_size((80, 24), Some(cell), (1, 2)),
        ];
        for page in pages {
            assert!(page.0.min(page.1) >= PAGE_MIN_SIDE, "{long:?}: {page:?}");
            assert!(
                u64::from(page.0) * u64::from(page.1) <= PAGE_MAX_PIXELS,
                "{long:?}: {page:?}"
            );
        }
    }
}

#[test]
fn hint_labels_stand_where_their_page_pixels_fall_whatever_the_frame_size() {
    let mut state = BrowserState::open("https://example.com/".to_owned());
    // the page is laid out at 800 by 480 over 80 by 24 cells and drawn in
    // half blocks at 80 by 48: labels follow the page, never the frame
    let _ = state.note_size((800, 480), (80, 48), (80, 24));
    let _ = state.begin_hints();
    let placed = state.take_hints(vec![
        HintTarget::new(0, PageRect::new(400, 240, 50, 20)),
        HintTarget::new(1, PageRect::new(10, 460, 50, 20)),
    ]);
    assert_eq!(placed, 2);
    let at: Vec<(u16, u16)> = state
        .shown_hints()
        .iter()
        .map(|mark| (mark.col, mark.row))
        .collect();
    assert_eq!(at, [(40, 12), (1, 23)]);
}
