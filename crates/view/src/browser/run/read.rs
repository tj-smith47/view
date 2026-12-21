//! The run's reader: reads the browser's messages until its pipe closes or
//! a message ends the run, answers the replies the run waits for, and acts
//! on the events of the tile's page and of the pages it opens.

use std::fs::File;
use std::io::Read as _;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use view_core::native::browser_view::admit_url;

use super::cdp::{self, Event, Framer, Incoming};
use super::{click, deliver, lock, size_commands, Ended, Pending, Shared, Wake};

/// The bytes one read of the pipe takes.
const READ_BYTES: usize = 64 * 1024;

/// How many pages the tile's page opened with no address yet are watched
/// for one. A page opened past that is closed at once.
const MAX_OPENED: usize = 16;

/// How many times the tile's page is navigated to while the browser aborts
/// it.
const NAVIGATE_TRIES: u8 = 3;

/// The `errorText` of a navigation that ended without committing a
/// document: one another navigation cancelled, a download, a 204 answer, or
/// an address handed to another program.
const ABORTED: &str = "net::ERR_ABORTED";

/// What the reader keeps about the page.
#[derive(Default)]
struct Page {
    target: Option<String>,
    session: Option<String>,
    main_frame: Option<String>,
    url: String,
    title: String,
    /// Whether the page to show is chosen: the first page no page opened
    /// that the browser reports at `about:blank`, which is the one it
    /// opened at start, or one asked for when it reported none.
    chosen: bool,
    /// Whether `title` is the document's own, which a placeholder the
    /// browser shows while loading never replaces.
    titled: bool,
    /// Pages opened since the tile's page was chosen, waiting for their
    /// first address.
    opened: Vec<String>,
    /// The aborted navigation to the tile's page, by id and try, that the
    /// page's next load asks for again.
    owed: Option<(u64, u8)>,
    /// Whether the page loaded since the latest navigation to the tile's
    /// page was sent.
    loaded: bool,
    /// The address the first navigation went to, which an aborted one asks
    /// for again.
    first: String,
}

/// Starts the reader, which tells the run's thread how the reading ended.
pub(super) fn spawn(shared: &Arc<Shared>, pipe: File, url: String) -> std::io::Result<()> {
    let shared = Arc::clone(shared);
    view_proc::spawn_thread("view-browser-read", move || {
        let ended = read(&shared, pipe, &url);
        let _ = shared.wake.send(Wake::Read(ended));
    })
    .map(drop)
}

/// Reads the browser until its pipe closes or a message ends the run.
fn read(shared: &Shared, mut pipe: File, url: &str) -> Ended {
    let mut framer = Framer::default();
    let mut buf = vec![0_u8; READ_BYTES];
    let mut page = Page {
        first: url.to_owned(),
        ..Page::default()
    };
    let mut answered = false;
    // the browser reports the page it opened for its `about:blank`
    // argument before it answers this, and that page is the one shown
    shared.queue_pending(&cdp::discover_targets(), false, Pending::Discover);
    shared.queue(&cdp::deny_downloads(), false);
    loop {
        let n = match pipe.read(&mut buf) {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => return Ended::Closed { answered },
            Ok(n) => n,
        };
        for message in framer.push(&buf[..n]) {
            let step = message
                .and_then(|bytes| cdp::decode(&bytes))
                .map_err(|err| format!("The browser tile closed: {err}."))
                .and_then(|incoming| {
                    answered |= !matches!(incoming, Incoming::Event { .. });
                    handle(shared, &mut page, &incoming)
                });
            if let Err(reason) = step {
                return Ended::Said(reason);
            }
        }
    }
}

