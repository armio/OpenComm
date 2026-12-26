//! Alert tones through cpal, for every system except macOS.

use super::{AlertTone, Output, Playing, Renderer, Shared, synthesize};
use cpal::{
    BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

pub(super) struct DeviceOutput;

struct CpalPlaying {
    shared: Arc<Shared>,
    duration: Duration,
    _stream: cpal::Stream,
}

impl Playing for CpalPlaying {
    fn duration(&self) -> Duration {
        self.duration
    }
    fn is_finished(&self) -> bool {
        self.shared.finished.load(Relaxed)
    }
    fn has_failed(&self) -> bool {
        self.shared.failed.load(Relaxed)
    }
    fn stop(&self) {
        self.shared.stop.store(true, Relaxed);
    }
}

impl Output for DeviceOutput {
    /// Nothing here tells.
    fn is_internal_speaker(&self, _device_id: &str) -> bool {
        false
    }

    fn open(&self, device_id: &str, tone: &AlertTone) -> Result<Box<dyn Playing>, String> {
        let id: cpal::DeviceId = device_id
            .parse()
            .map_err(|error| format!("invalid device id: {error}"))?;
        // `device_by_id` pins the stream. `default_output_device` would follow the system default.
        let device = cpal::default_host()
            .device_by_id(&id)
            .ok_or("the device is gone")?;
        // The current configuration: cpal would write any other sample rate to the hardware.
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let config = StreamConfig {
            buffer_size: BufferSize::Default,
            ..supported.config()
        };
        macro_rules! start_as {
            ($($format:ident => $sample:ty),*) => {
                match supported.sample_format() {
                    $(SampleFormat::$format => start::<$sample>(&device, config, tone),)*
                    other => return Err(format!("sample format {other} is not supported")),
                }
            };
        }
        let playing = start_as!(
            F32 => f32, F64 => f64, I8 => i8, I16 => i16, I24 => cpal::I24, I32 => i32,
            U8 => u8, U16 => u16, U32 => u32
        );
        Ok(Box::new(playing.map_err(|error| error.to_string())?))
    }
}

fn start<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    tone: &AlertTone,
) -> Result<CpalPlaying, cpal::Error> {
    let samples = synthesize(tone.level, config.sample_rate, tone.volume);
    let duration = Duration::from_secs_f64(samples.len() as f64 / f64::from(config.sample_rate));
    let shared = Arc::new(Shared::default());
    let mut renderer = Renderer::new(samples, config.sample_rate, config.channels, shared.clone());
    let errors = shared.clone();
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| renderer.fill(data, T::from_sample),
        move |error| {
            use cpal::ErrorKind::{RealtimeDenied, Xrun};
            if !matches!(error.kind(), Xrun | RealtimeDenied) {
                errors.failed.store(true, Relaxed);
            }
        },
        Some(Duration::from_secs(1)),
    )?;
    stream.play()?;
    Ok(CpalPlaying {
        shared,
        duration,
        _stream: stream,
    })
}
