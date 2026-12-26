//! The controller, and every way to reach it: Unix socket, MCP, command line, config watcher.
//!
//! - [`controller`]: the thread that owns the configuration, the status and the session log
//! - [`server`]: the `agent-control` thread. It serves the Unix socket and MCP over HTTP on
//!   127.0.0.1, and follows changes of the `mcp` section
//! - `mcp`: the tools and resources, one server type for HTTP and stdio
//! - [`watcher`]: watches the config folder and sends `Request::ReloadConfig`
//! - [`client`]: the client of the Unix socket, and what works while the app is closed
//! - [`cli`]: the command line, including `opencomm mcp` (stdio)
//!
//! `Request::WaitForMessages` is answered in the caller's task, never on the controller thread.

mod choice;
pub mod cli;
pub mod client;
pub mod controller;
mod launch;
mod limits;
mod mcp;
mod protocol;
mod replies;
pub mod server;
mod token;
pub mod watcher;

pub use client::Client;
pub use controller::{
    ControllerError, ControllerHandle, ControllerParts, Inbox, InboxSender, inbox,
};
pub use server::AgentServer;
pub use watcher::ConfigWatcher;

/// Name of the MCP server that clients see.
pub const MCP_SERVER_NAME: &str = "opencomm";
