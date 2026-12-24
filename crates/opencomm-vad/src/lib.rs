//! Voice activity detection and utterance segmentation on 16 kHz mono audio.
//!
//! Report: `vad.md`. Only `opencomm-engine` uses this crate.
//!
//! What to build, by moving the spike into these modules:
//! - `silero`: Silero v5.1.2 in Rust, weights compiled in from `assets/ggml-silero-v5.1.2.bin` (MIT)
//! - `detector`: the `FrameVad` trait, `FusedVad` (Silero with earshot), and `EarshotVad`, the
//!   fallback when the weights cannot be read
//! - [`segmenter`]: [`SegmenterConfig`] and the state machine `Segmenter`, one per channel
//!
//! No threads, no locks and no files here. It allocates, so it never runs in the audio callback.

pub mod segmenter;

pub use segmenter::SegmenterConfig;
