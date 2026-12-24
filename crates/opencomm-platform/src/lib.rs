//! Services of the operating system, alert tones, single instance, and the macOS packaging.
//!
//! Report: `macos-platform.md`.
//!
//! What to build:
//! - `macos`: `MacPlatform` (objc2): notifications through `UNUserNotificationCenter`, only when the
//!   app runs from a bundle, because the call aborts the process otherwise; keep-awake through
//!   `NSProcessInfo`; Dock badge and bounce; windows raised without taking the focus; microphone
//!   permission through AVFoundation. AppKit calls go to the main queue with `dispatch2`
//! - [`NoopPlatform`]: for Linux and tests. Records the calls
//! - `alert`: tone synthesis, and playback with raw cpal on exactly one pinned device
//! - [`single_instance`]: lock file and control socket
//! - `packaging/macos` and `scripts/bundle-macos.sh` in the repository

pub mod noop;
pub mod single_instance;

pub use noop::NoopPlatform;

use opencomm_core::traits::{AudioDevices, Platform};
use std::sync::Arc;

/// `MacPlatform` on macOS, `NoopPlatform` elsewhere. May be called before the GPUI main loop runs,
/// from the main thread. `devices` finds the output for the alert tones.
pub fn current(_devices: Arc<dyn AudioDevices>) -> Arc<dyn Platform> {
    unimplemented!("opencomm-platform, phase 2")
}

/// The `ThreadInit` of the app. Does nothing on Linux.
pub fn set_worker_thread_priority() {}
