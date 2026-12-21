#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use view_core::native::browser_view::{HintTarget, PageRect};

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn photo() -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../view-native/tests/fixtures/image/photo.jpg");
    std::fs::read(path).unwrap()
}

fn frame_json(data: &str, ack: i64) -> String {
    format!(
        r#"{{"method":"Page.screencastFrame","sessionId":"S1","params":{{"data":"{data}","sessionId":{ack},"metadata":{{"offsetTop":0,"pageScaleFactor":1.5,"deviceWidth":800,"deviceHeight":600,"scrollOffsetX":0,"scrollOffsetY":120.5,"timestamp":1700000000.25}}}}}}"#
    )
}

#[test]
fn a_command_serialises_with_id_and_session() {
    let bytes = encode(
        7,
        Some("SESS"),
        "Page.navigate",
        json!({ "url": "https://docs.rs" }),
    );
    assert_eq!(bytes.last(), Some(&0), "NUL-terminated");
    assert_eq!(bytes.iter().filter(|&&b| b == 0).count(), 1);
    let sent: Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap();
    assert_eq!(
        sent,
        json!({ "id": 7, "sessionId": "SESS", "method": "Page.navigate", "params": { "url": "https://docs.rs" } })
    );

    let browser = navigate("about:blank").encode(8, None);
    let sent: Value = serde_json::from_slice(&browser[..browser.len() - 1]).unwrap();
    assert_eq!(
        sent.get("sessionId"),
        None,
        "a browser-level command carries no session"
    );
    assert_eq!(sent["id"], 8);

    let hostile = insert_text("a\0b\u{0}c");
    let bytes = hostile.encode(9, None);
    assert_eq!(
        bytes.iter().filter(|&&b| b == 0).count(),
        1,
        "a NUL in a parameter is escaped, so only the terminator is a NUL"
    );
}

#[test]
fn every_builder_names_its_method_and_fields() {
    let cases: [(Command, &str, Value); 21] = [
        (page_enable(), "Page.enable", json!({})),
        (
            discover_targets(),
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
        ),
        (inspector_enable(), "Inspector.enable", json!({})),
        (browser_close(), "Browser.close", json!({})),
        (
            close_target("T2"),
            "Target.closeTarget",
            json!({ "targetId": "T2" }),
        ),
        (
            create_target("about:blank"),
            "Target.createTarget",
            json!({ "url": "about:blank" }),
        ),
        (
            attach_to_target("T1"),
            "Target.attachToTarget",
            json!({ "targetId": "T1", "flatten": true }),
        ),
        (
            set_device_metrics(800, 600, 2.0),
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": 800, "height": 600, "deviceScaleFactor": 2.0, "mobile": false }),
        ),
        (
            set_device_metrics(10, 10, f64::NAN),
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": 10, "height": 10, "deviceScaleFactor": 1.0, "mobile": false }),
        ),
        (
            deny_downloads(),
            "Browser.setDownloadBehavior",
            json!({ "behavior": "deny" }),
        ),
        (
            start_screencast(1600, 900, 170),
            "Page.startScreencast",
            json!({ "format": "jpeg", "quality": 100, "maxWidth": 1600, "maxHeight": 900 }),
        ),
        (
            screencast_frame_ack(42),
            "Page.screencastFrameAck",
            json!({ "sessionId": 42 }),
        ),
        (
            navigate("https://a.b/"),
            "Page.navigate",
            json!({ "url": "https://a.b/" }),
        ),
        (reload(), "Page.reload", json!({})),
        (
            get_navigation_history(),
            "Page.getNavigationHistory",
            json!({}),
        ),
        (
            navigate_to_history_entry(3),
            "Page.navigateToHistoryEntry",
            json!({ "entryId": 3 }),
        ),
        (
            insert_text("漢"),
            "Input.insertText",
            json!({ "text": "漢" }),
        ),
        (
            emulate_color_scheme(false),
            "Emulation.setEmulatedMedia",
            json!({ "features": [{ "name": "prefers-color-scheme", "value": "light" }] }),
        ),
        (
            emulate_color_scheme(true),
            "Emulation.setEmulatedMedia",
            json!({ "features": [{ "name": "prefers-color-scheme", "value": "dark" }] }),
        ),
        (
            create_isolated_world("F1", "view-hints"),
            "Page.createIsolatedWorld",
            json!({ "frameId": "F1", "worldName": "view-hints" }),
        ),
        (
            evaluate_in(5, "1+1"),
            "Runtime.evaluate",
            json!({
                "expression": "1+1",
                "contextId": 5,
                "returnByValue": true,
                "userGesture": false,
                "timeout": 1000,
            }),
        ),
    ];
    for (cmd, method, params) in cases {
        assert_eq!(cmd.method, method);
        assert_eq!(cmd.params, params, "{method}");
    }
}

