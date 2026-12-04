//! The browser tile's protocol half: the Chrome DevTools Protocol messages
//! view exchanges with a Chromium over the `--remote-debugging-pipe`
//! transport, including the mapping from view's key notation and cell
//! coordinates to the page's input events.
//!
//! Nothing here starts a process or opens a pipe. Every byte a page can
//! influence (titles, URLs, frame data) is read as hostile input and is
//! bounded by the caps each module states.

// The tile that calls these modules is not in this build yet.
#![cfg_attr(not(test), allow(dead_code))]

pub(crate) mod cdp;
pub(crate) mod input;
