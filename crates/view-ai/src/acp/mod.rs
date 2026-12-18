//! The Agent Client Protocol adapter: the wire, the session that speaks it,
//! and the correlation state between them.
//!
//! Every module here is crate-private. `AiSession` and the protocol version
//! reach the outside through re-exports at the crate root; the JSON-RPC
//! frame types are the wire format this crate exists to keep out of
//! everyone else's sight, so none of them is public API.

mod driver;
pub(crate) mod fs;
mod locations;
mod permission;
pub(crate) mod session;
mod stderr_tail;
pub(crate) mod wire;

pub use driver::PROTOCOL_VERSION;
