//! Drains the ring: meters for every device channel, 16 kHz mono blocks for the selected ones.

use crate::{
    meter::MeterBank,
    resample::{Filter, Resampler},
    ring::{Read, RingReader},
    stream::{StreamFormat, WorkerSignal},
};
use chrono::{DateTime, TimeDelta, Utc};
use opencomm_core::{
    SAMPLE_RATE_HZ,
    frames::{AudioBlock, Delivery, FrameMessage, FrameSink, StreamId},
    levels::Meters,
    model::ChannelIndex,
};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::Ordering::{Acquire, Relaxed},
    },
    thread,
    time::Duration,
};

/// Steps of 10 ms give smooth meters and few wake-ups.
const STEPS_PER_SECOND: u32 = 100;
const POLL: Duration = Duration::from_millis(5);
/// Longer than the ring, so that a backlog never looks like a wrong clock.
const MAX_BEHIND: TimeDelta = TimeDelta::seconds(3);
const MAX_AHEAD: TimeDelta = TimeDelta::seconds(1);
/// A pause of this length means that audio is missing, and not that the clocks drift.
const PAUSE: TimeDelta = TimeDelta::seconds(2);
const SILENCE_WARNING_S: u64 = 10;

/// Transcribed channels. A change needs no restart: the worker looks at it before each block.
#[derive(Clone, Default)]
pub struct Selection(Arc<Mutex<Arc<[ChannelIndex]>>>);

impl Selection {
    pub fn set(&self, channels: Vec<ChannelIndex>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = channels.into();
    }

    fn get(&self) -> Arc<[ChannelIndex]> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// One selected channel.
struct Lane {
    channel: ChannelIndex,
    resampler: Resampler,
    out: Vec<f32>,
    /// Position of the next output sample.
    position: u64,
}

pub struct WorkerParts {
    pub stream: StreamId,
    pub format: StreamFormat,
    pub started_at: DateTime<Utc>,
    pub lossless: bool,
    pub selection: Selection,
    pub sink: Arc<dyn FrameSink>,
    pub meters: Arc<Meters>,
    pub signal: Arc<WorkerSignal>,
}

pub struct Worker {
    parts: WorkerParts,
    filter: Arc<Filter>,
    bank: MeterBank,
    lanes: Vec<Lane>,
    selected: Arc<[ChannelIndex]>,
    /// For each device channel, where the audio that the engine has ends.
    delivered: Vec<u64>,
    /// Device frames since the start of the stream, lost ones included.
    frames: u64,
    last_audio_at: DateTime<Utc>,
    silent_frames: u64,
    announced: bool,
}

impl Worker {
    /// `None` when the sample rate is not supported.
    pub fn new(parts: WorkerParts) -> Option<Self> {
        let StreamFormat {
            sample_rate,
            channels,
        } = parts.format;
        Some(Self {
            filter: Filter::new(sample_rate)?,
            bank: MeterBank::new(channels, sample_rate, parts.meters.clone()),
            lanes: vec![],
            selected: Arc::default(),
            delivered: vec![0; usize::from(channels)],
            frames: 0,
            last_audio_at: parts.started_at,
            silent_frames: 0,
            announced: false,
            parts,
        })
    }

    /// Runs until the source is gone and the ring is empty, or until it is told to quit.
    pub fn run(mut self, mut reader: RingReader) {
        self.announced = true;
        self.parts.meters.begin(self.parts.format.channels);
        self.parts.sink.deliver(FrameMessage::StreamStarted {
            stream: self.parts.stream,
            started_at: self.parts.started_at,
        });
        let step = (self.parts.format.sample_rate / STEPS_PER_SECOND).max(1) as usize;
        let channels = usize::from(self.parts.format.channels);
        let mut buf = vec![0f32; step * channels];
        let mut filled = 0;
        while !self.parts.signal.quit.load(Relaxed) {
            // Before the read, so that nothing written before the close is missed.
            let closed = self.parts.signal.closed.load(Acquire);
            match reader.read(&mut buf[filled..]) {
                Read::Frames(frames) => {
                    filled += frames * channels;
                    if filled == buf.len() {
                        self.process(&buf);
                        filled = 0;
                    }
                }
                Read::Gap(lost) => {
                    self.process(&buf[..filled]);
                    filled = 0;
                    self.skip(lost);
                }
                Read::Empty if !closed => thread::sleep(POLL),
                Read::Empty | Read::Closed => {
                    self.process(&buf[..filled]);
                    return;
                }
            }
        }
    }

