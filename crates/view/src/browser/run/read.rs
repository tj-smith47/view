//! The run's reader: reads the browser's messages until its pipe closes or
//! a message ends the run, answers the replies the run waits for, and acts
//! on the events of the tile's page and of the pages it opens.

use std::fs::File;
use std::io::Read as _;
use std::sync::Arc;

use view_core::native::browser_view::admit_url;

use super::cdp::{self, Event, Framer, Incoming};
use super::{click, deliver, lock, size_commands, Ended, Pending, Shared, Wake};

/// The bytes one read of the pipe takes.
const READ_BYTES: usize = 64 * 1024;

/// How many pages the tile's page opened with no address yet are watched
/// for one. A page opened past that is closed at once.
const MAX_OPENED: usize = 16;

/// What the reader keeps about the page.
#[derive(Default)]
struct Page {
    target: Option<String>,
    session: Option<String>,
    main_frame: Option<String>,
    url: String,
    title: String,
    /// Pages the tile's page opened, waiting for their first address.
    opened: Vec<String>,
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
    let mut page = Page::default();
    let mut answered = false;
    shared.queue(&cdp::discover_targets(), false);
    shared.queue(&cdp::deny_downloads(), false);
    shared.queue_pending(
        &cdp::create_target("about:blank"),
        false,
        Pending::CreateTarget,
    );
    loop {
        let n = match pipe.read(&mut buf) {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => return Ended::Closed { answered },
            Ok(n) => n,
        };
        for message in framer.push(&buf[..n]) {
            let step = message
                .and_then(|bytes| cdp::decode(&bytes))
                .map_err(|err| format!("view: the browser tile closed: {err}"))
                .and_then(|incoming| {
                    answered |= !matches!(incoming, Incoming::Event { .. });
                    handle(shared, &mut page, &incoming, url)
                });
            if let Err(reason) = step {
                return Ended::Said(reason);
            }
        }
    }
}

/// Acts on one message. An error is the reason the run ends with.
fn handle(shared: &Shared, page: &mut Page, incoming: &Incoming, url: &str) -> Result<(), String> {
    match incoming {
        Incoming::Response { id, result, .. } => {
            let pending = lock(&shared.pending).remove(id);
            match pending {
                Some(Pending::CreateTarget) => {
                    let target = cdp::target_id(result)
                        .ok_or("view: the browser opened a page view cannot name")?;
                    shared.queue_pending(&cdp::attach_to_target(&target), false, Pending::Attach);
                    page.target = Some(target);
                }
                Some(Pending::Attach) => {
                    let session = cdp::session_id(result)
                        .ok_or("view: the browser attached a page view cannot name")?;
                    *lock(&shared.session) = Some(session.clone());
                    page.session = Some(session);
                    let geometry = *lock(&shared.geometry);
                    let [metrics, screencast] = size_commands(geometry);
                    // the look is asked for before the first page loads, so
                    // it is drawn in it from the start
                    let scheme = (*lock(&shared.dark)).map(cdp::emulate_color_scheme);
                    for command in [metrics].into_iter().chain(scheme).chain([
                        cdp::page_enable(),
                        cdp::inspector_enable(),
                        screencast,
                        cdp::navigate(url),
                    ]) {
                        shared.queue(&command, true);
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
                    let page = lock(&shared.geometry).size();
                    deliver::post_hints(shared, request, cdp::hint_targets(result, page));
                }
                Some(Pending::Locate) => {
                    let page = lock(&shared.geometry).size();
                    match cdp::located_rect(result, page) {
                        Some(rect) => {
                            for command in click(rect) {
                                shared.queue(&command, true);
                            }
                        }
                        None => deliver::post_gone(shared),
                    }
                }
                None => {}
            }
        }
        Incoming::Error { id, code, message } => {
            let pending = lock(&shared.pending).remove(id);
            match pending {
                Some(Pending::CreateTarget | Pending::Attach) => {
                    return Err(format!(
                        "view: the browser would not open a page: {message} (error {code})"
                    ));
                }
                Some(Pending::World(request) | Pending::Hints(request)) => {
                    deliver::post_hints(shared, request, None);
                }
                Some(Pending::Locate) => deliver::post_gone(shared),
                _ => {}
            }
        }
        Incoming::Event { .. } => {
            let event = incoming
                .event()
                .map_err(|err| format!("view: the browser tile closed: {err}"))?;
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
            set_page(shared, page, Some(url), None);
        }
        Event::NavigatedWithinDocument {
            session,
            frame_id,
            url,
        } if ours(&session) && page.main_frame.as_ref() == Some(&frame_id) => {
            set_page(shared, page, Some(url), None);
        }
        Event::TargetInfoChanged {
            target_id, title, ..
        } if page.target.as_ref() == Some(&target_id) => {
            set_page(shared, page, None, Some(title));
        }
        Event::TargetCreated {
            target_id,
            opener: Some(opener),
            url,
        } if page.target.as_ref() == Some(&opener) => {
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
            return Err("view: the page crashed; open it again with o".to_owned());
        }
        Event::Detached { session } if page.session.as_ref() == Some(&session) => {
            return Err("view: the browser closed the page".to_owned());
        }
        Event::TargetDestroyed { target_id } if page.target.as_ref() == Some(&target_id) => {
            return Err("view: the browser closed the page".to_owned());
        }
        Event::TargetDestroyed { target_id } => {
            page.opened.retain(|opened| *opened != target_id);
        }
        _ => {}
    }
    Ok(())
}

/// Whether a new page's address is still the one it opens with.
fn blank(url: &str) -> bool {
    url.is_empty() || url == "about:blank"
}

/// Takes the page `target_id` the tile's page opened at `url` into the
/// tile when the address is one the tile admits, and closes it either way.
fn follow(shared: &Shared, target_id: &str, url: &str) {
    if let Some(url) = Some(url)
        .filter(|url| !blank(url))
        .and_then(|url| admit_url(url).ok())
    {
        shared.queue(&cdp::navigate(&url), true);
    }
    shared.queue(&cdp::close_target(target_id), false);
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
