//! The public capture object.

use opencomm_core::{
    events::{CaptureEvent, EventSink},
    frames::FrameSink,
    levels::Meters,
    model::ChannelIndex,
    status::CaptureStatus,
    traits::{CaptureControl, CaptureRequest, ThreadInit},
};
use std::{path::PathBuf, sync::Arc};

/// Where the audio comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum InputSource {
    /// The device named in the [`CaptureRequest`].
    Device,
    /// Plays a WAV file (16, 24 or 32 bit integer, or 32 bit float) as if it were the device, for
    /// demos and tests. The device of the request is ignored.
    WavFile {
        path: PathBuf,
        pace: Pace,
        looped: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Realtime,
    /// As fast as the worker reads. Waits for space and never drops audio.
    Fast,
}

/// What the capture needs from the rest of the app.
#[derive(Clone)]
pub struct CaptureParts {
    pub sink: Arc<dyn FrameSink>,
    pub meters: Arc<Meters>,
    pub events: EventSink<CaptureEvent>,
    pub thread_init: ThreadInit,
}

/// Owns the supervisor and the worker thread while capture is active. Dropping it stops capture.
pub struct AudioCapture {
    _source: InputSource,
    _parts: CaptureParts,
}

impl AudioCapture {
    /// Opens nothing and starts no thread.
    pub fn new(source: InputSource, parts: CaptureParts) -> Self {
        Self {
            _source: source,
            _parts: parts,
        }
    }
}

impl CaptureControl for AudioCapture {
    fn start(&self, _request: CaptureRequest) {
        unimplemented!("opencomm-audio, phase 2")
    }

    fn stop(&self) {
        unimplemented!("opencomm-audio, phase 2")
    }

    fn set_channels(&self, _channels: Vec<ChannelIndex>) {
        unimplemented!("opencomm-audio, phase 2")
    }

    fn status(&self) -> CaptureStatus {
        unimplemented!("opencomm-audio, phase 2")
    }
}
