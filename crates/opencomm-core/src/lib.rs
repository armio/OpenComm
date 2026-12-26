//! The contract between the OpenComm crates, and the logic they share.
//!
//! Every type that crosses a crate boundary is defined here. The other crates implement the traits
//! in [`traits`] and exchange the messages in [`events`], [`frames`] and [`api`]; they never depend
//! on each other (only `opencomm-engine` also uses `opencomm-vad`). `docs/ARCHITECTURE.md` shows
//! how the parts are connected.
//!
//! | Module | Content |
//! |---|---|
//! | [`paths`] | Where files live, `OPENCOMM_HOME` |
//! | [`config`] | The configuration tree, validation, and the store that owns `config.toml` |
//! | [`model`] | Channel numbers, messages, sessions |
//! | [`frames`] | 16 kHz audio from the capture crate to the engine |
//! | [`levels`] | Lock-free meters |
//! | [`events`] | Events into the controller and events out to the UI |
//! | [`status`] | The snapshot returned by `get_status` |
//! | [`api`] | `Request`, `Response`, `ApiError` |
//! | [`backend`] | `AppBackend`, the reply channel and the event bus |
//! | [`traits`] | Interfaces implemented by the other crates |
//! | [`session`] | The message log on disk and in memory |
//! | [`text`] | Normalization, keyword matching, language guess, shortening |

pub mod api;
pub mod backend;
pub mod config;
pub mod events;
pub mod frames;
pub mod levels;
pub mod model;
pub mod paths;
pub mod session;
pub mod status;
pub mod text;
pub mod traits;

/// Sample rate of all audio after the capture worker. Every sample position is counted at this rate.
pub const SAMPLE_RATE_HZ: u32 = 16_000;

/// Highest input channel number that can be configured and metered.
pub const MAX_CHANNELS: u16 = 128;

/// Model used when the configuration names none. To change the default, change this line: the id
/// must exist in the registry of `opencomm-stt`, which has a test for it.
pub const DEFAULT_MODEL_ID: &str = "cohere-transcribe-2";

pub const APP_NAME: &str = "OpenComm";
pub const BUNDLE_ID: &str = "io.github.armio.OpenComm";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
