//! Services of the operating system, alert tones and single instance.
//!
//! - `MacPlatform` (macOS only): notifications, Dock, keep-awake, windows, permissions
//! - [`NoopPlatform`]: Linux and tests. Records the calls; plays tones when it has a player
//! - [`alert`]: tone synthesis, and playback with raw cpal on exactly one pinned device
//! - [`single_instance`]: lock file and control socket
//!
//! The macOS bundle is made by `scripts/bundle-macos.sh` from the files in `packaging`.
//! `scripts/check-mac.sh` type-checks the macOS code on Linux.

pub mod alert;
#[cfg(target_os = "macos")]
mod macos;
pub mod noop;
pub mod single_instance;

pub use alert::AlertPlayer;
#[cfg(target_os = "macos")]
pub use macos::{MacPlatform, is_bundled};
pub use noop::NoopPlatform;

use opencomm_core::traits::{AudioDevices, Platform};
use std::sync::Arc;

/// `MacPlatform` on macOS, `NoopPlatform` with alert tones elsewhere. May be called before the
/// GPUI main loop runs. `devices` finds the output for the alert tones.
pub fn current(devices: Arc<dyn AudioDevices>) -> Arc<dyn Platform> {
    let player = AlertPlayer::spawn(devices);
    #[cfg(target_os = "macos")]
    return Arc::new(MacPlatform::new(player));
    #[cfg(not(target_os = "macos"))]
    Arc::new(NoopPlatform::with_alert_player(player))
}

/// The `ThreadInit` of the app. Does nothing on Linux.
pub fn set_worker_thread_priority() {
    #[cfg(target_os = "macos")]
    macos::set_worker_thread_priority();
}
