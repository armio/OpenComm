//! Device enumeration through cpal, and opening an input: through cpal, or on macOS with our own
//! unit ([`crate::auhal`]).

use crate::{
    resample::Filter,
    ring::{RtSink, StreamStats, rt_ring},
    stream::{OpenError, OpenStream, Opener, StreamFormat},
};
use chrono::Utc;
use cpal::{
    ErrorKind,
    traits::{DeviceTrait, HostTrait},
};
#[cfg(not(target_os = "macos"))]
use cpal::{FromSample, SampleFormat, SizedSample, traits::StreamTrait};
use opencomm_core::{
    api::{DeviceList, ErrorCode, InputDevice, OutputDevice},
    traits::{AudioDevices, AudioError},
};
#[cfg(not(target_os = "macos"))]
use std::time::Duration;
use std::{str::FromStr, sync::Arc};
#[cfg(any(test, not(target_os = "macos")))]
use {crate::ring::Fault, std::sync::atomic::Ordering::Relaxed};

#[cfg(not(target_os = "macos"))]
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);

/// Lists the devices of the default cpal host. Keeps no state and opens no stream.
///
/// The number of input channels on macOS is the sum over all CoreAudio streams of a device, which can
/// have any sample format. On macOS an output is an internal speaker only with data source `ispk` or
/// the uid `BuiltInSpeakerDevice`.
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
    crate::macos::is_internal_speaker(uid(&id.to_string()))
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
    /// Our own unit on macOS converts everything to `f32`.
    #[cfg(not(target_os = "macos"))]
    sample_format: SampleFormat,
}

/// All input channels, and the rate at which the device runs right now. Not from cpal, which
/// refuses every device whose samples are not `f32` or `i16`; our own unit converts them all.
#[cfg(target_os = "macos")]
fn probe(device: &cpal::Device) -> Result<Current, cpal::Error> {
    let id = device.id()?.to_string();
    let device = crate::macos::device_from_uid(uid(&id))
        .ok_or_else(|| cpal::Error::new(ErrorKind::DeviceNotAvailable))?;
    let unknown = |what| cpal::Error::with_message(ErrorKind::BackendError, what);
    let rate = crate::macos::nominal_rate(device)
        .ok_or_else(|| unknown("the device does not tell its sample rate"))?;
    let channels = crate::macos::input_channels(device)
        .and_then(|channels| u16::try_from(channels).ok())
        .ok_or_else(|| unknown("the device does not tell its number of inputs"))?;
    Ok(Current {
        format: StreamFormat {
            sample_rate: rate as u32,
            channels,
        },
    })
}

/// All input channels, and the rate at which the device runs right now. ALSA lists possibilities as
/// `supported_input_configs` (often up to 64 channels) and not what the device has.
#[cfg(not(target_os = "macos"))]
fn probe(device: &cpal::Device) -> Result<Current, cpal::Error> {
    let config = device.default_input_config()?;
    Ok(Current {
        format: StreamFormat {
            sample_rate: config.sample_rate(),
            channels: config.channels(),
        },
        sample_format: config.sample_format(),
    })
}

/// The id is "coreaudio:<uid>", and the uid may contain colons.
#[cfg(target_os = "macos")]
fn uid(id: &str) -> &str {
    id.split_once(':').map_or(id, |(_, uid)| uid)
}

/// By the exact id, or else by name: the CoreAudio id of a USB device without a serial number
/// changes with the port. Never another device, and with `name_shared` only by the id.
fn find_input(
    selector: &str,
    name: Option<&str>,
    name_shared: bool,
) -> Result<cpal::Device, OpenError> {
    let host = cpal::default_host();
    let by_id = cpal::DeviceId::from_str(selector)
        .ok()
        .and_then(|id| host.device_by_id(&id));
    if let Some(device) = by_id {
        return Ok(device);
    }
    let (mut devices, inputs) = connected(&host)?;
    let index = choose(&inputs, selector, name, name_shared)?;
    if index >= devices.len() {
        return Err(OpenError::NotFound(name.unwrap_or(selector).into()));
    }
    Ok(devices.swap_remove(index))
}

type IdAndName = (String, String);

/// The inputs that are connected now, with the id and the name of each.
fn connected(host: &cpal::Host) -> Result<(Vec<cpal::Device>, Vec<IdAndName>), OpenError> {
    let named = |device| describe(&device).ok().map(|named| (device, named));
    let inputs = host.input_devices().map_err(open_error)?;
    Ok(inputs
        .filter_map(named)
        .map(|(device, (id, name))| (device, (id.to_string(), name)))
        .unzip())
}

fn device_list(inputs: &[IdAndName]) -> DeviceList {
    DeviceList {
        inputs: inputs
            .iter()
            .map(|(id, name)| InputDevice {
                id: id.clone(),
                name: name.clone(),
                channels: 0,
                sample_rate_hz: 0,
                is_default: false,
            })
            .collect(),
        ..DeviceList::default()
    }
}

