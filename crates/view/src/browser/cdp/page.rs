//! What the browser says about the page itself: the title and address of
//! the entry it shows, asked for without running the page's script, and
//! whether it draws the page at all.

use serde::Deserialize;
use serde_json::value::RawValue;

use super::{cut_bytes, display_title, display_url, lossy_text, parse_str, URL_MAX_BYTES};

/// The address and title of the entry a `Page.getNavigationHistory` reply
/// names as current, the address as [`display_url`] shows it and the title
/// as [`display_title`] does. `None` for a reply whose current entry is
/// missing.
#[must_use]
pub fn current_entry(result: &RawValue) -> Option<(String, String)> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire {
        current_index: i64,
        entries: Vec<EntryWire>,
    }
    #[derive(Deserialize)]
    struct EntryWire {
        url: String,
        // unparsed for the same reason as a target's title: an unpaired
        // surrogate from `document.title` would fail the whole reply
        title: Box<RawValue>,
    }
    let wire: Wire = parse_str(result).ok()?;
    let entry = wire
        .entries
        .into_iter()
        .nth(usize::try_from(wire.current_index).ok()?)?;
    Some((
        display_url(&cut_bytes(entry.url, URL_MAX_BYTES)),
        display_title(&lossy_text(&entry.title)),
    ))
}

/// Whether `title` is only what the browser shows for a page at `url` that
/// has no title of its own yet: empty, the address, or the address without
/// its scheme or trailing slash, its host among them.
#[must_use]
pub fn placeholder_title(title: &str, url: &str) -> bool {
    let bare = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = bare.split(['/', '?', '#']).next().unwrap_or(bare);
    title.is_empty()
        || title == url
        || title == bare
        || title == bare.trim_end_matches('/')
        || title == host
}

/// The `visible` of a `Page.screencastVisibilityChanged` event.
pub(super) fn screencast_visible(params: &RawValue) -> Result<bool, super::CdpError> {
    #[derive(Deserialize)]
    struct Wire {
        visible: bool,
    }
    parse_str::<Wire>(params).map(|wire| wire.visible)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::super::{decode, Event};
    use super::*;

    fn raw(text: &str) -> Box<RawValue> {
        RawValue::from_string(text.to_owned()).unwrap()
    }

    fn event(text: &str) -> Option<Event> {
        decode(text.as_bytes()).unwrap().event().unwrap()
    }

    #[test]
    fn the_current_entry_gives_the_real_title_and_address() {
        let reply = raw(r#"{"currentIndex":1,"entries":[
                {"id":1,"url":"about:blank","title":"about:blank","userTypedURL":"about:blank","transitionType":"typed"},
                {"id":2,"url":"https://example.com/","title":"Example Domain","userTypedURL":"https://example.com/","transitionType":"typed"}]}"#);
        assert_eq!(
            current_entry(&reply),
            Some((
                "https://example.com/".to_owned(),
                "Example Domain".to_owned()
            ))
        );
        let hostile = raw(
            r#"{"currentIndex":0,"entries":[{"url":"https://a.example/","title":"x\ud800\u0007y"}]}"#,
        );
        let (_, title) = current_entry(&hostile).unwrap();
        assert!(
            title.starts_with('x') && title.ends_with('y') && title.contains('\u{fffd}'),
            "{title:?}"
        );
        assert!(!title.contains('\u{7}'), "{title:?}");
        for broken in [
            r#"{"currentIndex":2,"entries":[{"url":"u","title":"t"}]}"#,
            r#"{"currentIndex":-1,"entries":[{"url":"u","title":"t"}]}"#,
            r#"{"entries":[]}"#,
        ] {
            assert_eq!(current_entry(&raw(broken)), None, "{broken}");
        }
    }

    #[test]
    fn the_host_the_browser_shows_while_loading_is_a_placeholder() {
        let url = "https://example.com/";
        for title in ["", "example.com", url, "example.com/"] {
            assert!(placeholder_title(title, url), "{title:?}");
        }
        assert!(placeholder_title(
            "example.com/docs?q=1",
            "https://example.com/docs?q=1"
        ));
        assert!(placeholder_title("about:blank", "about:blank"));
        for title in ["Example Domain", "example", "com"] {
            assert!(!placeholder_title(title, url), "{title:?}");
        }
    }

    #[test]
    fn the_events_of_a_loaded_page_and_its_visibility_are_read() {
        let session = Some("10A9F4B90A714D16A00889E87C7A81D6".to_owned());
        assert_eq!(
            event(
                r#"{"method":"Page.screencastVisibilityChanged","params":{"visible":false},"sessionId":"10A9F4B90A714D16A00889E87C7A81D6"}"#
            ),
            Some(Event::ScreencastVisibility {
                session: session.clone(),
                visible: false
            })
        );
        for method in ["Page.domContentEventFired", "Page.loadEventFired"] {
            let text = format!(
                r#"{{"method":"{method}","params":{{"timestamp":199580.647604}},"sessionId":"10A9F4B90A714D16A00889E87C7A81D6"}}"#
            );
            assert_eq!(
                event(&text),
                Some(Event::Loaded {
                    session: session.clone()
                }),
                "{method}"
            );
        }
        let created = |kind: &str| {
            event(&format!(
                r#"{{"method":"Target.targetCreated","params":{{"targetInfo":{{"targetId":"CDFB1358E1172240D52C50A301A9C2F2","type":"{kind}","title":"","url":"chrome://omnibox-popup.top-chrome/","attached":false,"canAccessOpener":false,"browserContextId":"90BD83443DB08DEB748FA7BDB4447ED1"}}}}}}"#
            ))
        };
        assert!(matches!(
            created("page"),
            Some(Event::TargetCreated { page: true, .. })
        ));
        for kind in ["browser_ui", "service_worker", "other", "background_page"] {
            assert!(
                matches!(
                    created(kind),
                    Some(Event::TargetCreated { page: false, .. })
                ),
                "{kind}"
            );
        }
        assert!(
            decode(br#"{"method":"Page.screencastVisibilityChanged","params":{}}"#)
                .unwrap()
                .event()
                .is_err()
        );
    }
}