#[test]
fn a_response_an_error_and_an_event_decode() {
    let Incoming::Response { id, result } =
        decode(br#"{"id":3,"sessionId":"S","result":{"targetId":"T9"}}"#).unwrap()
    else {
        panic!("a response");
    };
    assert_eq!(id, 3);
    assert_eq!(target_id(&result).as_deref(), Some("T9"));

    let Incoming::Error { id, code, message } = decode(
        b"{\"id\":4,\"sessionId\":\"P\",\"error\":{\"code\":-32000,\"message\":\"No target\"}}\0",
    )
    .unwrap() else {
        panic!("an error");
    };
    assert_eq!((id, code, message.as_str()), (4, -32000, "No target"));

    let Incoming::Event {
        method,
        session,
        params,
    } = decode(br#"{"method":"Target.targetDestroyed","params":{"targetId":"T9"}}"#).unwrap()
    else {
        panic!("an event");
    };
    assert_eq!((method.as_str(), session), ("Target.targetDestroyed", None));
    assert_eq!(params.get(), r#"{"targetId":"T9"}"#);
    let event = decode(br#"{"method":"Target.targetDestroyed","params":{"targetId":"T9"}}"#)
        .unwrap()
        .event()
        .unwrap();
    assert_eq!(
        event,
        Some(Event::TargetDestroyed {
            target_id: "T9".into()
        })
    );

    let unknown = decode(br#"{"method":"Network.dataReceived","params":{}}"#).unwrap();
    assert_eq!(unknown.event().unwrap(), None);
    let no_params = decode(br#"{"method":"Inspector.targetCrashed","sessionId":"S2"}"#).unwrap();
    assert_eq!(
        no_params.event().unwrap(),
        Some(Event::TargetCrashed {
            target_id: None,
            session: Some("S2".into())
        })
    );
}

#[test]
fn reply_fields_are_read() {
    let reply = |text: &str| RawValue::from_string(text.to_string()).unwrap();
    assert_eq!(
        session_id(&reply(r#"{"sessionId":"AB"}"#)).as_deref(),
        Some("AB")
    );
    let history = reply(
        r#"{"currentIndex":1,"entries":[{"id":10,"url":"a","userTypedURL":"a","title":"","transitionType":"typed"},{"id":11,"url":"b","userTypedURL":"b","title":"","transitionType":"link"},{"id":12,"url":"c","userTypedURL":"c","title":"","transitionType":"link"}]}"#,
    );
    assert_eq!(history_entry(&history, -1), Some(10));
    assert_eq!(history_entry(&history, 1), Some(12));
    assert_eq!(history_entry(&history, 2), None);
    assert_eq!(history_entry(&history, -2), None);
    assert_eq!(
        target_id(&reply(r#"{"targetId":7}"#)),
        None,
        "a wrong type is no id"
    );
    let long = format!(r#"{{"targetId":"{}"}}"#, "x".repeat(MAX_NAME_BYTES + 1));
    assert_eq!(target_id(&reply(&long)), None, "an over-long id is no id");
}

#[test]
fn a_navigation_reply_names_its_failure_only_when_it_failed() {
    let failed = reply(r#"{"frameId":"F","loaderId":"L","errorText":"net::ERR_ABORTED"}"#);
    assert_eq!(navigate_error(&failed).as_deref(), Some("net::ERR_ABORTED"));
    assert_eq!(navigate_error(&reply(r#"{"frameId":"F"}"#)), None);
    assert_eq!(navigate_error(&reply(r#"{"errorText":""}"#)), None);
    let bell = reply(r#"{"errorText":"net::ERR\u0007"}"#);
    assert_eq!(navigate_error(&bell).as_deref(), Some("net::ERR"));
}

#[test]
fn a_screencast_frame_parses_and_decodes() {
    let jpeg = photo();
    let text = frame_json(&b64(&jpeg), 17);
    let event = decode(text.as_bytes()).unwrap().event().unwrap();
    let Some(Event::ScreencastFrame(frame)) = event else {
        panic!("a frame, got {event:?}");
    };
    assert_eq!(frame.ack, 17);
    assert_eq!(frame.session.as_deref(), Some("S1"));
    assert_eq!(frame.jpeg, jpeg);
    assert_eq!(
        frame.metadata,
        FrameMetadata {
            offset_top: 0.0,
            page_scale_factor: 1.5,
            device_width: 800.0,
            device_height: 600.0,
            scroll_offset_x: 0.0,
            scroll_offset_y: 120.5,
            timestamp: Some(1_700_000_000.25),
        }
    );
    let picture = view_native::image::decode_jpeg_bytes(1, &frame.jpeg, || false).unwrap();
    assert!(picture.width > 0 && picture.height > 0);
    let ack: Value = {
        let bytes = screencast_frame_ack(frame.ack).encode(1, frame.session.as_deref());
        serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap()
    };
    assert_eq!(ack["sessionId"], "S1");
    assert_eq!(ack["params"]["sessionId"], 17);
}

#[test]
fn a_frame_over_its_cap_or_not_base64_is_refused() {
    let over = "A".repeat(MAX_FRAME_BASE64_BYTES + 4);
    let err = decode(frame_json(&over, 1).as_bytes())
        .unwrap()
        .event()
        .unwrap_err();
    assert_eq!(
        err,
        CdpError::FrameTooLarge {
            len: MAX_FRAME_BASE64_BYTES + 4,
            max: MAX_FRAME_BASE64_BYTES
        }
    );
    let at_cap = b64(&vec![0u8; MAX_FRAME_JPEG_BYTES]);
    assert_eq!(
        at_cap.len(),
        MAX_FRAME_BASE64_BYTES,
        "the cap is exactly the encoded JPEG cap"
    );
    let Some(Event::ScreencastFrame(frame)) = decode(frame_json(&at_cap, 2).as_bytes())
        .unwrap()
        .event()
        .unwrap()
    else {
        panic!("a frame at the cap");
    };
    assert_eq!(frame.jpeg.len(), MAX_FRAME_JPEG_BYTES);

    for garbage in ["!!!!", "abc", "QUJD=Q=="] {
        let err = decode(frame_json(garbage, 1).as_bytes())
            .unwrap()
            .event()
            .unwrap_err();
        assert_eq!(err, CdpError::Base64, "{garbage}");
    }
    let missing = decode(br#"{"method":"Page.screencastFrame","params":{"data":""}}"#).unwrap();
    assert!(matches!(missing.event(), Err(CdpError::Json(_))));
}

#[test]
fn navigation_and_title_events_are_bounded() {
    let main = decode(
        br#"{"method":"Page.frameNavigated","sessionId":"S","params":{"frame":{"id":"F1","loaderId":"L","url":"https://docs.rs/","domainAndRegistry":"docs.rs","securityOrigin":"https://docs.rs","mimeType":"text/html","secureContextType":"Secure","crossOriginIsolatedContextType":"NotIsolated","gatedAPIFeatures":[]},"type":"Navigation"}}"#,
    )
    .unwrap();
    assert_eq!(
        main.event().unwrap(),
        Some(Event::FrameNavigated {
            session: Some("S".into()),
            frame_id: "F1".into(),
            main: true,
            url: "https://docs.rs/".into()
        })
    );
    let child = decode(
        br#"{"method":"Page.frameNavigated","params":{"frame":{"id":"F2","parentId":"F1","loaderId":"L","url":"https://ads/"}}}"#,
    )
    .unwrap();
    assert!(matches!(
        child.event().unwrap(),
        Some(Event::FrameNavigated { main: false, .. })
    ));
    let fragment = decode(
        br##"{"method":"Page.frameNavigated","sessionId":"S","params":{"frame":{"id":"F1","loaderId":"L","url":"https://docs.rs/std/","urlFragment":"#impl"}}}"##,
    )
    .unwrap();
    assert!(matches!(
        fragment.event().unwrap(),
        Some(Event::FrameNavigated { url, .. }) if url == "https://docs.rs/std/#impl"
    ));

    let huge_title = "é".repeat(TITLE_MAX_CHARS * 50);
    let huge_url = format!("https://x/{}", "ü".repeat(URL_MAX_BYTES));
    let text = json!({
        "method": "Target.targetInfoChanged",
        "params": { "targetInfo": {
            "targetId": "T1", "type": "page", "title": huge_title, "url": huge_url,
            "attached": true, "canAccessOpener": false
        } }
    })
    .to_string();
    let Some(Event::TargetInfoChanged {
        target_id,
        title,
        url,
    }) = decode(text.as_bytes()).unwrap().event().unwrap()
    else {
        panic!("target info");
    };
    assert_eq!(target_id, "T1");
    assert_eq!(title.chars().count(), TITLE_MAX_CHARS);
    assert!(title.ends_with('…'));
    assert!(
        url.len() <= URL_MAX_BYTES && url.len() > URL_MAX_BYTES - 4,
        "{}",
        url.len()
    );
    assert!(url.starts_with("https://x/ü"));

    let crashed = decode(
        br#"{"method":"Target.targetCrashed","params":{"targetId":"T1","status":"crashed","errorCode":139}}"#,
    )
    .unwrap();
    assert_eq!(
        crashed.event().unwrap(),
        Some(Event::TargetCrashed {
            target_id: Some("T1".into()),
            session: None
        })
    );
    let detached =
        decode(br#"{"method":"Target.detachedFromTarget","params":{"sessionId":"S9"}}"#).unwrap();
    assert_eq!(
        detached.event().unwrap(),
        Some(Event::Detached {
            session: "S9".into()
        })
    );
}

#[test]
fn display_title_drops_controls_and_cuts() {
    assert_eq!(
        display_title("Docs\u{1b}[31m\nhere\tnow"),
        "Docs[31mhere now"
    );
    assert_eq!(display_title("plain"), "plain");
    let cut = display_title(&"漢".repeat(TITLE_MAX_CHARS + 1));
    assert_eq!(cut.chars().count(), TITLE_MAX_CHARS);
    assert!(cut.ends_with('…'));
    let exact = "a".repeat(TITLE_MAX_CHARS);
    assert_eq!(
        display_title(&exact),
        exact,
        "a title at the cap is kept whole"
    );
}

#[test]
fn display_title_drops_bidi_and_c1_controls() {
    assert_eq!(
        display_title("a\u{202e}b\u{2066}c\u{200f}d\u{61c}e\u{85}f\u{9b}g\u{2069}"),
        "abcdefg"
    );
}

#[test]
fn urls_and_error_text_are_cleaned_for_display() {
    assert_eq!(
        display_url("https://x/\u{202e}gpj.exe\u{1b}[2J\u{2067}"),
        "https://x/gpj.exe[2J"
    );
    let reply =
        json!({ "id": 4, "error": { "code": 1, "message": "no\u{1b}]0;x\u{7}\u{202e}pe" } })
            .to_string();
    let Incoming::Error { message, .. } = decode(reply.as_bytes()).unwrap() else {
        panic!("an error reply");
    };
    assert_eq!(message, "no]0;xpe");
    let quoting = json!({ "id": "\u{202e}\u{1b}[31m", "result": {} }).to_string();
    let CdpError::Json(text) = decode(quoting.as_bytes()).unwrap_err() else {
        panic!("a JSON error");
    };
    assert!(
        !text.chars().any(|c| c.is_control() || c == '\u{202e}'),
        "{text:?}"
    );

    let cut = cut_bytes("ü".repeat(URL_MAX_BYTES), URL_MAX_BYTES / 4);
    assert!(
        cut.capacity() <= URL_MAX_BYTES / 4,
        "a cut URL keeps {} bytes of capacity",
        cut.capacity()
    );
}

#[test]
fn a_same_document_navigation_is_read() {
    let event = decode(
        br#"{"method":"Page.navigatedWithinDocument","sessionId":"S","params":{"frameId":"F1","url":"https://app/#/inbox","navigationType":"historyApi"}}"#,
    )
    .unwrap()
    .event()
    .unwrap();
    assert_eq!(
        event,
        Some(Event::NavigatedWithinDocument {
            session: Some("S".into()),
            frame_id: "F1".into(),
            url: "https://app/#/inbox".into(),
        })
    );
}

#[test]
fn a_new_target_names_the_page_that_opened_it() {
    let opened = decode(
        br#"{"method":"Target.targetCreated","params":{"targetInfo":{"targetId":"T2","type":"page","title":"","url":"https://x/","attached":false,"openerId":"T1"}}}"#,
    )
    .unwrap();
    assert_eq!(
        opened.event().unwrap(),
        Some(Event::TargetCreated {
            target_id: "T2".into(),
            page: true,
            opener: Some("T1".into()),
            url: "https://x/".into(),
        })
    );
    let alone = decode(
        br#"{"method":"Target.targetCreated","params":{"targetInfo":{"targetId":"T3","type":"page","title":"","url":"","attached":false}}}"#,
    )
    .unwrap();
    assert!(matches!(
        alone.event().unwrap(),
        Some(Event::TargetCreated { opener: None, .. })
    ));
    let long = format!(
        r#"{{"method":"Target.targetCreated","params":{{"targetInfo":{{"targetId":"T4","url":"","openerId":"{}"}}}}}}"#,
        "o".repeat(MAX_NAME_BYTES + 1)
    );
    assert!(decode(long.as_bytes()).unwrap().event().is_err());
}

#[test]
fn a_lone_surrogate_in_a_title_keeps_the_event() {
    let text = br#"{"method":"Target.targetInfoChanged","params":{"targetInfo":{"targetId":"T1","type":"page","title":"a\ud800b\udc00","url":"https://x/"}}}"#;
    let Some(Event::TargetInfoChanged { title, url, .. }) = decode(text).unwrap().event().unwrap()
    else {
        panic!("target info");
    };
    assert_eq!(url, "https://x/");
    assert!(
        title.starts_with('a') && title.contains("\u{fffd}b"),
        "{title:?}"
    );
    let not_text = br#"{"method":"Target.targetInfoChanged","params":{"targetInfo":{"targetId":"T1","title":7,"url":"https://x/"}}}"#;
    assert!(matches!(
        decode(not_text).unwrap().event().unwrap(),
        Some(Event::TargetInfoChanged { title, .. }) if title.is_empty()
    ));
}

#[test]
fn the_framer_never_reserves_more_than_its_cap() {
    let mut framer = Framer::new(1000);
    for _ in 0..99 {
        assert!(framer.push(&[b'x'; 10]).is_empty());
        assert!(
            framer.held.capacity() <= 1000,
            "capacity {} past the cap",
            framer.held.capacity()
        );
    }
}

#[test]
fn garbage_and_oversize_input_are_errors() {
    let over = vec![b' '; MAX_MESSAGE_BYTES + 1];
    assert_eq!(
        decode(&over).unwrap_err(),
        CdpError::TooLarge {
            len: MAX_MESSAGE_BYTES + 1,
            max: MAX_MESSAGE_BYTES
        }
    );
    let cases: [&[u8]; 14] = [
        b"",
        b"\0",
        b"{",
        b"null",
        b"[1,2]",
        b"\"str\"",
        b"{}",
        b"{\"id\":1}",
        b"{\"id\":-1,\"result\":{}}",
        b"{\"id\":1.5,\"result\":{}}",
        b"{\"method\":5}",
        b"\xff\xfe{\"id\":1,\"result\":{}}",
        b"{\"id\":1,\"error\":{\"code\":\"x\"}}",
        b"{\"id\":1,\"result\":{}} trailing",
    ];
    for bytes in cases {
        assert!(
            decode(bytes).is_err(),
            "{:?}",
            String::from_utf8_lossy(bytes)
        );
    }
    let long_method = format!(
        r#"{{"method":"{}","params":{{}}}}"#,
        "m".repeat(MAX_NAME_BYTES + 1)
    );
    assert!(matches!(
        decode(long_method.as_bytes()),
        Err(CdpError::FieldTooLong {
            field: "method",
            ..
        })
    ));
    let long_session = format!(
        r#"{{"id":1,"sessionId":"{}","result":{{}}}}"#,
        "s".repeat(MAX_NAME_BYTES + 1)
    );
    assert!(matches!(
        decode(long_session.as_bytes()),
        Err(CdpError::FieldTooLong {
            field: "sessionId",
            ..
        })
    ));
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    assert!(
        decode(deep.as_bytes()).is_err(),
        "deep nesting is an error, never a stack overflow"
    );
    let deep_params = format!(
        r#"{{"method":"Page.frameNavigated","params":{}{}}}"#,
        "[".repeat(MAX_MESSAGE_BYTES / 2 - 64),
        "]".repeat(MAX_MESSAGE_BYTES / 2 - 64)
    );
    let deep_event = decode(deep_params.as_bytes()).and_then(|incoming| incoming.event());
    assert!(
        deep_event.is_err(),
        "deeply nested parameters are an error when read"
    );

    let long_message = format!(
        r#"{{"id":1,"error":{{"code":1,"message":"{}"}}}}"#,
        "e".repeat(MAX_ERROR_CHARS * 10)
    );
    let Incoming::Error { message, .. } = decode(long_message.as_bytes()).unwrap() else {
        panic!("an error reply");
    };
    assert!(message.chars().count() <= MAX_ERROR_CHARS);
    let quoting = format!(r#"{{"id":"{}","result":{{}}}}"#, "q".repeat(100_000));
    let CdpError::Json(text) = decode(quoting.as_bytes()).unwrap_err() else {
        panic!("a JSON error");
    };
    assert!(
        text.chars().count() <= MAX_ERROR_CHARS,
        "a parse error quoting the page is cut"
    );
}

/// One real message of every shape [`decode`] and [`Incoming::event`] read.
fn every_shape() -> Vec<String> {
    vec![
        frame_json(&b64(&photo()[..64]), 3),
        r#"{"method":"Page.frameNavigated","sessionId":"S","params":{"frame":{"id":"F1","parentId":"F0","loaderId":"L","url":"https://docs.rs/"},"type":"Navigation"}}"#.into(),
        r#"{"method":"Page.navigatedWithinDocument","sessionId":"S","params":{"frameId":"F1","url":"https://app/#/x","navigationType":"fragment"}}"#.into(),
        r#"{"method":"Target.targetInfoChanged","params":{"targetInfo":{"targetId":"T1","type":"page","title":"Té","url":"https://x/","attached":true}}}"#.into(),
        r#"{"method":"Target.targetCrashed","params":{"targetId":"T1","status":"crashed","errorCode":139}}"#.into(),
        r#"{"method":"Inspector.targetCrashed","sessionId":"S2","params":{}}"#.into(),
        r#"{"method":"Target.detachedFromTarget","params":{"sessionId":"S9","targetId":"T1"}}"#.into(),
        r#"{"method":"Target.targetDestroyed","params":{"targetId":"T9"}}"#.into(),
        r#"{"method":"Target.targetCreated","params":{"targetInfo":{"targetId":"T2","type":"page","title":"","url":"https://x/","attached":false,"openerId":"T1","canAccessOpener":true}}}"#.into(),
        r#"{"id":3,"sessionId":"S","result":{"targetId":"T9"}}"#.into(),
        r#"{"id":4,"error":{"code":-32000,"message":"No target"}}"#.into(),
    ]
}

#[test]
fn every_truncation_of_a_real_message_is_an_error_never_a_panic() {
    for text in every_shape() {
        let bytes = text.as_bytes();
        let whole = decode(bytes).unwrap();
        assert!(whole.event().is_ok(), "{text}");
        for end in 0..bytes.len() {
            let cut = &bytes[..end];
            if let Ok(incoming) = decode(cut) {
                let _ = incoming.event();
            }
            assert!(decode(cut).is_err(), "{text} cut at {end} decodes");
        }
        let mut flipped = bytes.to_vec();
        for i in 0..flipped.len() {
            let was = flipped[i];
            flipped[i] = was ^ 0x5a;
            if let Ok(incoming) = decode(&flipped) {
                let _ = incoming.event();
            }
            flipped[i] = was;
        }
    }
}

#[test]
fn the_framer_splits_every_shape_at_every_point() {
    let stream: Vec<u8> = every_shape()
        .iter()
        .flat_map(|text| text.bytes().chain([0]))
        .collect();
    let want: Vec<Vec<u8>> = every_shape().into_iter().map(String::into_bytes).collect();
    for at in 0..=stream.len() {
        let mut framer = Framer::default();
        let mut got = framer.push(&stream[..at]);
        got.extend(framer.push(&stream[at..]));
        let got: Vec<Vec<u8>> = got.into_iter().map(Result::unwrap).collect();
        assert_eq!(got, want, "split at {at}");
        assert_eq!(framer.held(), 0);
    }
    let cap = 300;
    let mut flipped = stream.clone();
    for i in 0..flipped.len() {
        let was = flipped[i];
        flipped[i] = was ^ 0x5a;
        let mut framer = Framer::new(cap);
        for chunk in flipped.chunks(97) {
            for message in framer.push(chunk).into_iter().flatten() {
                assert!(message.len() <= cap);
                if let Ok(incoming) = decode(&message) {
                    let _ = incoming.event();
                }
            }
            assert!(framer.held() <= cap);
        }
        flipped[i] = was;
    }
}

#[test]
fn the_framer_yields_whole_messages_across_reads() {
    let mut framer = Framer::new(64);
    assert!(framer.push(b"{\"id\":1,").is_empty());
    assert_eq!(framer.held(), 8);
    let out = framer.push(b"\"result\":{}}\0{\"id\":2,\"result\":{}}\0\0{\"id");
    assert_eq!(
        out,
        vec![
            Ok(b"{\"id\":1,\"result\":{}}".to_vec()),
            Ok(b"{\"id\":2,\"result\":{}}".to_vec())
        ]
    );
    assert_eq!(framer.held(), 4);
    let out = framer.push(b"\":3}\0");
    assert_eq!(out, vec![Ok(b"{\"id\":3}".to_vec())]);
    assert_eq!(framer.held(), 0);

    let whole = b"{\"id\":9,\"result\":{}}\0";
    let mut bytewise = Framer::new(64);
    let got: Vec<_> = whole
        .iter()
        .flat_map(|b| bytewise.push(std::slice::from_ref(b)))
        .collect();
    assert_eq!(got, vec![Ok(whole[..whole.len() - 1].to_vec())]);
}

#[test]
fn the_framer_never_holds_more_than_its_cap() {
    let mut framer = Framer::new(16);
    let mut errors = Vec::new();
    for _ in 0..1000 {
        errors.extend(framer.push(&[b'x'; 10]));
        assert!(framer.held() <= 16, "held {}", framer.held());
    }
    assert_eq!(
        errors,
        vec![Err(CdpError::TooLarge { len: 20, max: 16 })],
        "reported once"
    );
    let out = framer.push(b"tail of the huge one\0ok\0");
    assert_eq!(
        out,
        vec![Ok(b"ok".to_vec())],
        "reading resumes after the oversize message's NUL"
    );

    let mut framer = Framer::new(16);
    let out = framer.push(b"0123456789abcdefg\0fine\0");
    assert_eq!(
        out,
        vec![
            Err(CdpError::TooLarge { len: 17, max: 16 }),
            Ok(b"fine".to_vec())
        ],
        "an over-cap message inside one read"
    );
    let at_cap = framer.push(b"0123456789abcdef\0");
    assert_eq!(
        at_cap,
        vec![Ok(b"0123456789abcdef".to_vec())],
        "a message at the cap passes"
    );
    assert_eq!(Framer::default().cap, MAX_MESSAGE_BYTES);
}

#[test]
fn an_isolated_worlds_reply_names_its_context() {
    assert_eq!(
        execution_context_id(&reply(r#"{"executionContextId":12}"#)),
        Some(12)
    );
    assert_eq!(
        execution_context_id(&reply(r#"{"executionContextId":"x"}"#)),
        None
    );
    assert_eq!(execution_context_id(&reply("{}")), None);
}

fn reply(text: &str) -> Box<RawValue> {
    RawValue::from_string(text.to_string()).unwrap()
}

/// The reply `Runtime.evaluate` sends for `value`, returned by value.
fn evaluated(value: &str) -> Box<RawValue> {
    reply(&format!(
        r#"{{"result":{{"type":"object","value":{value}}}}}"#
    ))
}

/// The rectangles of `targets`, in order.
fn rects(targets: Vec<HintTarget>) -> Vec<PageRect> {
    targets.into_iter().map(|target| target.rect).collect()
}

#[test]
fn hint_targets_are_held_to_the_page_and_capped() {
    let page = (800, 600);
    assert_eq!(
        hint_targets(&evaluated("[[10.5,20.25,30,40],[700,550,200,200]]"), page),
        Some(vec![
            HintTarget::new(0, PageRect::new(10, 20, 31, 41)),
            HintTarget::new(1, PageRect::new(700, 550, 100, 50)),
        ])
    );
    let hostile = r#"[[-50,-50,60,60],[1e308,1e308,1e308,1e308],[0,0,-5,5],[0,0,0,9],
        [900,10,5,5],[1,2,3],[1,2,3,4,5],"x",{"a":[1,2,3,4]},null,[null,1,1,1],
        [[1],2,3,4],["1",2,3,4],true,[1,1,1e308,1e308]]"#;
    let kept = hint_targets(&evaluated(hostile), page).unwrap();
    assert_eq!(
        kept.iter().map(|target| target.element).collect::<Vec<_>>(),
        [0, 6, 14],
        "each keeps its place in the answer"
    );
    assert_eq!(
        rects(kept),
        [
            PageRect::new(0, 0, 10, 10),
            PageRect::new(1, 2, 3, 4),
            PageRect::new(1, 1, 799, 599),
        ]
    );
    let many = format!("[{}]", vec!["[1,1,2,2]"; 5000].join(","));
    assert_eq!(
        hint_targets(&evaluated(&many), page).unwrap().len(),
        view_core::native::browser_view::MAX_HINTS
    );
    assert_eq!(
        hint_targets(&evaluated("[[1,1,1,1]]"), (0, 0)),
        Some(Vec::new()),
        "a list with nothing on the page answers none"
    );
}

#[test]
fn a_reply_that_is_no_list_or_carries_an_exception_could_not_look() {
    let page = (800, 600);
    for no_list in [
        r#""a string""#,
        r#"{"0":[1,1,1,1]}"#,
        "12",
        "null",
        "[1e999]",
    ] {
        assert_eq!(hint_targets(&evaluated(no_list), page), None, "{no_list}");
    }
    assert_eq!(
        hint_targets(&reply(r#"{"result":{"type":"undefined"}}"#), page),
        None
    );
    // an exception thrown after a value was built still answers nothing
    let thrown = r#"{"result":{"type":"object","value":[[1,1,2,2]]},
        "exceptionDetails":{"text":"x"}}"#;
    assert_eq!(hint_targets(&reply(thrown), page), None);
    assert_eq!(located_rect(&reply(thrown), page), None);
}

#[test]
fn a_located_element_is_held_to_the_page_and_null_is_gone() {
    let page = (800, 600);
    assert_eq!(
        located_rect(&evaluated("[30,40,10,20]"), page),
        Some(PageRect::new(30, 40, 10, 20))
    );
    assert_eq!(
        located_rect(&evaluated("[790,590,100,100]"), page),
        Some(PageRect::new(790, 590, 10, 10))
    );
    for gone in ["null", "[900,10,5,5]", "[1,2,3]", r#""x""#, "[[1,2,3,4]]"] {
        assert_eq!(located_rect(&evaluated(gone), page), None, "{gone}");
    }
}

/// The words a script that only reads never carries.
const WRITES: [&str; 15] = [
    "innerHTML",
    "appendChild",
    "insertBefore",
    "setAttribute",
    "addEventListener",
    "removeChild",
    ".click(",
    ".focus(",
    "dispatchEvent",
    ".style",
    "dataset",
    "await",
    "Promise",
    "then(",
    "document.write",
];

#[test]
fn the_hint_script_only_reads_and_caps_its_count() {
    for script in [HINT_SCRIPT, super::hints::CLICK_SCRIPT] {
        for writes in WRITES {
            assert!(!script.contains(writes), "{writes} in {script}");
        }
        // the one global either names is the isolated world's own
        let assigned: Vec<&str> = script
            .lines()
            .filter(|line| {
                let line = line.trim();
                !line.starts_with("const ")
                    && line.contains(" = ")
                    && !line.contains("===")
                    && !line.contains("!==")
            })
            .collect();
        let allowed: &[&str] = if script == HINT_SCRIPT {
            &["globalThis.viewHints = kept;"]
        } else {
            &[]
        };
        assert_eq!(
            assigned.iter().map(|line| line.trim()).collect::<Vec<_>>(),
            allowed,
            "the only assignment outside a const"
        );
    }
    assert!(HINT_SCRIPT.contains(&format!(
        ">= {}",
        view_core::native::browser_view::MAX_HINTS
    )));
    assert_eq!(
        HINT_SCRIPT.matches(">= 300").count(),
        2,
        "one cap for every root"
    );
    assert!(
        HINT_SCRIPT.contains("depth >= 8"),
        "a depth cap on shadow roots"
    );
}

#[test]
fn the_hint_script_keeps_only_what_is_on_top_and_reads_the_rect_first() {
    let at = |needle: &str| {
        HINT_SCRIPT
            .find(needle)
            .unwrap_or_else(|| panic!("{needle}"))
    };
    assert!(at("getBoundingClientRect") < at("elementFromPoint"));
    assert!(at("elementFromPoint") < at("getComputedStyle"));
    assert!(HINT_SCRIPT.contains("root.elementFromPoint((left + right) / 2, (top + bottom) / 2)"));
    assert!(HINT_SCRIPT.contains("at !== element && !element.contains(at)"));
    assert!(HINT_SCRIPT.contains("look(host.shadowRoot, depth + 1)"));
    assert!(
        !HINT_SCRIPT.contains("contentDocument"),
        "frames are not searched"
    );
    assert!(!HINT_SCRIPT.contains("iframe"), "frames are not searched");
}

#[test]
fn the_click_script_answers_only_an_element_still_on_top() {
    for needle in [
        "globalThis.viewHints",
        "isConnected",
        "getRootNode().elementFromPoint",
        "at !== element && !element.contains(at)",
        "return null;",
    ] {
        assert!(super::hints::CLICK_SCRIPT.contains(needle), "{needle}");
    }
    assert_eq!(locate(7), format!("{}(7)", super::hints::CLICK_SCRIPT));
}
