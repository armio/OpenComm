//! The speech pipeline: audio blocks in, transcribed utterances out.
//!
//! Reports: `vad.md` (segmentation), `stt.md` section 4 (transcription thread).
//!
//! What to build:
//! - Engine worker thread: reads the [`FrameReceiver`], runs one segmenter per enabled channel, sets
//!   the speaking flags in [`Meters`], and sends `SpeechStarted` and `SpeechEnded`. It resets a
//!   segmenter when `lost_before` is not 0, and closes all of them on `StreamEnded` and on a new
//!   `StreamId`. Wall clock times come from `AudioBlock::captured_at`.
//! - Transcription thread: owns the model and one bounded queue for all channels. When the queue is
//!   full the oldest utterance is dropped with `DropReason::QueueFull`, never silently.
//! - A panic in either thread is caught and logged, the current utterance is reported as
//!   `EngineError`, and the thread goes on.
//!
//! The contract of the events is in [`EngineEvent`]. The engine gives no message ids, finds no
//! keywords and writes no files: that is the work of the controller.

use opencomm_core::{
    events::{EngineEvent, EventSink},
    frames::FrameReceiver,
    levels::Meters,
    traits::{
        EngineControl, EngineSettings, EngineSnapshot, ModelSpec, ThreadInit, TranscriberLoader,
    },
};
use std::{sync::Arc, time::Duration};

/// Utterances that wait for transcription, for all channels together.
pub const QUEUE_CAPACITY: usize = 64;

/// What the engine needs from the rest of the app.
pub struct EngineParts {
    pub frames: FrameReceiver,
    pub loader: Arc<dyn TranscriberLoader>,
    pub meters: Arc<Meters>,
    pub events: EventSink<EngineEvent>,
    pub settings: EngineSettings,
    pub thread_init: ThreadInit,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("cannot start an engine thread: {0}")]
    Spawn(#[from] std::io::Error),
}

/// Handle to the two threads. Dropping it shuts them down.
pub struct Engine {
    _private: (),
}

impl Engine {
    /// Starts the threads. No model is loaded and no audio is accepted yet.
    pub fn spawn(_parts: EngineParts) -> Result<Self, EngineError> {
        unimplemented!("opencomm-engine, phase 2")
    }
}

impl EngineControl for Engine {
    fn apply(&self, _settings: EngineSettings) {
        unimplemented!("opencomm-engine, phase 2")
    }
    fn start(&self) {
        unimplemented!("opencomm-engine, phase 2")
    }
    fn stop(&self) {
        unimplemented!("opencomm-engine, phase 2")
    }
    fn load_model(&self, _spec: ModelSpec) {
        unimplemented!("opencomm-engine, phase 2")
    }
    fn snapshot(&self) -> EngineSnapshot {
        unimplemented!("opencomm-engine, phase 2")
    }
    fn shutdown(&self, _timeout: Duration) {
        unimplemented!("opencomm-engine, phase 2")
    }
}
