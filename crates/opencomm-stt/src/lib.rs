//! Local speech to text, and the models it needs.
//!
//! Report: `stt.md`.
//!
//! What to build:
//! - [`engine`]: [`SpeechLoader`], which loads a GGUF model with `transcribe-cpp` (Metal on a Mac)
//! - `filter`: decides whether a transcript is invented text. Runs inside `transcribe` and sets
//!   `Transcript::rejected`
//! - [`registry`]: the models as data. The default is `opencomm_core::DEFAULT_MODEL_ID`
//! - [`store`]: [`ModelStore`], files on disk, and downloads with resume and SHA-256 check
//!
//! A URL or a hash never comes from the configuration, only from the registry.

pub mod engine;
pub mod registry;
pub mod store;

pub use engine::SpeechLoader;
pub use store::ModelStore;
