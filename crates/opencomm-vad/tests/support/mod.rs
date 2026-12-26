//! The shared recordings, read from `OPENCOMM_TEST_CORPUS`. Also used by the engine tests.
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Manifest {
    sessions: Vec<RawSession>,
}
#[derive(Deserialize)]
struct RawSession {
    file: PathBuf,
    events: Vec<Event>,
}

/// One utterance. The channel is 1-based.
#[derive(Clone, Deserialize)]
pub struct Event {
    pub channel: u16,
    pub start_s: f64,
    pub end_s: f64,
    pub gap_before_s: f64,
}

pub struct Session {
    pub name: String,
    pub events: Vec<Event>,
    /// 16 kHz mono, by channel.
    pub channels: Vec<Vec<f32>>,
}

/// `None`, with a printed reason, when the corpus is not available.
pub fn sessions() -> Option<Vec<Session>> {
    let Some(dir) = std::env::var_os("OPENCOMM_TEST_CORPUS").map(PathBuf::from) else {
        eprintln!("skipped: OPENCOMM_TEST_CORPUS is not set");
        return None;
    };
    let text = std::fs::read_to_string(dir.join("manifest.json")).expect("manifest.json");
    let manifest: Manifest = serde_json::from_str(&text).expect("a valid manifest");
    Some(
        manifest
            .sessions
            .into_iter()
            .map(|s| load(&dir, s))
            .collect(),
    )
}

fn load(dir: &Path, raw: RawSession) -> Session {
    let name = raw.file.file_name().expect("a file name").to_owned();
    let mut reader = hound::WavReader::open(dir.join(&name)).expect("a session file");
    let spec = reader.spec();
    let data: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().map(Result::unwrap).collect(),
        hound::SampleFormat::Int => {
            let k = 1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.unwrap() as f32 * k)
                .collect()
        }
    };
    let n = usize::from(spec.channels);
    let channels = (0..n)
        .map(|c| {
            let mono: Vec<f32> = data[c..].iter().step_by(n).copied().collect();
            to_16k(&mono, spec.sample_rate as usize)
        })
        .collect();
    Session {
        name: name.to_string_lossy().into_owned(),
        events: raw.events,
        channels,
    }
}

/// Windowed sinc with one kernel per phase, good enough for a test.
fn to_16k(x: &[f32], rate: usize) -> Vec<f32> {
    let gcd = {
        let (mut a, mut b) = (rate, 16_000);
        while b > 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let (up, down) = (16_000 / gcd, rate / gcd);
    let length = x.len() * up / down;
    if x.iter().all(|v| *v == 0.0) {
        return vec![0.0; length];
    }
    let ratio = down as f64 / up as f64;
    let (fc, half) = (0.92 / ratio, (16.0 * ratio) as usize);
    let pi = std::f64::consts::PI;
    let kernels: Vec<Vec<f32>> = (0..up)
        .map(|phase| {
            (0..=2 * half)
                .map(|j| {
                    let d = j as f64 - half as f64 - phase as f64 / up as f64;
                    let a = pi * d * fc;
                    let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
                    (fc * sinc * (0.5 + 0.5 * (pi * d / (half + 1) as f64).cos())) as f32
                })
                .collect()
        })
        .collect();
    let mut padded = vec![0.0; half];
    padded.extend_from_slice(x);
    padded.resize(x.len() + 2 * half + 1, 0.0);
    (0..length)
        .map(|n| {
            let (i, phase) = (n * down / up, n * down % up);
            kernels[phase]
                .iter()
                .zip(&padded[i..])
                .map(|(k, v)| k * v)
                .sum()
        })
        .collect()
}
