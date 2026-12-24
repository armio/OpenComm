//! Audio capture: from the device callback to 16 kHz mono blocks for the engine.
//!
//! Report: `audio-capture.md`. The spike has working code for every module.
//!
//! What to build:
//! - [`devices`]: [`CpalDevices`], the device list for the app, the command line and the alert tones
//! - [`capture`]: [`AudioCapture`], the supervisor thread that owns the stream and reopens it
//! - `ring`: the pre-faulted `rtrb` ring. The device callback only copies into it. Its data and
//!   error callbacks must not allocate, lock, log or block (test: `no_alloc`)
//! - `worker`: drains the ring in 10 ms steps, feeds the meters of all channels, converts the
//!   selected channels and delivers them to the [`FrameSink`](opencomm_core::frames::FrameSink)
//! - `meter` (ballistics) and `resample` (polyphase FIR, any input rate)
//! - `wav`: the file source behind [`InputSource::WavFile`]
//!
//! Rules: request exactly the current sample rate of the device, never write one. Take all channels.
//! Check `supports_input()` before opening an input, because on macOS an output-only device would be
//! recorded through a loopback tap. Never open another device than the requested one.

pub mod capture;
pub mod devices;

pub use capture::{AudioCapture, CaptureParts, InputSource, Pace};
pub use devices::CpalDevices;