/// Acts on one message. An error is the reason the run ends with.
fn handle(shared: &Shared, page: &mut Page, incoming: &Incoming) -> Result<(), String> {
    match incoming {
        Incoming::Response { id, result, .. } => {
            let pending = lock(&shared.pending).remove(id);
            // a frame's ack is answered too, and noting those would push
            // out the replies a failed case needs
            let error = cdp::navigate_error(result);
            if pending.is_some() || error.is_some() {
                shared.note(|| match &error {
                    Some(error) => format!("< {id} {error}"),
                    None => format!("< {id}"),
                });
            }
            match pending {
                Some(Pending::Discover) if !page.chosen => {
                    page.chosen = true;
                    shared.queue_pending(
                        &cdp::create_target("about:blank"),
                        false,
                        Pending::CreateTarget,
                    );
                }
                Some(Pending::CreateTarget) => {
                    let target = cdp::target_id(result)
                        .ok_or("The browser opened a page view cannot name.")?;
                    shared.queue_pending(&cdp::attach_to_target(&target), false, Pending::Attach);
                    page.target = Some(target);
                }
                Some(Pending::Attach) => {
                    let session = cdp::session_id(result)
                        .ok_or("The browser attached a page view cannot name.")?;
                    *lock(&shared.session) = Some(session.clone());
                    page.session = Some(session);
                    let geometry = *lock(&shared.geometry);
                    let [metrics, screencast] = size_commands(geometry);
                    // the look is asked for before the first page loads, so
                    // it is drawn in it from the start
                    let scheme = (*lock(&shared.dark)).map(cdp::emulate_color_scheme);
                    for command in [metrics].into_iter().chain(scheme) {
                        shared.queue(&command, true);
                    }
                    shared.queue_pending(&cdp::page_enable(), true, Pending::Enable);
                    for command in [cdp::inspector_enable(), screencast] {
                        shared.queue(&command, true);
                    }
                }
                // the browser reports no commit, and sometimes no load, of a
                // navigation that commits before the page's events are on,
                // which leaves the tile without its address or title
                Some(Pending::Enable) => navigate_first(shared, page),
                Some(Pending::Navigate(tries)) => {
                    // the browser's own load of the page it opened at start
                    // can cancel this one, which leaves the page blank with
                    // nothing said; asked again once that load is over. A
                    // download or a 204 answer loads nothing, so the tile
                    // stays blank with its address bar
                    let aborted = error.as_deref() == Some(ABORTED);
                    if aborted && retry_due(shared, page, *id) && tries < NAVIGATE_TRIES {
                        if page.loaded {
                            let url = page.first.clone();
                            navigate(shared, page, &url, tries + 1);
                        } else {
                            page.owed = Some((*id, tries));
                        }
                    }
                }
                Some(Pending::Title) => {
                    if let Some((url, title)) = cdp::current_entry(result) {
                        // a reply for a document since replaced names
                        // another address
                        if url == page.url {
                            take_title(shared, page, title, &url);
                        }
                    }
                }
                Some(Pending::History(step)) => {
                    if let Some(entry) = cdp::history_entry(result, step) {
                        shared.queue(&cdp::navigate_to_history_entry(entry), true);
                    }
                }
                Some(Pending::World(request)) => {
                    let context = cdp::execution_context_id(result);
                    if let Some(context) = context {
                        *lock(&shared.hint_world) = Some((request, context));
                    }
                    let asked = context.is_some_and(|context| {
                        shared.queue_pending(
                            &cdp::evaluate_in(context, cdp::HINT_SCRIPT),
                            true,
                            Pending::Hints(request),
                        )
                    });
                    if !asked {
                        deliver::post_hints(shared, request, None);
                    }
                }
                Some(Pending::Hints(request)) => {
                    let page = lock(&shared.geometry).page_size();
                    deliver::post_hints(shared, request, cdp::hint_targets(result, page));
                }
                Some(Pending::Locate) => {
                    let page = lock(&shared.geometry).page_size();
                    match cdp::located_rect(result, page) {
                        Some(rect) => {
                            for command in click(rect) {
                                shared.queue(&command, true);
                            }
                        }
                        None => deliver::post_gone(shared),
                    }
                }
                Some(Pending::Discover) | None => {}
            }
        }
        Incoming::Error { id, code, message } => {
            shared.note(|| format!("< {id} error {code}"));
            let pending = lock(&shared.pending).remove(id);
            match pending {
                Some(Pending::Discover | Pending::CreateTarget | Pending::Attach) => {
                    return Err(format!(
                        "The browser would not open a page: {message} (error {code})."
                    ));
                }
                Some(Pending::World(request) | Pending::Hints(request)) => {
                    deliver::post_hints(shared, request, None);
                }
                Some(Pending::Locate) => deliver::post_gone(shared),
                Some(Pending::Enable) => navigate_first(shared, page),
                _ => {}
            }
        }
        Incoming::Event {
            method, session, ..
        } => {
            shared.note(|| {
                let whose = if session.is_some() && *session == page.session {
                    " (page)"
                } else {
                    ""
                };
                format!("! {method}{whose}")
            });
            let event = incoming
                .event()
                .map_err(|err| format!("The browser tile closed: {err}."))?;
            if let Some(event) = event {
                on_event(shared, page, event)?;
            }
        }
    }
    Ok(())
}

