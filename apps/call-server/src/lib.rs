//! Voice calls from a browser, on the conversation runtime.
//!
//! See `docs/browser-call-server.md` for the HTTP and WebSocket contract.

mod agent;
mod call;
mod config;
mod link;
mod server;
mod tickets;
mod voice_io;
mod wire;

pub use config::{CallServerConfig, ConfigError};
pub use server::CallServer;
