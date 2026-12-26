//! Lock-free level meters, shared by the audio worker, the engine, the UI and the controller.

use crate::{MAX_CHANNELS, model::ChannelIndex};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering::Relaxed};

/// Reading of a silent or unused channel.
pub const FLOOR_DBFS: f32 = -120.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    /// Instant attack, about 20 dB/s release.
    pub peak_dbfs: f32,
    /// About 300 ms integration. A full-scale sine reads -3.01.
    pub rms_dbfs: f32,
    /// Highest recent peak, held for about 1.5 s.
    pub hold_dbfs: f32,
}

impl Level {
    pub const SILENCE: Self = Self {
        peak_dbfs: FLOOR_DBFS,
        rms_dbfs: FLOOR_DBFS,
        hold_dbfs: FLOOR_DBFS,
    };
}

struct Slot {
    peak: AtomicU32,
    rms: AtomicU32,
    hold: AtomicU32,
    speaking: AtomicBool,
}

/// One slot for each possible channel, allocated once for the life of the app, so a change of
/// device never swaps the object under a reader.
///
/// Writers: the audio worker calls [`begin`](Self::begin), [`set_level`](Self::set_level),
/// [`add_lost_frames`](Self::add_lost_frames) and [`end`](Self::end). The engine worker calls
/// [`set_speaking`](Self::set_speaking). Everyone else only reads, at any rate. The three values of
/// a level are stored one by one, so a reader may see a mix of two updates; for a meter that is
/// harmless.
pub struct Meters {
    slots: Box<[Slot]>,
    channels: AtomicU16,
    lost_frames: AtomicU64,
}

impl Default for Meters {
    fn default() -> Self {
        Self::new()
    }
}

impl Meters {
    pub fn new() -> Self {
        let floor = || AtomicU32::new(FLOOR_DBFS.to_bits());
        Self {
            slots: (0..MAX_CHANNELS)
                .map(|_| Slot {
                    peak: floor(),
                    rms: floor(),
                    hold: floor(),
                    speaking: AtomicBool::new(false),
                })
                .collect(),
            channels: AtomicU16::new(0),
            lost_frames: AtomicU64::new(0),
        }
    }

    /// Channels of the open device, 0 while no device is open.
    pub fn channels(&self) -> u16 {
        self.channels.load(Relaxed)
    }

    /// `None` when the open device does not have this channel, or no device is open.
    pub fn level(&self, channel: ChannelIndex) -> Option<Level> {
        if channel.number() > self.channels() {
            return None;
        }
        let slot = self.slots.get(channel.buffer_index())?;
        Some(Level {
            peak_dbfs: f32::from_bits(slot.peak.load(Relaxed)),
            rms_dbfs: f32::from_bits(slot.rms.load(Relaxed)),
            hold_dbfs: f32::from_bits(slot.hold.load(Relaxed)),
        })
    }

    pub fn is_speaking(&self, channel: ChannelIndex) -> bool {
        self.slots
            .get(channel.buffer_index())
            .is_some_and(|slot| slot.speaking.load(Relaxed))
    }

    /// Device frames lost before they reached the worker, since the app started.
    pub fn lost_frames(&self) -> u64 {
        self.lost_frames.load(Relaxed)
    }

    /// A stream with this many channels opened. Channels above [`MAX_CHANNELS`] are not metered.
    pub fn begin(&self, channels: u16) {
        self.clear();
        self.channels.store(channels.min(MAX_CHANNELS), Relaxed);
    }

    /// The stream closed.
    pub fn end(&self) {
        self.channels.store(0, Relaxed);
        self.clear();
    }

    pub fn set_level(&self, channel: ChannelIndex, level: Level) {
        if let Some(slot) = self.slots.get(channel.buffer_index()) {
            slot.peak.store(level.peak_dbfs.to_bits(), Relaxed);
            slot.rms.store(level.rms_dbfs.to_bits(), Relaxed);
            slot.hold.store(level.hold_dbfs.to_bits(), Relaxed);
        }
    }

    pub fn set_speaking(&self, channel: ChannelIndex, speaking: bool) {
        if let Some(slot) = self.slots.get(channel.buffer_index()) {
            slot.speaking.store(speaking, Relaxed);
        }
    }

    pub fn add_lost_frames(&self, frames: u64) {
        self.lost_frames.fetch_add(frames, Relaxed);
    }

    /// The speaking flags belong to the engine, which clears them when it flushes the segments.
    fn clear(&self) {
        let floor = FLOOR_DBFS.to_bits();
        for slot in &self.slots {
            slot.peak.store(floor, Relaxed);
            slot.rms.store(floor, Relaxed);
            slot.hold.store(floor, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_exist_only_for_channels_of_the_open_device() {
        let meters = Meters::new();
        let (second, third) = (ChannelIndex::new(2).unwrap(), ChannelIndex::new(3).unwrap());
        assert_eq!(meters.level(second), None);
        meters.begin(2);
        assert_eq!(meters.level(second), Some(Level::SILENCE));
        assert_eq!(meters.level(third), None);

        let loud = Level {
            peak_dbfs: -6.0,
            rms_dbfs: -20.0,
            hold_dbfs: -3.0,
        };
        meters.set_level(second, loud);
        meters.set_speaking(second, true);
        assert_eq!(meters.level(second), Some(loud));
        assert!(meters.is_speaking(second));

        meters.end();
        assert_eq!(meters.level(second), None);
        meters.begin(300);
        assert_eq!(meters.channels(), MAX_CHANNELS);
        assert_eq!(meters.level(second), Some(Level::SILENCE));
    }
}
