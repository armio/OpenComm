//! Hot reload of `config.toml`.

use crate::ControllerHandle;
use opencomm_core::paths::AppPaths;

/// Watches the folder, because editors replace the file; waits 150 ms for more changes; and compares
/// the content every 2 s, in case the system reported nothing. Dropping it stops the thread.
pub struct ConfigWatcher {
    _private: (),
}

impl ConfigWatcher {
    /// When the folder cannot be watched, only the check every 2 s remains.
    pub fn spawn(_handle: ControllerHandle, _paths: &AppPaths) -> std::io::Result<Self> {
        unimplemented!("opencomm-control, phase 2")
    }
}
