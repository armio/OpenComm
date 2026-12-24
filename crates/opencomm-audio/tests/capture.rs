//! The public capture object from a source to the frame queue.

mod common;

use common::{file, record, request, rig, write_wav};
use opencomm_audio::Pace;
use opencomm_core::{status::CaptureState, traits::CaptureControl};
use std::{
    f64::consts::TAU,
    path::PathBuf,
    time::{Duration, Instant},
};

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt()
}

#[test]
fn every_file_format_gives_the_right_channels() {
    use hound::SampleFormat::{Float, Int};
    let dir = tempfile::tempdir().unwrap();
    for (rate, channels, spec) in [
        (48_000, 8, (16, Int)),
        (44_100, 6, (24, Int)),
        (96_000, 5, (32, Int)),
        (16_000, 5, (32, Float)),
    ] {
        let path = write_wav(dir.path(), rate, channels, spec, 2.0);
        // The queue is far too small: a fast file waits and loses nothing.
        let rig = rig(file(&path, Pace::Fast, false), 5);
        rig.capture.start(request("ignored", &[5, 2, 99]));
        let recording = record(&rig.frames);
        let running = rig.wait_for(CaptureState::Running);
        assert_eq!(running.sample_rate_hz, Some(rate));
        assert_eq!(running.device_channels, Some(channels));
        let stopped = rig.wait_for(CaptureState::Stopped);
        assert_eq!(stopped.reason.as_deref(), Some("the audio file has ended"));
        assert_eq!(rig.meters.lost_frames(), 0);

        assert_eq!(
            recording.channels.keys().copied().collect::<Vec<_>>(),
            [2, 5]
        );
        for (number, samples) in &recording.channels {
            assert!(
                (31_950..=32_000).contains(&samples.len()),
                "{}",
                samples.len()
            );
            let hz = 300.0 + 100.0 * f64::from(*number);
            let error: Vec<f32> = samples
                .iter()
                .enumerate()
                .skip(500)
                .take(31_000)
                .map(|(n, s)| s - (0.5 * (TAU * hz * n as f64 / 16_000.0).sin()) as f32)
                .collect();
            assert!(rms(&error) < 1e-3, "{path:?}, channel {number}");
        }
    }
}

#[test]
fn a_fast_file_stops_at_once_when_nobody_reads() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_wav(dir.path(), 48_000, 2, (16, hound::SampleFormat::Int), 5.0);
    let rig = rig(file(&path, Pace::Fast, true), 3);
    rig.capture.start(request("", &[1, 2]));
    rig.wait_for(CaptureState::Running);
    let before = Instant::now();
    rig.capture.stop();
    assert!(before.elapsed() < Duration::from_secs(1));
    assert_eq!(rig.capture.status().state, CaptureState::Stopped);
}

#[test]
fn bad_files_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let text = dir.path().join("text.wav");
    std::fs::write(&text, "not a WAV file").unwrap();
    let empty = write_wav(dir.path(), 48_000, 2, (16, hound::SampleFormat::Int), 0.0);
    for path in [text, dir.path().join("missing.wav")] {
        let rig = rig(file(&path, Pace::Fast, false), 100);
        rig.capture.start(request("", &[1]));
        let status = rig.wait_for(CaptureState::Reconnecting);
        let reason = status.reason.unwrap();
        assert!(reason.contains(&path.display().to_string()), "{reason}");
    }
    let rig = rig(file(&empty, Pace::Fast, true), 100);
    rig.capture.start(request("", &[1]));
    rig.wait_for(CaptureState::Stopped);
}

