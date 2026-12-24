//! One running app per user and home folder.

use opencomm_core::paths::AppPaths;
use std::{fs::File, io, os::unix::net::UnixListener};

pub enum Instance {
    /// This process is the app.
    Primary(Primary),
    /// Another process is the app. Send it `Request::LaunchApp` with `opencomm_control::Client`, then
    /// exit.
    AlreadyRunning,
}

/// Keep it for the life of the app. Dropping it deletes the socket and frees the lock. The system
/// frees the lock after a crash too.
pub struct Primary {
    /// For `AgentServer::spawn`. `None` when the socket path is too long or cannot be used; the
    /// reason was logged.
    pub listener: Option<UnixListener>,
    _lock: File,
}

/// Locks `AppPaths::lock_file`, deletes a stale socket and creates a new one with mode 0600.
/// `AppPaths::create` must have run before.
pub fn acquire(_paths: &AppPaths) -> io::Result<Instance> {
    unimplemented!("opencomm-platform, phase 2")
}
