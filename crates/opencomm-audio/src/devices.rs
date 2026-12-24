//! Device enumeration, and opening an input through cpal.

use crate::{
    resample::Filter,
    ring::{Fault, RtSink, StreamStats, rt_ring},
    stream::{OpenError, OpenStream, Opener, StreamFormat},
};
use chrono::Utc;
use cpal::{
    ErrorKind, FromSample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use opencomm_core::{
    api::{DeviceList, InputDevice, OutputDevice},
    traits::{AudioDevices, AudioError},
};
use std::{str::FromStr, sync::atomic::Ordering::Relaxed, time::Duration};

const OPEN_TIMEOUT: Duration = Duration::from_secs(3);

/// Lists the devices of the default cpal host. Keeps no state and opens no stream.
///
/// The number of input channels is the maximum over `supported_input_configs()` on macOS, because
/// the default configuration covers only the first CoreAudio stream of a device. On macOS an output
/// is an internal speaker only with data source `ispk` or the uid `BuiltInSpeakerDevice`.
#[derive(Clone, Copy, Debug, Default)]
pub struct CpalDevices;

impl AudioDevices for CpalDevices {
    fn list(&self) -> Result<DeviceList, AudioError> {
        let host = cpal::default_host();
        let default_input = host.default_input_device().and_then(|d| d.id().ok());
        let default_output = host.default_output_device().and_then(|d| d.id().ok());
        let mut list = DeviceList::default();
        for device in host.input_devices().map_err(list_error)? {
            match describe(&device).and_then(|named| Ok((named, probe(&device)?))) {
                Ok(((id, name), current)) => list.inputs.push(InputDevice {
                    is_default: default_input.as_ref() == Some(&id),
                    id: id.to_string(),
                    name,
                    channels: current.format.channels,
                    sample_rate_hz: current.format.sample_rate,
                }),
                Err(error) => skipped(&device, &error),
            }
        }
        for device in host.output_devices().map_err(list_error)? {
            match describe(&device) {
                Ok((id, name)) => list.outputs.push(OutputDevice {
                    is_default: default_output.as_ref() == Some(&id),
                    is_internal_speaker: is_internal_speaker(&id),
                    id: id.to_string(),
                    name,
                }),
                Err(error) => skipped(&device, &error),
            }
        }
        Ok(list)
    }
}

#[cfg(target_os = "macos")]
fn is_internal_speaker(id: &cpal::DeviceId) -> bool {
    // The id is "coreaudio:<uid>", and the uid may contain colons.
    id.to_string()
        .split_once(':')
        .is_some_and(|(_, uid)| crate::macos::is_internal_speaker(uid))
}

#[cfg(not(target_os = "macos"))]
fn is_internal_speaker(_id: &cpal::DeviceId) -> bool {
    false
}

/// One bad driver must not hide the other devices.
fn skipped(device: &cpal::Device, error: &cpal::Error) {
    tracing::warn!(%device, %error, "audio device left out of the list");
}

fn list_error(error: cpal::Error) -> AudioError {
    match error.kind() {
        ErrorKind::PermissionDenied => AudioError::PermissionDenied,
        ErrorKind::HostUnavailable => AudioError::Unavailable(error.to_string()),
        _ => AudioError::Device(error.to_string()),
    }
}

fn describe(device: &cpal::Device) -> Result<(cpal::DeviceId, String), cpal::Error> {
    let id = device.id()?;
    let name = match device.description() {
        Ok(description) => description.name().to_owned(),
        Err(_) => id.to_string(),
    };
    Ok((id, name))
}

struct Current {
    format: StreamFormat,
    sample_format: SampleFormat,
}

/// All input channels, and the rate at which the device runs right now.
fn probe(device: &cpal::Device) -> Result<Current, cpal::Error> {
    let config = device.default_input_config()?;
    let mut channels = config.channels();
    // ALSA lists possibilities there (often up to 64) and not what the device has.
    if cfg!(target_os = "macos") {
        for range in device.supported_input_configs()? {
            channels = channels.max(range.channels());
        }
    }
    Ok(Current {
        format: StreamFormat {
            sample_rate: config.sample_rate(),
            channels,
        },
        sample_format: config.sample_format(),
    })
}

/// The exact id, or else the only input with this name: the CoreAudio id of a USB device without a
/// serial number changes with the port. Never another device.
fn find_input(selector: &str) -> Result<cpal::Device, OpenError> {
    let host = cpal::default_host();
    let by_id = cpal::DeviceId::from_str(selector)
        .ok()
        .and_then(|id| host.device_by_id(&id));
    if let Some(device) = by_id {
        return Ok(device);
    }
    let mut named = host
        .input_devices()
        .map_err(open_error)?
        .filter(|d| d.description().is_ok_and(|x| x.name() == selector));
    match (named.next(), named.next()) {
        (Some(device), None) => Ok(device),
        (Some(_), Some(_)) => Err(OpenError::Ambiguous(selector.into())),
        (None, _) => Err(OpenError::NotFound(selector.into())),
    }
}

fn open_error(error: cpal::Error) -> OpenError {
    match error.kind() {
        ErrorKind::PermissionDenied => OpenError::PermissionDenied,
        _ => OpenError::Failed(error.to_string()),
    }
}

/// The error callback. It can run on a realtime thread, so it uses only atomics.
pub(crate) fn on_stream_error(stats: &StreamStats, error: &cpal::Error) {
    match error.kind() {
        ErrorKind::Xrun => {
            stats.xruns.fetch_add(1, Relaxed);
        }
        // The stream goes on.
        ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged => {}
        ErrorKind::DeviceNotAvailable => stats.set_fault(Fault::Disconnected),
        ErrorKind::StreamInvalidated => stats.set_fault(Fault::Invalidated),
        _ => stats.set_fault(Fault::Failed),
    }
}

/// Opens real devices.
pub(crate) struct DeviceOpener;

impl Opener for DeviceOpener {
    fn open(&mut self, selector: &str) -> Result<OpenStream, OpenError> {
        let device = find_input(selector)?;
        let (id, name) = describe(&device).map_err(open_error)?;
        // On macOS cpal would record an output-only device through a loopback tap.
        if !device.supports_input() {
            return Err(OpenError::Failed(format!("{name} has no inputs")));
        }
        // Read directly before opening: cpal writes the rate of the device when the request
        // differs from the current rate, so the current rate is the only safe request.
        let Current {
            format,
            sample_format,
        } = probe(&device).map_err(open_error)?;
        if format.channels == 0 || !Filter::supports(format.sample_rate) {
            return Err(OpenError::Failed(format!(
                "{name} runs with {} channels at {} Hz, which is not supported",
                format.channels, format.sample_rate
            )));
        }
        let (sink, reader, stats) = rt_ring(format.channels, format.ring_frames());
        let build = Build {
            device: &device,
            format,
            sink,
        };
        let error_stats = stats.clone();
        let on_error = move |error: cpal::Error| on_stream_error(&error_stats, &error);
        let stream = match sample_format {
            // CoreAudio always converts to f32.
            _ if cfg!(target_os = "macos") => build.input::<f32>(on_error),
            SampleFormat::F32 => build.input::<f32>(on_error),
            SampleFormat::F64 => build.input::<f64>(on_error),
            SampleFormat::I8 => build.input::<i8>(on_error),
            SampleFormat::I16 => build.input::<i16>(on_error),
            SampleFormat::I24 => build.input::<cpal::I24>(on_error),
            SampleFormat::I32 => build.input::<i32>(on_error),
            SampleFormat::U8 => build.input::<u8>(on_error),
            SampleFormat::U16 => build.input::<u16>(on_error),
            SampleFormat::U32 => build.input::<u32>(on_error),
            other => {
                return Err(OpenError::Failed(format!(
                    "{name} uses the sample format {other}, which is not supported"
                )));
            }
        }
        .map_err(open_error)?;
        stream.play().map_err(open_error)?;
        Ok(OpenStream {
            format,
            id: id.to_string(),
            name,
            started_at: Utc::now(),
            reader,
            stats,
            lossless: false,
            guard: Box::new(stream),
        })
    }

    fn probe(&mut self, selector: &str) -> Option<StreamFormat> {
        let device = find_input(selector).ok()?;
        probe(&device).ok().map(|current| current.format)
    }

    fn uses_devices(&self) -> bool {
        true
    }
}

struct Build<'a> {
    device: &'a cpal::Device,
    format: StreamFormat,
    sink: RtSink,
}