    fn process(&mut self, interleaved: &[f32]) {
        if interleaved.is_empty() {
            return;
        }
        if !self.parts.lossless {
            self.follow_clock(Utc::now());
        }
        self.follow_selection();
        self.bank.process(interleaved);
        self.watch_silence(interleaved);

        let channels = usize::from(self.parts.format.channels);
        for lane in &mut self.lanes {
            // The only place where a channel number becomes a position in the device buffer.
            let index = lane.channel.buffer_index();
            let samples = interleaved[index..].iter().step_by(channels).copied();
            lane.resampler.process(samples, &mut lane.out);
            if lane.out.is_empty() {
                continue;
            }
            let position = lane.position;
            lane.position += lane.out.len() as u64;
            let block = AudioBlock {
                stream: self.parts.stream,
                channel: lane.channel,
                position,
                captured_at: self.parts.started_at + sample_time(position),
                lost_before: position.saturating_sub(self.delivered[index]),
                samples: lane.out.as_slice().into(),
            };
            lane.out.clear();
            if deliver(&self.parts, block) == Delivery::Accepted {
                self.delivered[index] = lane.position;
            }
        }
        self.frames += (interleaved.len() / channels) as u64;
    }

    /// `lost` device frames are missing here.
    fn skip(&mut self, lost: u64) {
        self.frames += lost;
        let position = self.position();
        for lane in &mut self.lanes {
            lane.resampler.reset();
            lane.position = position;
        }
    }

    fn position(&self) -> u64 {
        let position = u128::from(self.frames) * u128::from(SAMPLE_RATE_HZ)
            / u128::from(self.parts.format.sample_rate);
        position as u64
    }

    fn follow_selection(&mut self) {
        let wanted = self.parts.selection.get();
        if Arc::ptr_eq(&wanted, &self.selected) {
            return;
        }
        let position = self.position();
        let mut old = std::mem::take(&mut self.lanes);
        for &channel in wanted.iter() {
            // Not an error: the device may have fewer channels today.
            if channel.number() > self.parts.format.channels
                || self.lanes.iter().any(|lane| lane.channel == channel)
            {
                continue;
            }
            // An unchanged channel keeps its filter state and has no gap.
            let lane = match old.iter().position(|lane| lane.channel == channel) {
                Some(index) => old.swap_remove(index),
                None => Lane {
                    channel,
                    resampler: Resampler::new(self.filter.clone()),
                    out: vec![],
                    position,
                },
            };
            self.lanes.push(lane);
        }
        self.selected = wanted;
    }

    /// Keeps `captured_at` close to the system clock.
    fn follow_clock(&mut self, now: DateTime<Utc>) {
        let rate = u128::from(self.parts.format.sample_rate);
        let elapsed = (u128::from(self.frames) * 1_000_000 / rate) as i64;
        let behind = now - (self.parts.started_at + TimeDelta::microseconds(elapsed));
        if behind > MAX_BEHIND && now - self.last_audio_at > PAUSE {
            // The computer slept, or the device paused.
            let missing = behind.num_milliseconds().max(0) as u64
                * u64::from(self.parts.format.sample_rate)
                / 1000;
            tracing::info!(
                missing_ms = behind.num_milliseconds(),
                "audio input was paused"
            );
            self.skip(missing);
        } else if behind > MAX_BEHIND || behind < -MAX_AHEAD {
            self.parts.started_at += behind;
        }
        self.last_audio_at = now;
    }

