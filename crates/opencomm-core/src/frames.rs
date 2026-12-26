//! 16 kHz mono audio on its way from the capture worker to the engine worker.
//!
//! [`frame_channel`] is the real implementation of [`FrameSink`]. The capture crate only knows the
//! trait; the engine owns the [`FrameReceiver`].

use crate::model::ChannelIndex;
use chrono::{DateTime, Utc};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::Duration,
};

/// Blocks a [`frame_channel`] should hold: about 2.5 s for 64 channels with 10 ms blocks, and
/// longer for fewer. It takes at most about 11 MB, and only while the engine is behind.
pub const DEFAULT_FRAME_CAPACITY: usize = 16_384;

/// Counts device streams. It changes each time a device is opened or reopened, and sample
/// positions start again at 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamId(pub u64);

/// A stretch of consecutive 16 kHz mono samples of one channel, normally 10 ms.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioBlock {
    pub stream: StreamId,
    pub channel: ChannelIndex,
    /// Position of `samples[0]` in 16 kHz samples since the stream started. Lost audio is counted,
    /// so positions always follow real time.
    pub position: u64,
    /// Wall clock time of `samples[0]`. Computed from the sample count and corrected when it drifts
    /// from the system clock, for example after sleep.
    pub captured_at: DateTime<Utc>,
    /// Samples missing on this channel directly before this block: a ring overrun, a refused
    /// block, or a channel that was just selected. When it is not 0 the segmenter must close the
    /// open utterance and reset. The resampler state was already reset.
    pub lost_before: u64,
    /// Finite values, normally within -1.0 to 1.0.
    pub samples: Box<[f32]>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FrameMessage {
    /// A device was opened. Always sent before the first block of a stream.
    StreamStarted {
        stream: StreamId,
        started_at: DateTime<Utc>,
    },
    Block(AudioBlock),
    /// No more blocks of this stream will come: capture was stopped or the device was lost. The
    /// engine closes all open utterances.
    StreamEnded {
        stream: StreamId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Accepted,
    /// The engine is behind and refused a block. The worker adds its length to `lost_before` of the
    /// next block of the same channel, and goes on.
    Full,
    /// The engine is gone. The worker keeps the meters running.
    Closed,
}

/// Where the capture worker puts audio for the engine.
///
/// `deliver` is called on the audio worker thread, never in the device callback. It must not block.
/// `StreamStarted` and `StreamEnded` are never answered with [`Delivery::Full`].
pub trait FrameSink: Send + Sync {
    fn deliver(&self, message: FrameMessage) -> Delivery;
}

/// Creates the queue between capture and engine. `capacity` limits the blocks only; stream messages
/// always fit, so the engine can never miss the end of a stream.
pub fn frame_channel(capacity: usize) -> (FrameSender, FrameReceiver) {
    let (tx, rx) = mpsc::channel();
    let queued = Arc::new(AtomicUsize::new(0));
    (
        FrameSender {
            tx,
            queued: queued.clone(),
            capacity,
        },
        FrameReceiver { rx, queued },
    )
}

#[derive(Clone)]
pub struct FrameSender {
    tx: mpsc::Sender<FrameMessage>,
    queued: Arc<AtomicUsize>,
    capacity: usize,
}

impl FrameSink for FrameSender {
    fn deliver(&self, message: FrameMessage) -> Delivery {
        let is_block = matches!(message, FrameMessage::Block(_));
        if is_block && self.queued.fetch_add(1, Relaxed) >= self.capacity {
            self.queued.fetch_sub(1, Relaxed);
            return Delivery::Full;
        }
        match self.tx.send(message) {
            Ok(()) => Delivery::Accepted,
            Err(_) => Delivery::Closed,
        }
    }
}

pub struct FrameReceiver {
    rx: mpsc::Receiver<FrameMessage>,
    queued: Arc<AtomicUsize>,
}

impl FrameReceiver {
    /// Waits for the next message. `Timeout` lets the engine worker look at its other inputs.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<FrameMessage, mpsc::RecvTimeoutError> {
        self.rx
            .recv_timeout(timeout)
            .inspect(|message| self.taken(message))
    }

    pub fn try_recv(&self) -> Result<FrameMessage, mpsc::TryRecvError> {
        self.rx.try_recv().inspect(|message| self.taken(message))
    }

    /// Blocks waiting now.
    pub fn queued(&self) -> usize {
        self.queued.load(Relaxed)
    }

    fn taken(&self, message: &FrameMessage) {
        if matches!(message, FrameMessage::Block(_)) {
            self.queued.fetch_sub(1, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(position: u64) -> FrameMessage {
        FrameMessage::Block(AudioBlock {
            stream: StreamId(1),
            channel: ChannelIndex::new(1).unwrap(),
            position,
            captured_at: Utc::now(),
            lost_before: 0,
            samples: vec![0.0; 160].into(),
        })
    }

    #[test]
    fn a_full_queue_refuses_blocks_but_never_the_end_of_a_stream() {
        let (tx, rx) = frame_channel(2);
        let end = FrameMessage::StreamEnded {
            stream: StreamId(1),
        };
        assert_eq!(tx.deliver(block(0)), Delivery::Accepted);
        assert_eq!(tx.deliver(block(160)), Delivery::Accepted);
        assert_eq!(tx.deliver(block(320)), Delivery::Full);
        assert_eq!(tx.deliver(end.clone()), Delivery::Accepted);
        assert_eq!(rx.queued(), 2);

        assert!(matches!(rx.try_recv(), Ok(FrameMessage::Block(b)) if b.position == 0));
        assert_eq!(tx.deliver(block(480)), Delivery::Accepted);
        assert!(matches!(rx.try_recv(), Ok(FrameMessage::Block(b)) if b.position == 160));
        assert_eq!(rx.try_recv(), Ok(end));
        assert!(matches!(rx.try_recv(), Ok(FrameMessage::Block(b)) if b.position == 480));
        assert_eq!(rx.queued(), 0);

        drop(rx);
        assert_eq!(tx.deliver(block(640)), Delivery::Closed);
    }
}