/// Applies the one rule for all of the app, [`DeviceList::find_input_device`], to ids and names.
fn choose(
    inputs: &[IdAndName],
    selector: &str,
    name: Option<&str>,
    name_shared: bool,
) -> Result<usize, OpenError> {
    let list = device_list(inputs);
    // Shown to the user, who knows the name and not the id.
    let shown = || name.unwrap_or(selector).to_owned();
    match list.find_input_device(selector, name, name_shared) {
        Ok(found) => inputs
            .iter()
            .position(|(id, _)| *id == found.id)
            .ok_or_else(|| OpenError::NotFound(shown())),
        Err(error) if error.code == ErrorCode::DeviceAmbiguous => {
            Err(OpenError::Ambiguous(shown()))
        }
        Err(_) => Err(OpenError::NotFound(shown())),
    }
}

/// Whether two or more inputs have the name of this device: what it is called now, else what it was
/// called. Without both it was chosen by its name. The same as in `ConfigStore::saw_inputs`.
fn is_shared(inputs: &[IdAndName], selector: &str, name: Option<&str>) -> bool {
    let present = inputs.iter().find(|(id, _)| id == selector);
    let name = present.map(|(_, name)| name.as_str()).or(name);
    device_list(inputs).shares_name(name.unwrap_or(selector))
}

fn open_error(error: cpal::Error) -> OpenError {
    match error.kind() {
        ErrorKind::PermissionDenied => OpenError::PermissionDenied,
        // `EBUSY` of ALSA: a hardware input opens only once.
        ErrorKind::DeviceBusy => OpenError::InUse(error.to_string()),
        _ => OpenError::Failed(error.to_string()),
    }
}

/// The program that holds a device for itself. `owner` is the hog mode of the device: the id of a
/// process, or -1 when the device is free.
#[cfg(any(test, target_os = "macos"))]
fn another_program(owner: Option<i32>, ours: u32) -> Option<u32> {
    let owner = u32::try_from(owner?).ok()?;
    (owner != 0 && owner != ours).then_some(owner)
}

/// CoreAudio gives only a number when a device does not start, so this asks who holds the device.
/// It only reads.
#[cfg(target_os = "macos")]
fn explain(id: &str, error: OpenError) -> OpenError {
    let OpenError::Failed(reason) = error else {
        return error;
    };
    let owner = crate::macos::device_from_uid(uid(id)).and_then(crate::macos::hog_owner);
    match another_program(owner, std::process::id()) {
        Some(process) => OpenError::InUse(format!("process {process} holds the device ({reason})")),
        None => OpenError::Failed(reason),
    }
}

/// The error callback of cpal. It can run on a realtime thread, so it uses only atomics.
#[cfg(any(test, not(target_os = "macos")))]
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
    fn open(
        &mut self,
        selector: &str,
        name: Option<&str>,
        name_shared: bool,
    ) -> Result<OpenStream, OpenError> {
        let device = find_input(selector, name, name_shared)?;
        let (id, name) = describe(&device).map_err(open_error)?;
        // On macOS cpal would record an output-only device through a loopback tap.
        if !device.supports_input() {
            return Err(OpenError::Failed(format!("{name} has no inputs")));
        }
        // Read directly before opening, because the only safe request is the rate at which the
        // device runs now.
        let current = probe(&device).map_err(open_error)?;
        let format = current.format;
        if format.channels == 0 || !Filter::supports(format.sample_rate) {
            return Err(OpenError::Failed(format!(
                "{name} runs with {} channels at {} Hz, which is not supported",
                format.channels, format.sample_rate
            )));
        }
        let (mut sink, reader, stats) = rt_ring(format.channels, format.ring_frames());
        sink.watch_pauses(format.sample_rate);
        let id = id.to_string();
        let guard = start(&device, &id, &current, sink, stats.clone())?;
        Ok(OpenStream {
            format,
            id,
            name,
            started_at: Utc::now(),
            reader,
            stats,
            lossless: false,
            guard,
        })
    }

    fn probe(
        &mut self,
        selector: &str,
        name: Option<&str>,
        name_shared: bool,
    ) -> Option<StreamFormat> {
        let device = find_input(selector, name, name_shared).ok()?;
        probe(&device).ok().map(|current| current.format)
    }

    fn shares_name(&mut self, selector: &str, name: Option<&str>) -> bool {
        match connected(&cpal::default_host()) {
            Ok((_, inputs)) => is_shared(&inputs, selector, name),
            Err(error) => {
                tracing::warn!(%error, "cannot list the inputs");
                false
            }
        }
    }

    fn uses_devices(&self) -> bool {
        true
    }
}

/// Starts the stream. It writes nothing on the device.
#[cfg(target_os = "macos")]
fn start(
    _device: &cpal::Device,
    id: &str,
    current: &Current,
    sink: RtSink,
    stats: Arc<StreamStats>,
) -> Result<Box<dyn Send>, OpenError> {
    let unit = crate::auhal::InputUnit::open(uid(id), current.format, sink, stats)
        .map_err(|error| explain(id, OpenError::Failed(error)))?;
    Ok(Box::new(unit))
}

