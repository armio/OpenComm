//! `transcribe-cpp` behind the `Transcriber` trait.

use opencomm_core::traits::{ModelSpec, SttError, Transcriber, TranscriberLoader};

/// Chooses the filter thresholds from the registry entry of the model.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpeechLoader;

impl TranscriberLoader for SpeechLoader {
    fn load(&self, _spec: &ModelSpec) -> Result<Box<dyn Transcriber>, SttError> {
        unimplemented!("opencomm-stt, phase 2")
    }
}
