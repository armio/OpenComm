//! The real detector and the whole pipeline on the recorded sessions, with a scripted model.
#[path = "../../opencomm-vad/tests/support/mod.rs"]
mod support;

use chrono::{DateTime, TimeDelta, Utc};
use opencomm_core::{
    config::VadConfig,
    events::EngineEvent,
    frames::{AudioBlock, Delivery, FrameMessage, FrameSink, StreamId, frame_channel},
    model::ChannelIndex,
    traits::{EngineChannel, EngineSettings, SttError, TranscribeOptions, Transcriber, Transcript},
};
use opencomm_engine::{Detectors, run_to_end};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

struct Counter;
impl Transcriber for Counter {
    fn model_id(&self) -> &str {
        "counter"
    }
    fn transcribe(&mut self, a: &[f32], _: &TranscribeOptions) -> Result<Transcript, SttError> {
        assert!(!a.is_empty() && a.len() <= 30 * 16_000);
        Ok(Transcript {
            text: format!("{} samples", a.len()),
            ..Transcript::default()
        })
    }
}

#[test]
fn sessions_give_one_message_per_utterance_and_none_on_silent_channels() {
    let Some(sessions) = support::sessions() else {
        return;
    };
    let mut utterances = 0;
    for session in sessions {
        let index = |i: usize| ChannelIndex::from_buffer_index(i).unwrap();
        let settings = EngineSettings {
            channels: (0..session.channels.len())
                .map(|i| EngineChannel {
                    index: index(i),
                    gate_dbfs: None,
                })
                .collect(),
            vad: VadConfig::default(),
            vocabulary: vec![],
            keep_audio: false,
            max_wait: Duration::from_secs(120),
            double_check: true,
        };
        let epoch: DateTime<Utc> = DateTime::UNIX_EPOCH;
        let (tx, frames) = frame_channel(256);
        let audio = session.channels;
        let feeder = std::thread::spawn(move || {
            let stream = StreamId(1);
            tx.deliver(FrameMessage::StreamStarted {
                stream,
                started_at: epoch,
            });
            for start in (0..audio[0].len()).step_by(160) {
                for (i, channel) in audio.iter().enumerate() {
                    let end = (start + 160).min(channel.len());
                    let block = FrameMessage::Block(AudioBlock {
                        stream,
                        channel: index(i),
                        position: start as u64,
                        captured_at: epoch + TimeDelta::microseconds(start as i64 * 125 / 2),
                        lost_before: 0,
                        samples: channel[start..end].into(),
                    });
                    while tx.deliver(block.clone()) == Delivery::Full {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
            tx.deliver(FrameMessage::StreamEnded { stream });
        });
        let events = Arc::new(Mutex::new(vec![]));
        let sink = events.clone();
        run_to_end(
            &frames,
            Box::new(Counter),
            &settings,
            Detectors::embedded(),
            Arc::new(move |event| sink.lock().unwrap().push(event)),
        )
        .unwrap();
        feeder.join().unwrap();

        // channel, first and last second of speech
        let messages: Vec<(u16, f64, f64)> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                EngineEvent::Transcribed(t) => {
                    let start = (t.started_at - epoch).num_milliseconds() as f64 / 1e3;
                    Some((
                        t.channel.number(),
                        start,
                        start + f64::from(t.duration_ms) / 1e3,
                    ))
                }
                EngineEvent::Dropped { .. } => panic!("{}: {e:?}", session.name),
                _ => None,
            })
            .collect();
        println!("{}: {} messages", session.name, messages.len());
        for (channel, start, end) in &messages {
            let real =
                |e: &support::Event| e.channel == *channel && *start < e.end_s && *end > e.start_s;
            assert!(
                session.events.iter().any(real),
                "{}: channel {channel} at {start} is not speech",
                session.name
            );
        }
        for e in &session.events {
            utterances += 1;
            let id = format!("{} channel {} at {}", session.name, e.channel, e.start_s);
            let hit = messages
                .iter()
                .find(|m| m.0 == e.channel && m.1 < e.end_s && m.2 > e.start_s)
                .unwrap_or_else(|| panic!("missed {id}"));
            if e.gap_before_s >= 2.0 {
                assert!(
                    hit.1 >= e.start_s - 0.15,
                    "merged with the one before: {id}"
                );
            }
        }
    }
    assert_eq!(utterances, 48);
}