/// ALSA has a `null` device even without a sound card. It has no clock, so it delivers more audio
/// than any device and the ring overflows; the accounting must survive that.
#[cfg(target_os = "linux")]
#[test]
fn the_alsa_null_device_goes_through_the_whole_path() {
    use opencomm_audio::{CpalDevices, InputSource};
    use opencomm_core::{frames::FrameMessage, traits::AudioDevices};

    let list = match CpalDevices.list() {
        Ok(list) => list,
        Err(error) => {
            println!("skipped: {error}");
            return;
        }
    };
    let Some(null) = list.inputs.iter().find(|d| d.id.ends_with(":null")) else {
        println!("skipped: ALSA has no null device here");
        return;
    };
    let rig = rig(InputSource::Device, 1_000_000);
    rig.capture.start(request(&null.id, &[1]));
    let running = rig.wait_for(CaptureState::Running);
    assert_eq!(running.device.as_ref(), Some(&null.id));
    assert_eq!(running.sample_rate_hz, Some(null.sample_rate_hz));
    assert_eq!(running.device_channels, Some(null.channels));
    std::thread::sleep(Duration::from_millis(300));
    rig.capture.stop();
    assert_eq!(rig.capture.status().state, CaptureState::Stopped);

    let (mut end, mut blocks, mut ended) = (0, 0, false);
    while let Ok(message) = rig.frames.try_recv() {
        match message {
            FrameMessage::Block(block) => {
                assert_eq!(block.position, end + block.lost_before);
                end = block.position + block.samples.len() as u64;
                blocks += 1;
            }
            FrameMessage::StreamEnded { .. } => ended = true,
            FrameMessage::StreamStarted { .. } => {}
        }
    }
    println!("{blocks} blocks, {} frames lost", rig.meters.lost_frames());
    assert!(blocks > 0 && ended);
}

fn corpus() -> Option<PathBuf> {
    let path = std::env::var_os("OPENCOMM_TEST_CORPUS").map(PathBuf::from);
    if path.is_none() {
        println!("skipped: OPENCOMM_TEST_CORPUS is not set");
    }
    path
}

#[derive(serde::Deserialize)]
struct Manifest {
    sessions: Vec<Session>,
}

#[derive(serde::Deserialize)]
struct Session {
    file: PathBuf,
    sample_rate: u32,
    channels: u16,
    duration_s: f64,
    events: Vec<Speech>,
}

#[derive(serde::Deserialize)]
struct Speech {
    channel: u16,
    start_s: f64,
    end_s: f64,
}

/// Plays a recorded session and checks that each channel is loud exactly where somebody speaks.
fn play_session(name: &str) {
    let Some(corpus) = corpus() else { return };
    let manifest = std::fs::read(corpus.join("manifest.json")).unwrap();
    let manifest: Manifest = serde_json::from_slice(&manifest).unwrap();
    let session = manifest
        .sessions
        .into_iter()
        .find(|s| s.file.file_name().is_some_and(|f| f == name))
        .unwrap();
    let rig = rig(file(&corpus.join(name), Pace::Fast, false), 4096);
    let all: Vec<u16> = (1..=session.channels).collect();
    rig.capture.start(request("", &all));
    let start = Instant::now();
    let recording = record(&rig.frames);
    println!("{name}: {} s in {:?}", session.duration_s, start.elapsed());
    let running = rig.wait_for(CaptureState::Running);
    assert_eq!(running.sample_rate_hz, Some(session.sample_rate));
    assert_eq!(running.device_channels, Some(session.channels));
    rig.wait_for(CaptureState::Stopped);
    assert_eq!(recording.channels.len(), usize::from(session.channels));

    for (number, samples) in &recording.channels {
        let expected = session.duration_s * 16_000.0;
        assert!(
            (samples.len() as f64 - expected).abs() < 50.0,
            "{}",
            samples.len()
        );
        let at = |s: f64| ((s * 16_000.0) as usize).min(samples.len());
        let mut speech: Vec<_> = session
            .events
            .iter()
            .filter(|e| e.channel == *number)
            .collect();
        speech.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
        let (mut spoken, mut quiet, mut end) = (vec![], vec![], 0.0);
        for event in speech {
            quiet.extend_from_slice(&samples[at(end)..at(event.start_s).max(at(end))]);
            spoken.extend_from_slice(&samples[at(event.start_s)..at(event.end_s)]);
            end = event.end_s;
        }
        quiet.extend_from_slice(&samples[at(end)..]);
        let db = |x: &[f32]| 20.0 * rms(x).max(1e-6).log10();
        println!(
            "  channel {number}: speech {:.1} dBFS, else {:.1}",
            db(&spoken),
            db(&quiet)
        );
        if !spoken.is_empty() {
            assert!(db(&spoken) > db(&quiet) + 6.0, "channel {number}");
        }
    }
}

#[test]
fn a_session_with_4_channels_at_48_khz() {
    play_session("session_4ch_48k.wav");
}

#[test]
fn a_session_with_2_channels_at_44_1_khz() {
    play_session("session_2ch_44k1.wav");
}
