//! Shared by the test binaries; each uses only a part.
#![allow(dead_code)]

use chrono::{DateTime, Utc};
use opencomm_audio::{AudioCapture, CaptureParts, InputSource, Pace};
use opencomm_core::{
    events::CaptureEvent,
    frames::{FrameMessage, FrameReceiver, StreamId, frame_channel},
    levels::Meters,
    model::ChannelIndex,
    status::{CaptureState, CaptureStatus},
    traits::CaptureRequest,
};
use std::{
    collections::BTreeMap,
    f64::consts::TAU,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

pub const LONG: Duration = Duration::from_secs(60);

pub fn channel(number: u16) -> ChannelIndex {
    ChannelIndex::new(number).unwrap()
}

pub fn request(device: &str, channels: &[u16]) -> CaptureRequest {
    CaptureRequest {
        device: device.into(),
        device_name: None,
        device_name_shared: false,
        channels: channels.iter().map(|&n| channel(n)).collect(),
    }
}

pub struct Rig {
    pub capture: AudioCapture,
    pub events: mpsc::Receiver<CaptureEvent>,
    pub frames: FrameReceiver,
    pub meters: Arc<Meters>,
}

pub fn rig(source: InputSource, capacity: usize) -> Rig {
    let (tx, events) = mpsc::channel();
    let (sink, frames) = frame_channel(capacity);
    let meters = Arc::new(Meters::new());
    let capture = AudioCapture::new(
        source,
        CaptureParts {
            sink: Arc::new(sink),
            meters: meters.clone(),
            events: Arc::new(move |event| {
                let _ = tx.send(event);
            }),
            thread_init: Arc::new(|| {}),
        },
    );
    Rig {
        capture,
        events,
        frames,
        meters,
    }
}

pub fn file(path: &Path, pace: Pace, looped: bool) -> InputSource {
    InputSource::WavFile {
        path: path.into(),
        pace,
        looped,
    }
}

impl Rig {
    pub fn wait_for(&self, state: CaptureState) -> CaptureStatus {
        let start = Instant::now();
        while start.elapsed() < LONG {
            if let Ok(CaptureEvent::State(status)) = self.events.recv_timeout(LONG)
                && status.state == state
            {
                return status;
            }
        }
        panic!("the state never became {state:?}");
    }
}

#[derive(Default)]
pub struct Recording {
    pub started_at: DateTime<Utc>,
    pub channels: BTreeMap<u16, Vec<f32>>,
}

/// Reads one stream to its end. Fails on every gap.
pub fn record(frames: &FrameReceiver) -> Recording {
    let mut recording = Recording::default();
    let mut current = StreamId::default();
    loop {
        match frames.recv_timeout(LONG).expect("the stream goes on") {
            FrameMessage::StreamStarted { stream, started_at } => {
                current = stream;
                recording.started_at = started_at;
            }
            FrameMessage::Block(block) => {
                assert_eq!(block.stream, current);
                assert_eq!(block.lost_before, 0);
                let samples = recording
                    .channels
                    .entry(block.channel.number())
                    .or_default();
                assert_eq!(block.position, samples.len() as u64);
                let expected_ms = block.position as i64 / 16;
                let ms = (block.captured_at - recording.started_at).num_milliseconds();
                assert!(
                    (ms - expected_ms).abs() <= 1,
                    "{ms} instead of {expected_ms}"
                );
                samples.extend(&block.samples);
            }
            FrameMessage::StreamEnded { stream } => {
                assert_eq!(stream, current);
                return recording;
            }
        }
    }
}

/// Channel `n` carries a sine of `300 + 100 n` Hz at half scale.
pub fn write_wav(
    dir: &Path,
    rate: u32,
    channels: u16,
    spec: (u16, hound::SampleFormat),
    secs: f64,
) -> PathBuf {
    let (bits_per_sample, sample_format) = spec;
    let path = dir.join(format!(
        "{rate}-{channels}-{bits_per_sample}-{sample_format:?}.wav"
    ));
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample,
        sample_format,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for n in 0..(f64::from(rate) * secs) as usize {
        for c in 1..=channels {
            let hz = 300.0 + 100.0 * f64::from(c);
            let value = 0.5 * (TAU * hz * n as f64 / f64::from(rate)).sin();
            match sample_format {
                hound::SampleFormat::Float => writer.write_sample(value as f32).unwrap(),
                hound::SampleFormat::Int => {
                    let scale = f64::from(1u32 << (bits_per_sample - 1));
                    writer.write_sample((value * scale) as i32).unwrap();
                }
            }
        }
    }
    writer.finalize().unwrap();
    path
}
