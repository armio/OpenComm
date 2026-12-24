//! Utterance segmentation. The spike's `Segmenter`, `Segment` and `VadEvent` belong here.

use opencomm_core::config::VadConfig;

/// Resolved settings of one channel. The spike has more fields.
#[derive(Clone, Debug, PartialEq)]
pub struct SegmenterConfig {
    pub open_threshold: f32,
    pub close_threshold: f32,
    pub min_speech_ms: u32,
    pub pre_roll_ms: u32,
    pub post_roll_ms: u32,
    pub close_silence_ms: u32,
    pub max_segment_ms: u32,
    pub gate_dbfs: f32,
    pub min_snr_db: f32,
}

impl SegmenterConfig {
    /// Applies in this order: `sensitivity`, `preset` (party-line sets `close_silence_ms` to 400),
    /// `advanced`, then the gate of the channel. Clamps everything, so it cannot fail.
    pub fn resolve(_vad: &VadConfig, _channel_gate_dbfs: Option<f64>) -> Self {
        unimplemented!("opencomm-vad, phase 2")
    }
}
