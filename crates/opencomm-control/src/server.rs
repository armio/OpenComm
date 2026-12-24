//! The agent-control thread: Unix socket and MCP over HTTP.

use crate::ControllerHandle;
use opencomm_core::paths::AppPaths;
use std::{io, os::unix::net::UnixListener, time::Duration};

/// Dropping it stops the thread.
pub struct AgentServer {
    _private: (),
}

impl AgentServer {
    /// `listener` comes from `opencomm_platform::single_instance`. `None` when the socket path is too
    /// long: HTTP still works then. A busy port is not an error; it is reported in the status and
    /// tried again every 5 s.
    pub fn spawn(
        _handle: ControllerHandle,
        _paths: &AppPaths,
        _listener: Option<UnixListener>,
    ) -> io::Result<Self> {
        unimplemented!("opencomm-control, phase 2")
    }

    pub fn shutdown(self, _timeout: Duration) {
        unimplemented!("opencomm-control, phase 2")
    }
}