    /// A real input is never exactly zero, and macOS sends zeros when access is denied.
    fn watch_silence(&mut self, interleaved: &[f32]) {
        let limit = u64::from(self.parts.format.sample_rate) * SILENCE_WARNING_S;
        if interleaved.iter().any(|&s| s != 0.0) {
            self.silent_frames = 0;
            return;
        }
        let before = self.silent_frames;
        self.silent_frames += interleaved.len() as u64 / u64::from(self.parts.format.channels);
        if before < limit && self.silent_frames >= limit {
            tracing::warn!(
                "every input has been digital silence for {SILENCE_WARNING_S} s; check the \
                 microphone permission and, for Dante, the routing in Dante Controller"
            );
        }
    }
}

/// Also runs when the worker panics, so that the engine always closes its utterances.
impl Drop for Worker {
    fn drop(&mut self) {
        if self.announced {
            self.parts.sink.deliver(FrameMessage::StreamEnded {
                stream: self.parts.stream,
            });
            self.parts.meters.end();
        }
    }
}

fn sample_time(position: u64) -> TimeDelta {
    let micros = u128::from(position) * 1_000_000 / u128::from(SAMPLE_RATE_HZ);
    TimeDelta::microseconds(micros as i64)
}

/// Waits for a slow engine only when the source waits too. Otherwise the meters would stand still
/// and the ring would overflow for all channels.
fn deliver(parts: &WorkerParts, block: AudioBlock) -> Delivery {
    if !parts.lossless {
        return parts.sink.deliver(FrameMessage::Block(block));
    }
    loop {
        let delivery = parts.sink.deliver(FrameMessage::Block(block.clone()));
        if delivery != Delivery::Full || parts.signal.quit.load(Relaxed) {
            return delivery;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ring::rt_ring,
        test_util::{channel, sine},
    };
    use opencomm_core::frames::{FrameReceiver, frame_channel};

    const FORMAT: StreamFormat = StreamFormat {
        sample_rate: 48_000,
        channels: 4,
    };

    fn worker(selected: &[u16], capacity: usize) -> (Worker, Selection, FrameReceiver) {
        let (sink, receiver) = frame_channel(capacity);
        let selection = Selection::default();
        selection.set(selected.iter().map(|&n| channel(n)).collect());
        let worker = Worker::new(WorkerParts {
            stream: StreamId(7),
            format: FORMAT,
            started_at: Utc::now(),
            lossless: false,
            selection: selection.clone(),
            sink: Arc::new(sink),
            meters: Arc::new(Meters::new()),
            signal: Arc::default(),
        })
        .unwrap();
        (worker, selection, receiver)
    }

    fn blocks(receiver: &FrameReceiver) -> Vec<AudioBlock> {
        std::iter::from_fn(|| receiver.try_recv().ok())
            .filter_map(|message| match message {
                FrameMessage::Block(block) => Some(block),
                _ => None,
            })
            .collect()
    }

    /// 10 ms in which every channel has its own number as a constant level.
    fn step() -> Vec<f32> {
        [0.1, 0.2, 0.3, 0.4].repeat(480)
    }

    #[test]
    fn a_ring_overrun_has_its_exact_length_downstream() {
        let (mut sink, reader, _) = rt_ring(4, 4_800);
        sink.push(&vec![0.1f32; 4_000 * 4], |s| s);
        sink.push(&vec![0.1f32; 2_400 * 4], |s| s); // does not fit
        let (mut worker, _, receiver) = worker(&[2], 1000);
        let mut buf = vec![0f32; 4_000 * 4];
        let mut reader = reader;
        assert_eq!(reader.read(&mut buf), Read::Frames(4_000));
        worker.process(&buf);
        sink.push(&step().repeat(2), |s| s);
        drop(sink);
        worker.run(reader);

        let blocks = blocks(&receiver);
        let gap = blocks.iter().position(|b| b.lost_before > 0).unwrap();
        let before = &blocks[gap - 1];
        let after = &blocks[gap];
        assert_eq!(after.position, 6_400 / 3);
        assert_eq!(
            before.position + before.samples.len() as u64 + after.lost_before,
            after.position
        );
        assert_eq!(blocks.iter().filter(|b| b.lost_before > 0).count(), 1);
    }

    #[test]
    fn a_selection_changes_live_and_a_full_queue_is_reported() {
        let (mut worker, selection, receiver) = worker(&[1], 2);
        for _ in 0..10 {
            worker.process(&step());
        }
        let first = blocks(&receiver);
        assert_eq!(first.len(), 2);
        assert_eq!((first[0].position, first[0].lost_before), (0, 0));
        let end = first[1].position + first[1].samples.len() as u64;

        // The next block of channel 1 knows what the queue refused, channel 4 what it missed, and
        // channel 99 does not exist on this device.
        selection.set(vec![channel(4), channel(1), channel(99), channel(4)]);
        worker.process(&step());
        let mut second = blocks(&receiver);
        second.sort_by_key(|b| b.channel);
        assert_eq!(second.len(), 2);
        assert_eq!(second[0].lost_before, second[0].position - end);
        assert!(second[0].lost_before > 1000);
        assert_eq!(second[1].channel, channel(4));
        assert_eq!((second[1].position, second[1].lost_before), (1600, 1600));

        // Unchanged channels continue without a gap when another one is removed.
        selection.set(vec![channel(4)]);
        worker.process(&step());
        let third = blocks(&receiver);
        assert_eq!(third.len(), 1);
        assert_eq!(third[0].lost_before, 0);
        assert!(
            third[0]
                .samples
                .iter()
                .skip(80)
                .all(|s| (s - 0.4).abs() < 1e-3)
        );
    }

    #[test]
    fn sleep_becomes_a_gap_and_drift_moves_the_clock() {
        let (mut worker, _, receiver) = worker(&[1], 100);
        worker.process(&step());
        let now = Utc::now();
        worker.parts.started_at -= TimeDelta::hours(1);
        worker.last_audio_at -= TimeDelta::hours(1);
        worker.process(&step());
        let slept = blocks(&receiver).pop().unwrap();
        let hour = 3600 * u64::from(SAMPLE_RATE_HZ);
        assert!(slept.lost_before.abs_diff(hour) < 16_000);
        assert!((slept.captured_at - now).abs() < TimeDelta::seconds(1));

        // Clock off by 5 s while audio keeps coming: only the times change.
        for offset in [-5, 5] {
            worker.parts.started_at += TimeDelta::seconds(offset);
            worker.process(&step());
            let block = blocks(&receiver).pop().unwrap();
            assert_eq!(block.lost_before, 0);
            assert!((block.captured_at - now).abs() < TimeDelta::seconds(1));
        }
    }

    #[test]
    fn the_stream_is_announced_and_always_ended() {
        let (mut sink, reader, _) = rt_ring(4, 48_000);
        let tone = sine(48_000, 440.0, 0.5, 0.1);
        let interleaved: Vec<f32> = tone.iter().flat_map(|&s| [0.0, s, 0.0, 0.0]).collect();
        // Odd buffer sizes still give blocks of 10 ms.
        for block in interleaved.chunks(4 * 113) {
            sink.push(block, |s| s);
        }
        drop(sink);
        let (worker, _, receiver) = worker(&[2], 100);
        let meters = worker.parts.meters.clone();
        worker.run(reader);
        let all: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
        assert!(matches!(
            all[0],
            FrameMessage::StreamStarted {
                stream: StreamId(7),
                ..
            }
        ));
        assert_eq!(
            all.last(),
            Some(&FrameMessage::StreamEnded {
                stream: StreamId(7)
            })
        );
        assert_eq!(all.len(), 12);
        assert_eq!(meters.channels(), 0);
    }

    #[test]
    fn a_panic_still_ends_the_stream() {
        struct Broken(opencomm_core::frames::FrameSender);
        impl FrameSink for Broken {
            fn deliver(&self, message: FrameMessage) -> Delivery {
                assert!(!matches!(message, FrameMessage::Block(_)), "test panic");
                self.0.deliver(message)
            }
        }
        let (mut worker, _, _) = worker(&[1], 1);
        let (tx, receiver) = frame_channel(10);
        worker.parts.sink = Arc::new(Broken(tx));
        let (mut sink, reader, _) = rt_ring(4, 4_800);
        sink.push(&step(), |s| s);
        drop(sink);
        assert!(thread::spawn(move || worker.run(reader)).join().is_err());
        assert!(matches!(
            receiver.try_recv(),
            Ok(FrameMessage::StreamStarted { .. })
        ));
        assert!(matches!(
            receiver.try_recv(),
            Ok(FrameMessage::StreamEnded { .. })
        ));
    }
}
