//! What the supervisor needs to know about something that produces multichannel audio.

use crate::ring::{RingReader, StreamStats};
use chrono::{DateTime, Utc};
use std::sync::{Arc, atomic::AtomicBool};

/// Two seconds of audio between the callback and the worker.
const RING_SECONDS: usize = 2;
/// Keeps a device or file with absurd numbers from taking gigabytes (128 MB; 128 channels at 96 kHz
/// still fit).
const MAX_RING_SAMPLES: usize = 32 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl StreamFormat {
    pub fn ring_frames(self) -> usize {
        let limit = MAX_RING_SAMPLES / usize::from(self.channels.max(1));
        (self.sample_rate as usize * RING_SECONDS).min(limit)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// Shown as is, so it names the device.
    #[error("{0} is not available")]
    NotFound(String),
    #[error("several audio devices are named {0:?}, choose one by its id")]
    Ambiguous(String),
    #[error("microphone access is denied")]
    PermissionDenied,
    /// The system says that another program has the device for itself. Never a guess.
    #[error("{0}")]
    InUse(String),
    #[error("{0}")]
    Failed(String),
}

/// An open stream. Dropping `guard` stops the audio and drops the writing end of the ring.
pub struct OpenStream {
    pub format: StreamFormat,
    pub id: String,
    pub name: String,
    pub started_at: DateTime<Utc>,
    pub reader: RingReader,
    pub stats: Arc<StreamStats>,
    /// The source waits for the reader, so the worker may wait for the engine and nothing is lost.
    /// Timestamps then follow the samples only, because the audio does not run in real time.
    pub lossless: bool,
    pub guard: Box<dyn Send>,
}

/// Opens streams. Lives on the thread of [`crate::driver::Driver`], where it may block.
pub trait Opener: Send {
    /// `device` is an id or a name. `name` is the last known name, for a device whose id changed.
    /// With `name_shared` only the id counts.
    fn open(
        &mut self,
        device: &str,
        name: Option<&str>,
        name_shared: bool,
    ) -> Result<OpenStream, OpenError>;

    /// The format that `open` would use now. `None` when unknown.
    fn probe(
        &mut self,
        _device: &str,
        _name: Option<&str>,
        _name_shared: bool,
    ) -> Option<StreamFormat> {
        None
    }

    /// Whether two or more connected inputs have the name of this device now.
    fn shares_name(&mut self, _device: &str, _name: Option<&str>) -> bool {
        false
    }

    /// The source is fixed, so every request means the same device.
    fn ignores_device(&self) -> bool {
        false
    }

    /// Whether changes of the system's device list matter.
    fn uses_devices(&self) -> bool {
        false
    }
}

/// How the supervisor ends the worker.
#[derive(Debug, Default)]
pub struct WorkerSignal {
    /// Set after the stream was closed: the worker empties the ring and ends. It also ends when the
    /// writing end of the ring is dropped, but a driver may keep its callback for a while.
    pub closed: AtomicBool,
    /// End without reading the rest of the ring.
    pub quit: AtomicBool,
}
