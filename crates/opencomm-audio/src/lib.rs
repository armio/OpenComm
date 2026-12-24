//! Audio capture: from the device callback to 16 kHz mono blocks for the engine.
//!
//! ```text
//! device callback   copies all channels into the ring (`ring`)
//! audio worker      meters for all channels (`meter`), selected channels to 16 kHz mono
//!                   (`resample`), blocks to the FrameSink (`worker`)
//! supervisor        owns the stream, watches it, opens it again (`supervisor`)
//! ```
//!
//! [`CpalDevices`] lists the devices, [`AudioCapture`] records one of them or plays a WAV file in
//! its place, and [`DeviceWatch`] tells when the list changes.
//!
//! Rules: request exactly the current sample rate of the device, never write one. Take all channels.
//! Check `supports_input()` before opening an input, because on macOS an output-only device would be
//! recorded through a loopback tap. Never open another device than the requested one. The device
//! callbacks must not allocate, lock, log or block (test: `the_callbacks_never_allocate`).

pub mod capture;
pub mod devices;
#[cfg(target_os = "macos")]
mod macos;
mod meter;
mod resample;
mod ring;
mod stream;
mod supervisor;
#[cfg(test)]
mod test_util;
mod wav;
mod worker;

pub use capture::{AudioCapture, CaptureParts, InputSource, Pace};
pub use devices::{CpalDevices, DeviceWatch};
