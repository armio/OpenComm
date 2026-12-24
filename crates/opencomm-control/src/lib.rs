//! The controller, and every way to reach it: Unix socket, MCP, command line, config watcher.
//!
//! Report: `agent-control.md`.
//!
//! What to build:
//! - [`controller`]: the thread that owns the configuration, the status and the session log
//! - [`server`]: the `agent-control` thread with a current-thread tokio runtime. It serves the Unix
//!   socket and MCP over HTTP on 127.0.0.1, follows changes of the `mcp` section, and reports
//!   `McpHttpStatus` to the controller
//! - `mcp`: the 16 tools and 3 resources (`opencomm://guide`, `opencomm://config/schema`,
//!   `opencomm://transcript/recent`), one server type for HTTP and stdio
//! - [`watcher`]: watches the config folder and sends `Request::ReloadConfig`
//! - [`client`]: the client of the Unix socket, one JSON line each way
//! - [`cli`]: the command line, including `opencomm mcp` (stdio)
//!
//! `Request::WaitForMessages` is answered in the caller's task, never on the controller thread.

pub mod cli;
pub mod client;
pub mod controller;
pub mod server;
pub mod watcher;

pub use client::Client;
pub use controller::{ControllerHandle, ControllerParts, Inbox, InboxSender, inbox};
pub use server::AgentServer;
pub use watcher::ConfigWatcher;

/// Name of the MCP server that clients see.
pub const MCP_SERVER_NAME: &str = "opencomm";
