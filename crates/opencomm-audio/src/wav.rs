//! Plays a WAV file as if it were a device: demos, headless mode and end-to-end tests.

use crate::{
    capture::Pace,
    resample::Filter,
    ring::{Fault, RtSink, rt_ring},
    stream::{OpenError, OpenStream, Opener, StreamFormat},
};
use chrono::Utc;
use hound::{SampleFormat, WavReader, WavSpec};
use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub struct WavOpener {
    pub path: PathBuf,
    pub pace: Pace,
    pub looped: bool,
}

struct Guard {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn check(spec: WavSpec) -> Result<StreamFormat, String> {
    match (spec.sample_format, spec.bits_per_sample) {
        (SampleFormat::Int, 8 | 16 | 24 | 32) | (SampleFormat::Float, 32) => {}
        (format, bits) => return Err(format!("{bits} bit {format:?} samples are not supported")),
    }
    if spec.channels == 0 {
        return Err("the file has no channels".into());
    }
    if !Filter::supports(spec.sample_rate) {
        return Err(format!("{} Hz is not supported", spec.sample_rate));
    }
    Ok(StreamFormat {
        sample_rate: spec.sample_rate,
        channels: spec.channels,
    })
}

impl Opener for WavOpener {
    fn open(
        &mut self,
        _device: &str,
        _name: Option<&str>,
        _name_shared: bool,
    ) -> Result<OpenStream, OpenError> {
        let path = self.path.display().to_string();
        let wav = WavReader::open(&self.path).map_err(|error| match error {
            hound::Error::IoError(e) if e.kind() == std::io::ErrorKind::NotFound => {
                OpenError::NotFound(path.clone())
            }
            error => OpenError::Failed(format!("{path}: {error}")),
        })?;
        let format = check(wav.spec()).map_err(|e| OpenError::Failed(format!("{path}: {e}")))?;
        let (sink, reader, stats) = rt_ring(format.channels, format.ring_frames());
        let stop = Arc::new(AtomicBool::new(false));
        let mut player = Player {
            wav,
            format,
            sink,
            pace: self.pace,
            looped: self.looped,
            stop: stop.clone(),
        };
        let ended = stats.clone();
        // Before the first sample is played, or the time stamps would run ahead of the clock.
        let started_at = Utc::now();
        let thread = thread::Builder::new()
            .name("audio-file".into())
            .spawn(move || {
                player.run();
                // Before the ring is dropped: the worker then finishes, and the supervisor must
                // know why.
                ended.set_fault(Fault::Ended);
                drop(player);
            })
            .map_err(|e| OpenError::Failed(format!("cannot start a thread: {e}")))?;
        Ok(OpenStream {
            format,
            name: file_name(&self.path).unwrap_or_else(|| path.clone()),
            id: path,
            started_at,
            reader,
            stats,
            lossless: self.pace == Pace::Fast,
            guard: Box::new(Guard {
                stop,
                thread: Some(thread),
            }),
        })
    }

    fn ignores_device(&self) -> bool {
        true
    }
}

fn file_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().into_owned())
}

struct Player {
    wav: WavReader<BufReader<File>>,
    format: StreamFormat,
    sink: RtSink,
    pace: Pace,
    looped: bool,
    stop: Arc<AtomicBool>,
}

impl Player {
    fn run(&mut self) {
        let channels = usize::from(self.format.channels);
        // 10 ms, or less when the ring of a very wide file is small.
        let frames = (self.format.sample_rate as usize / 100).min(self.format.ring_frames());
        let mut block = Vec::with_capacity(frames * channels);
        let start = Instant::now();
        let mut sent = 0u64;
        let mut sent_in_pass = 0u64;
        while !self.stop.load(Relaxed) {
            self.read(&mut block, frames * channels);
            let count = block.len() / channels;
            if count == 0 {
                // A file without a single frame would loop forever.
                if self.looped && sent_in_pass > 0 && self.wav.seek(0).is_ok() {
                    sent_in_pass = 0;
                    continue;
                }
                return;
            }
            sent += count as u64;
            sent_in_pass += count as u64;
            match self.pace {
                Pace::Realtime => {
                    // Like a device, which delivers a buffer after it was recorded.
                    let due = sent as f64 / f64::from(self.format.sample_rate);
                    thread::sleep(Duration::from_secs_f64(due).saturating_sub(start.elapsed()));
                }
                Pace::Fast => {
                    while self.sink.free_frames() < count {
                        if self.stop.load(Relaxed) {
                            return;
                        }
                        thread::sleep(Duration::from_micros(500));
                    }
                }
            }
            self.sink.push(&block, |s| s);
        }
    }

    /// Reads up to `samples` samples. A damaged file ends at the damage.
    fn read(&mut self, block: &mut Vec<f32>, samples: usize) {
        block.clear();
        let spec = self.wav.spec();
        let result = match spec.sample_format {
            SampleFormat::Float => collect(self.wav.samples::<f32>().take(samples), block, |s| s),
            SampleFormat::Int => {
                let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
                collect(self.wav.samples::<i32>().take(samples), block, |s| {
                    s as f32 * scale
                })
            }
        };
        if let Err(error) = result {
            tracing::warn!(%error, "the audio file is damaged; playback stops here");
        }
    }
}

fn collect<T>(
    samples: impl Iterator<Item = hound::Result<T>>,
    block: &mut Vec<f32>,
    to_f32: impl Fn(T) -> f32,
) -> hound::Result<()> {
    for sample in samples {
        block.push(to_f32(sample?));
    }
    Ok(())
}
