//! Frame classifiers: Silero, earshot, and both combined.

use crate::{SegmenterConfig, SileroModel, SileroVad};
use std::sync::Arc;

/// A streaming frame classifier. One instance per channel: it carries state.
pub trait FrameVad: Send {
    /// Exact number of 16 kHz samples `predict` expects.
    fn frame_len(&self) -> usize;
    /// Speech probability in 0..=1 for the next frame. Must not panic.
    fn predict(&mut self, frame: &[f32]) -> f32;
    /// Forget all history (after a stream gap).
    fn reset(&mut self);
}

impl FrameVad for Box<dyn FrameVad> {
    fn frame_len(&self) -> usize {
        (**self).frame_len()
    }
    fn predict(&mut self, frame: &[f32]) -> f32 {
        (**self).predict(frame)
    }
    fn reset(&mut self) {
        (**self).reset()
    }
}

/// earshot 2.0: 19 KiB quantized network compiled into the binary, 16 ms frames.
pub struct EarshotVad(Box<earshot::Detector>);

impl EarshotVad {
    pub fn new() -> Self {
        Self(earshot::Detector::default_boxed())
    }
}

impl Default for EarshotVad {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameVad for EarshotVad {
    fn frame_len(&self) -> usize {
        earshot::FRAME_SIZE
    }
    fn predict(&mut self, frame: &[f32]) -> f32 {
        if frame.len() != earshot::FRAME_SIZE {
            return 0.0;
        }
        self.0.predict(frame).as_f32()
    }
    fn reset(&mut self) {
        self.0.reset();
    }
}

/// Silero and earshot combined, the recommended detector.
///
/// Silero ignores music but reacts slowly: it misses isolated words ("Go", "Sí") on top of
/// continuous noise. earshot catches those words but also fires on music. A weighted mean of
/// their log odds keeps most of both strengths. earshot adds well under 5 % to the CPU cost.
pub struct FusedVad {
    silero: SileroVad,
    earshot: EarshotVad,
    silero_weight: f32,
}

impl FusedVad {
    /// Tuned with Silero v5.1.2.
    pub const SILERO_WEIGHT: f32 = 0.35;

    pub fn new(model: Arc<SileroModel>) -> Self {
        Self::with_weight(model, Self::SILERO_WEIGHT)
    }
    /// 1.0 = Silero only, 0.0 = earshot only.
    pub fn with_weight(model: Arc<SileroModel>, silero_weight: f32) -> Self {
        Self {
            silero: SileroVad::new(model),
            earshot: EarshotVad::new(),
            silero_weight: silero_weight.clamp(0.0, 1.0),
        }
    }
}

impl FrameVad for FusedVad {
    fn frame_len(&self) -> usize {
        self.silero.frame_len()
    }
    fn predict(&mut self, frame: &[f32]) -> f32 {
        if frame.len() != self.frame_len() {
            return 0.0;
        }
        let (a, b) = frame.split_at(frame.len() / 2);
        let e = (self.earshot.predict(a) + self.earshot.predict(b)) / 2.0;
        let s = self.silero.predict(frame);
        let log_odds = |p: f32| {
            let p = p.clamp(1e-4, 1.0 - 1e-4);
            (p / (1.0 - p)).ln()
        };
        let x = self.silero_weight * log_odds(s) + (1.0 - self.silero_weight) * log_odds(e);
        1.0 / (1.0 + (-x).exp())
    }
    fn reset(&mut self) {
        self.silero.reset();
        self.earshot.reset();
    }
}

static SILERO_WEIGHTS: &[u8] = include_bytes!("../assets/ggml-silero-v5.1.2.bin");

type Factory = Arc<dyn Fn() -> Box<dyn FrameVad> + Send + Sync>;

/// Creates one detector per channel. The weights are read once and shared.
#[derive(Clone)]
pub struct Detectors {
    factory: Factory,
    fallback: bool,
}

impl Detectors {
    /// [`FusedVad`] with the compiled-in weights. If they cannot be read it is [`EarshotVad`], so a
    /// damaged asset never stops the app; see [`Self::is_fallback`].
    pub fn embedded() -> Self {
        match SileroModel::from_bytes(SILERO_WEIGHTS) {
            Ok(model) => Self::custom(move || Box::new(FusedVad::new(model.clone()))),
            Err(_) => Self {
                fallback: true,
                ..Self::custom(|| Box::new(EarshotVad::new()))
            },
        }
    }

    /// Any other detector, for tests.
    pub fn custom(factory: impl Fn() -> Box<dyn FrameVad> + Send + Sync + 'static) -> Self {
        Self {
            factory: Arc::new(factory),
            fallback: false,
        }
    }

    pub fn is_fallback(&self) -> bool {
        self.fallback
    }

    pub fn create(&self) -> Box<dyn FrameVad> {
        (self.factory)()
    }

    /// Adapts settings made for [`FusedVad`]: earshot alone fires on music below these thresholds.
    pub fn tune(&self, mut config: SegmenterConfig) -> SegmenterConfig {
        if self.fallback {
            config.open_threshold = config.open_threshold.max(0.9);
            config.close_threshold = config.close_threshold.max(0.6);
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compiled_in_weights_are_readable() {
        let detectors = Detectors::embedded();
        assert!(!detectors.is_fallback());
        assert_eq!(detectors.create().frame_len(), 512);
        let config = SegmenterConfig::default();
        assert_eq!(detectors.tune(config.clone()), config);
        let fallback = Detectors {
            fallback: true,
            ..detectors
        };
        assert_eq!(fallback.tune(config).open_threshold, 0.9);
    }

    #[test]
    fn damaged_weights_are_an_error_and_never_a_panic() {
        assert!(SileroModel::from_bytes(b"").is_err());
        assert!(SileroModel::from_bytes(b"lmggxxxxxxxxxxxxxxxxxxxxxxxxxxxx").is_err());
        for n in (0..SILERO_WEIGHTS.len()).step_by(9973).chain(0..200) {
            assert!(
                SileroModel::from_bytes(&SILERO_WEIGHTS[..n]).is_err(),
                "prefix {n}"
            );
        }
        let mut r = 1u32;
        for _ in 0..50 {
            let mut damaged = SILERO_WEIGHTS.to_vec();
            for _ in 0..4 {
                r = r.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                damaged[r as usize % 400] = (r >> 24) as u8;
            }
            let _ = SileroModel::from_bytes(&damaged);
        }
    }
}