/// Starts the stream through cpal.
#[cfg(not(target_os = "macos"))]
fn start(
    device: &cpal::Device,
    _id: &str,
    current: &Current,
    sink: RtSink,
    stats: Arc<StreamStats>,
) -> Result<Box<dyn Send>, OpenError> {
    let format = current.format;
    let build = Build {
        device,
        format,
        sink,
    };
    let on_error = move |error: cpal::Error| on_stream_error(&stats, &error);
    let stream = match current.sample_format {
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
                "the sample format {other} is not supported"
            )));
        }
    }
    .map_err(open_error)?;
    stream.play().map_err(open_error)?;
    Ok(Box::new(stream))
}

#[cfg(not(target_os = "macos"))]
struct Build<'a> {
    device: &'a cpal::Device,
    format: StreamFormat,
    sink: RtSink,
}

#[cfg(not(target_os = "macos"))]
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
    _listener: crate::macos::PropertyListener,
}

impl DeviceWatch {
    /// `None` when the system does not report changes, as on Linux.
    #[cfg(target_os = "macos")]
    pub fn new(on_change: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        match crate::macos::PropertyListener::device_list(on_change) {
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
            let opened = DeviceOpener.open(selector, None, false);
            assert!(opened.is_err(), "{selector:?}");
            assert_eq!(DeviceOpener.probe(selector, None, false), None);
        }
        // Not an error of the device, so that it is called "not connected".
        if cfg!(target_os = "linux") {
            let error = DeviceOpener
                .open("alsa:nothing", Some("No such device"), false)
                .err();
            assert_eq!(error, Some(OpenError::NotFound("No such device".into())));
        }
        assert_eq!(
            OpenError::NotFound("Dante Virtual Soundcard".into()).to_string(),
            "Dante Virtual Soundcard is not available"
        );
    }

    #[test]
    fn only_the_system_says_that_another_program_has_the_device() {
        let error = |kind| open_error(cpal::Error::new(kind));
        assert!(matches!(
            error(ErrorKind::DeviceBusy),
            OpenError::InUse(reason) if !reason.is_empty()
        ));
        for kind in [
            ErrorKind::UnsupportedConfig,
            ErrorKind::BackendError,
            ErrorKind::DeviceNotAvailable,
        ] {
            assert!(matches!(error(kind), OpenError::Failed(_)), "{kind:?}");
        }

        assert_eq!(another_program(Some(4711), 42), Some(4711));
        for owner in [None, Some(-1), Some(0), Some(42)] {
            assert_eq!(another_program(owner, 42), None, "{owner:?}");
        }
    }

    #[test]
    fn a_device_with_a_new_id_is_found_by_its_name() {
        let choose = |inputs: &[_], selector: &str, name| choose(inputs, selector, name, false);
        let input = |id: &str, name: &str| (id.to_owned(), name.to_owned());
        let mut inputs = vec![
            input("coreaudio:mic", "Mic"),
            input("coreaudio:usb-2", "Rio"),
        ];
        assert_eq!(choose(&inputs, "coreaudio:mic", Some("Rio")), Ok(0));
        assert_eq!(choose(&inputs, "coreaudio:usb-1", Some("Rio")), Ok(1));
        assert_eq!(choose(&inputs, "Rio", None), Ok(1));
        assert_eq!(
            choose(&inputs, "coreaudio:usb-1", None),
            Err(OpenError::NotFound("coreaudio:usb-1".into()))
        );
        assert_eq!(
            choose(&inputs, "coreaudio:usb-1", Some("DVS")),
            Err(OpenError::NotFound("DVS".into()))
        );
        inputs.push(input("coreaudio:usb-3", "Rio"));
        assert_eq!(
            choose(&inputs, "coreaudio:usb-1", Some("Rio")),
            Err(OpenError::Ambiguous("Rio".into()))
        );
    }

    #[test]
    fn a_shared_name_is_noticed_and_then_only_the_id_counts() {
        let input = |id: &str, name: &str| (id.to_owned(), name.to_owned());
        let both = [input("a", "Rio"), input("mic", "Mic"), input("b", "Rio")];
        let rio = Some("Rio");
        // Present, gone, chosen by its name, and with a name that is out of date.
        for (selector, name) in [("a", rio), ("a", None), ("x", rio), ("Rio", None)] {
            assert!(is_shared(&both, selector, name), "{selector:?} {name:?}");
            assert!(!is_shared(&both[1..], selector, name));
        }
        assert!(is_shared(&both, "a", Some("Old")));
        assert!(!is_shared(&both, "mic", Some("Mic")));
        assert!(!is_shared(&both, "x", None));

        assert_eq!(choose(&both, "b", rio, true), Ok(2));
        let left = &both[1..];
        assert_eq!(choose(left, "a", rio, false), Ok(1));
        assert_eq!(
            choose(left, "a", rio, true),
            Err(OpenError::NotFound("Rio".into()))
        );
    }
}
