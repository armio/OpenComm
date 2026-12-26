//! Voice activity detection and utterance segmentation on 16 kHz mono audio.
//!
//! One [`Segmenter`] per channel, with a detector from [`Detectors`]. No threads, no locks and no
//! files here. It allocates, so it never runs in the audio callback. Only `opencomm-engine` uses
//! this crate.

mod detector;
mod segmenter;
mod silero;

pub use detector::{Detectors, EarshotVad, FrameVad, FusedVad};
pub use segmenter::{DiscardReason, Segment, Segmenter, SegmenterConfig, VadEvent};
pub use silero::{SileroError, SileroModel, SileroVad};

/// Every sample position and duration in this crate is counted at this rate.
pub const SAMPLE_RATE: u32 = opencomm_core::SAMPLE_RATE_HZ;