fn on_event(shared: &Shared, page: &mut Page, event: Event) -> Result<(), String> {
    let ours = |session: &Option<String>| session.is_some() && *session == page.session;
    match event {
        Event::ScreencastFrame(frame) if ours(&frame.session) => {
            deliver::post_frame(shared, frame.ack, frame.jpeg);
        }
        Event::FrameNavigated {
            session,
            frame_id,
            main: true,
            url,
        } if ours(&session) => {
            lock(&shared.main_frame).replace(frame_id.clone());
            // the elements a hint request labelled went with the document
            *lock(&shared.hint_world) = None;
            page.main_frame = Some(frame_id);
            page.titled = false;
            set_page(shared, page, Some(url), None);
        }
        Event::NavigatedWithinDocument {
            session,
            frame_id,
            url,
        } if ours(&session) && page.main_frame.as_ref() == Some(&frame_id) => {
            set_page(shared, page, Some(url), None);
            ask_title(shared);
        }
        Event::Loaded { session } if ours(&session) => {
            ask_title(shared);
            match page.owed.take() {
                Some((id, tries)) if retry_due(shared, page, id) => {
                    let url = page.first.clone();
                    navigate(shared, page, &url, tries + 1);
                }
                _ => page.loaded = true,
            }
        }
        Event::ScreencastVisibility { session, visible } if ours(&session) => {
            deliver::post_visible(shared, visible);
        }
        Event::TargetInfoChanged {
            target_id,
            title,
            url,
        } if page.target.as_ref() == Some(&target_id) => {
            let url = cdp::display_url(&url);
            // a title said of an address the page has left is another
            // document's
            if page.url.is_empty() || url == page.url {
                take_title(shared, page, title, &url);
            }
        }
        Event::TargetCreated {
            target_id,
            page: true,
            opener: None,
            url,
        } if !page.chosen && url == "about:blank" => {
            page.chosen = true;
            shared.queue_pending(&cdp::attach_to_target(&target_id), false, Pending::Attach);
            page.target = Some(target_id);
        }
        // a page created once the tile's is chosen is followed whether or
        // not the browser names its opener, since a `noopener` link's page
        // names none. One reported before it is a tab the browser restored
        Event::TargetCreated {
            target_id,
            page: true,
            url,
            ..
        } if page.target.as_ref().is_some_and(|own| *own != target_id) => {
            if blank(&url) && page.opened.len() < MAX_OPENED {
                page.opened.push(target_id);
            } else {
                follow(shared, &target_id, &url);
            }
        }
        Event::TargetInfoChanged { target_id, url, .. }
            if !blank(&url) && page.opened.contains(&target_id) =>
        {
            page.opened.retain(|opened| *opened != target_id);
            follow(shared, &target_id, &url);
        }
        Event::TargetCrashed { target_id, session }
            if (target_id.is_some() && target_id == page.target) || ours(&session) =>
        {
            return Err("The page crashed. Open it again with o.".to_owned());
        }
        Event::Detached { session } if page.session.as_ref() == Some(&session) => {
            return Err("The browser closed the page.".to_owned());
        }
        Event::TargetDestroyed { target_id } if page.target.as_ref() == Some(&target_id) => {
            return Err("The browser closed the page.".to_owned());
        }
        Event::TargetDestroyed { target_id } => {
            page.opened.retain(|opened| *opened != target_id);
        }
        _ => {}
    }
    Ok(())
}

/// Navigates the tile's page to `url`, on try `tries`.
fn navigate(shared: &Shared, page: &mut Page, url: &str, tries: u8) {
    page.loaded = false;
    shared.queue_pending(&cdp::navigate(url), true, Pending::Navigate(tries));
}

/// Sends the first navigation, to the address asked for last while it
/// waited. The lock is held while queueing, so a navigation asked for now
/// goes out after it.
fn navigate_first(shared: &Shared, page: &mut Page) {
    let mut first = lock(&shared.first);
    if let Some(url) = first.take() {
        page.first = url;
    }
    let url = page.first.clone();
    navigate(shared, page, &url, 1);
}

/// Whether the aborted navigation `id` to the tile's page is still to be
/// asked again: the page is still blank and nothing navigated it since.
fn retry_due(shared: &Shared, page: &Page, id: u64) -> bool {
    blank(&page.url) && shared.last_navigate.load(Ordering::SeqCst) == id
}

/// Whether a new page's address is still the one it opens with.
fn blank(url: &str) -> bool {
    url.is_empty() || url == "about:blank"
}

/// Takes the page `target_id` opened at `url` since the tile's page was
/// chosen into the tile when the address is one the tile admits, and closes
/// it either way.
fn follow(shared: &Shared, target_id: &str, url: &str) {
    if let Some(url) = Some(url)
        .filter(|url| !blank(url))
        .and_then(|url| admit_url(url).ok())
    {
        shared.navigate_page(&url);
    }
    shared.queue(&cdp::close_target(target_id), false);
}

/// Asks the browser for the title of the entry the page shows, which it
/// answers from its history without running the page's script.
fn ask_title(shared: &Shared) {
    shared.queue_pending(&cdp::get_navigation_history(), true, Pending::Title);
}

/// Takes `title`, said of the page at `url`, unless it is a placeholder
/// for a document whose own title is already shown.
fn take_title(shared: &Shared, page: &mut Page, title: String, url: &str) {
    let placeholder = cdp::placeholder_title(&title, url);
    if placeholder && page.titled {
        return;
    }
    page.titled = !placeholder;
    set_page(shared, page, None, Some(title));
}

/// Records the page's new address or title and offers the page to the loop
/// when either changed.
fn set_page(shared: &Shared, page: &mut Page, url: Option<String>, title: Option<String>) {
    let url = url
        .map(|url| cdp::display_url(&url))
        .unwrap_or_else(|| page.url.clone());
    let title = title.unwrap_or_else(|| page.title.clone());
    if url == page.url && title == page.title {
        return;
    }
    page.url.clone_from(&url);
    page.title.clone_from(&title);
    deliver::post_page(shared, url, title);
}
