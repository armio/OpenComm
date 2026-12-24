//! Alone in its binary, because it measures time: cargo runs the binaries one after the other, so
//! the heavy tests do not take the processor away.

mod common;

use chrono::Utc;
use common::{channel, file, record, request, rig, write_wav};
use opencomm_audio::Pace;
use opencomm_core::{status::CaptureState, traits::CaptureControl};
use std::time::{Duration, Instant};

#[test]
fn a_realtime_file_behaves_like_a_device() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_wav(dir.path(), 48_000, 16, (16, hound::SampleFormat::Int), 1.0);
    let rig = rig(file(&path, Pace::Realtime, true), 100_000);
    let all: Vec<u16> = (1..=16).collect();
    rig.capture.start(request("", &all));
    rig.wait_for(CaptureState::Running);
    // Longer than the file, so it has to start again without a gap.
    std::thread::sleep(Duration::from_millis(2_500));
    let level = rig.meters.level(channel(16)).unwrap();
    assert!((level.peak_dbfs + 6.02).abs() < 0.2, "{level:?}");
    let before = Instant::now();
    rig.capture.stop();
    assert!(before.elapsed() < Duration::from_secs(1));
    let recording = record(&rig.frames);
    assert_eq!(recording.channels.len(), 16);
    let seconds = recording.channels[&1].len() as f64 / 16_000.0;
    let real = (Utc::now() - recording.started_at).as_seconds_f64();
    assert!(seconds > 2.3 && seconds < real, "{seconds} s in {real} s");
}