impl Build<'_> {
    fn input<T>(
        self,
        on_error: impl FnMut(cpal::Error) + Send + 'static,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let config = cpal::StreamConfig {
            channels: self.format.channels,
            sample_rate: self.format.sample_rate,
            // Another value would change the buffer size of the device for every app.
            buffer_size: cpal::BufferSize::Default,
        };
        let mut sink = self.sink;
        self.device.build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                sink.push(data, <f32 as FromSample<T>>::from_sample_);
            },
            on_error,
            Some(OPEN_TIMEOUT),
        )
    }
}

/// Calls a function when an audio device appears or disappears, until it is dropped.
///
/// The function runs on a thread of the audio system and must return quickly. Several calls come
/// together, so wait about 300 ms before listing the devices again.
pub struct DeviceWatch {
    #[cfg(target_os = "macos")]
    _listener: crate::macos::DeviceListListener,
}

impl DeviceWatch {
    /// `None` when the system does not report changes, as on Linux.
    #[cfg(target_os = "macos")]
    pub fn new(on_change: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        match crate::macos::DeviceListListener::new(on_change) {
            Ok(listener) => Some(Self {
                _listener: listener,
            }),
            Err(status) => {
                tracing::warn!(status, "cannot watch the audio device list");
                None
            }
        }
    }

    /// `None` when the system does not report changes, as on Linux.
    #[cfg(not(target_os = "macos"))]
    pub fn new(_on_change: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_works_without_a_sound_card() {
        // A container may have no audio system at all; then the error must be a clean one.
        match CpalDevices.list() {
            Ok(list) => {
                println!("{list:#?}");
                for input in &list.inputs {
                    assert!(input.channels > 0 && !input.id.is_empty());
                }
                if cfg!(not(target_os = "macos")) {
                    assert!(list.outputs.iter().all(|o| !o.is_internal_speaker));
                }
            }
            Err(error) => println!("no audio system: {error}"),
        }
    }

    #[test]
    fn a_missing_device_is_never_replaced() {
        for selector in ["", "no such device", "alsa:nothing", "coreaudio:nothing"] {
            assert!(DeviceOpener.open(selector).is_err(), "{selector:?}");
            assert_eq!(DeviceOpener.probe(selector), None);
        }
        assert_eq!(
            OpenError::NotFound("Dante Virtual Soundcard".into()).to_string(),
            "Dante Virtual Soundcard is not available"
        );
    }
}
