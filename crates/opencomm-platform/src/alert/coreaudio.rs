//! Alert tones on macOS through an output unit of our own.
//!
//! It never writes a property of the device: no sample rate, no physical format, no buffer size. All
//! three belong to every app that uses the device, and changing one interrupts the show. The unit
//! takes the current rate of the device and converts if that changes while a tone plays.

use super::{AlertTone, Output, Playing, Renderer, Shared, synthesize};
use coreaudio::audio_unit::{
    AudioUnit, Element, IOType, SampleFormat, Scope, StreamFormat,
    audio_format::LinearPcmFlags,
    render_callback::{Args, data::Raw},
};
use objc2_audio_toolbox::{
    kAudioOutputUnitProperty_CurrentDevice, kAudioUnitProperty_StreamFormat,
};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, kAudioDevicePropertyDataSource, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeBuiltIn,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_audio_types::{AudioBufferList, AudioStreamBasicDescription};
use objc2_core_foundation::CFString;
use std::{
    ffi::c_void,
    ptr::NonNull,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

pub(super) struct DeviceOutput;

struct UnitPlaying {
    shared: Arc<Shared>,
    duration: Duration,
    device: AudioObjectID,
    /// Dropping it stops the callback and closes the device.
    _unit: AudioUnit,
}

impl Playing for UnitPlaying {
    fn duration(&self) -> Duration {
        self.duration
    }
    fn is_finished(&self) -> bool {
        self.shared.finished.load(Relaxed)
    }
    fn has_failed(&self) -> bool {
        self.shared.failed.load(Relaxed) || !is_alive(self.device)
    }
    fn stop(&self) {
        self.shared.stop.store(true, Relaxed);
    }
}

impl Output for DeviceOutput {
    /// The same rule as in the device list of `opencomm-audio`: the headphone jack is built in too.
    fn is_internal_speaker(&self, device_id: &str) -> bool {
        const INTERNAL_SPEAKER: u32 = u32::from_be_bytes(*b"ispk");
        let Some(uid) = device_id.strip_prefix("coreaudio:") else {
            return false;
        };
        let Some(device) = device_from_uid(uid) else {
            return false;
        };
        let transport = property_u32(device, global(kAudioDevicePropertyTransportType));
        let source = AudioObjectPropertyAddress {
            mScope: kAudioObjectPropertyScopeOutput,
            ..global(kAudioDevicePropertyDataSource)
        };
        transport == Some(kAudioDeviceTransportTypeBuiltIn)
            && property_u32(device, source).map_or(uid == "BuiltInSpeakerDevice", |source| {
                source == INTERNAL_SPEAKER
            })
    }

    fn open(&self, device_id: &str, tone: &AlertTone) -> Result<Box<dyn Playing>, String> {
        let uid = device_id
            .strip_prefix("coreaudio:")
            .ok_or("invalid device id")?;
        let device = device_from_uid(uid).ok_or("the device is gone")?;
        match open_unit(device, tone) {
            Ok(playing) => Ok(Box::new(playing)),
            Err(error) => Err(error.to_string()),
        }
    }
}

fn open_unit(device: AudioObjectID, tone: &AlertTone) -> Result<UnitPlaying, coreaudio::Error> {
    // Not IOType::DefaultOutput, which follows the system default output.
    let mut unit = AudioUnit::new_uninitialized(IOType::HalOutput)?;
    // This and the format below are properties of the unit, not of the device.
    unit.set_property(
        kAudioOutputUnitProperty_CurrentDevice,
        Scope::Global,
        Element::Output,
        Some(&device),
    )?;
    let hardware: AudioStreamBasicDescription = unit.get_property(
        kAudioUnitProperty_StreamFormat,
        Scope::Output,
        Element::Output,
    )?;
    let rate = hardware.mSampleRate;
    let channels = hardware.mChannelsPerFrame;
    // Also refuses NaN. The limit bounds the memory for the tone.
    if !(1_000.0..=1_000_000.0).contains(&rate) || channels == 0 {
        return Err(coreaudio::Error::UnsupportedStreamFormat);
    }
    unit.set_stream_format(
        StreamFormat {
            sample_rate: rate,
            sample_format: SampleFormat::F32,
            flags: LinearPcmFlags::IS_FLOAT | LinearPcmFlags::IS_PACKED,
            channels,
        },
        Scope::Input,
        Element::Output,
    )?;

    let whole_rate = rate.round() as u32;
    let samples = synthesize(tone.level, whole_rate, tone.volume);
    let duration = Duration::from_secs_f64(samples.len() as f64 / rate);
    let shared = Arc::new(Shared::default());
    let channels = u16::try_from(channels).unwrap_or(u16::MAX);
    let mut renderer = Renderer::new(samples, whole_rate, channels, shared.clone());
    // Raw, because the typed buffers of coreaudio-rs panic in the audio callback when the size is
    // not the expected one.
    unit.set_render_callback(move |args: Args<Raw>| {
        // SAFETY: the list is null or valid during the callback, and nobody else uses it then.
        let data = unsafe { samples_of(args.data.data) }.ok_or(())?;
        renderer.fill(data, |sample| sample);
        Ok(())
    })?;
    unit.initialize()?;
    unit.start()?;
    Ok(UnitPlaying {
        shared,
        duration,
        device,
        _unit: unit,
    })
}

/// The one buffer of an interleaved format.
///
/// # Safety
/// `list` is null or points to a valid list of f32 buffers that nobody else uses during `'a`.
unsafe fn samples_of<'a>(list: *mut AudioBufferList) -> Option<&'a mut [f32]> {
    // SAFETY: see above. `mBuffers` has at least one entry when the count is not 0.
    let buffer = unsafe {
        let list = list.as_ref()?;
        if list.mNumberBuffers == 0 {
            return None;
        }
        list.mBuffers.first()?
    };
    let data = NonNull::new(buffer.mData.cast::<f32>())?;
    let length = buffer.mDataByteSize as usize / size_of::<f32>();
    // SAFETY: CoreAudio aligns its buffers to 16 bytes, and `length` stays inside this one.
    Some(unsafe { std::slice::from_raw_parts_mut(data.as_ptr(), length) })
}

// ---------- reading properties ----------

fn global(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn device_from_uid(uid: &str) -> Option<AudioObjectID> {
    let uid = CFString::from_str(uid);
    let uid_ptr: *const CFString = &*uid;
    let mut device: AudioObjectID = 0;
    let mut size = size_of::<AudioObjectID>() as u32;
    // SAFETY: the qualifier points to a live CFStringRef, and the output buffer matches `size`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&global(kAudioHardwarePropertyTranslateUIDToDevice)),
            size_of::<*const CFString>() as u32,
            (&raw const uid_ptr).cast::<c_void>(),
            NonNull::from(&mut size),
            NonNull::from(&mut device).cast(),
        )
    };
    (status == 0 && device != 0).then_some(device)
}

/// False also for a device that no longer exists.
fn is_alive(device: AudioObjectID) -> bool {
    property_u32(device, global(kAudioDevicePropertyDeviceIsAlive)).is_some_and(|alive| alive != 0)
}

/// Every property read through this helper is a 32 bit integer.
fn property_u32(device: AudioObjectID, address: AudioObjectPropertyAddress) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: valid pointers, and the output buffer matches `size`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0).then_some(value)
}

/// Runs on a Mac only, in CI.
#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_audio::{
        AudioObjectGetPropertyDataSize, kAudioDevicePropertyBufferFrameSize,
        kAudioDevicePropertyDeviceUID, kAudioDevicePropertyNominalSampleRate,
        kAudioDevicePropertyStreams, kAudioHardwarePropertyDefaultOutputDevice,
        kAudioStreamPropertyPhysicalFormat, kAudioStreamPropertyVirtualFormat,
    };
    use objc2_core_foundation::CFRetained;
    use opencomm_core::events::AlertLevel;
    use std::time::Instant;

    /// All values of a property. `T` must be the type that CoreAudio documents for it.
    unsafe fn read<T: Copy>(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Vec<T> {
        let address = NonNull::from(&address);
        let mut size = 0;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                object,
                address,
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
            )
        };
        assert_eq!(status, 0, "size of a property");
        let mut values = Vec::<T>::with_capacity(size as usize / size_of::<T>());
        if values.capacity() == 0 {
            return values;
        }
        size = (values.capacity() * size_of::<T>()) as u32;
        let data = NonNull::new(values.as_mut_ptr()).unwrap();
        unsafe {
            let status = AudioObjectGetPropertyData(
                object,
                address,
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                data.cast(),
            );
            assert_eq!(status, 0, "value of a property");
            values.set_len(size as usize / size_of::<T>());
        }
        values
    }

    /// What every app shares: rate, buffer size, and the formats of each output stream.
    #[derive(Debug, PartialEq)]
    struct Settings {
        rate: Vec<f64>,
        buffer: Vec<u32>,
        formats: Vec<AudioStreamBasicDescription>,
    }

    fn settings(device: AudioObjectID) -> Settings {
        // SAFETY: the types are those of the CoreAudio documentation.
        unsafe {
            let streams = read::<AudioObjectID>(
                device,
                AudioObjectPropertyAddress {
                    mScope: kAudioObjectPropertyScopeOutput,
                    ..global(kAudioDevicePropertyStreams)
                },
            );
            Settings {
                rate: read(device, global(kAudioDevicePropertyNominalSampleRate)),
                buffer: read(device, global(kAudioDevicePropertyBufferFrameSize)),
                formats: streams
                    .iter()
                    .flat_map(|stream| {
                        let mut formats = read(*stream, global(kAudioStreamPropertyPhysicalFormat));
                        formats.extend(read::<AudioStreamBasicDescription>(
                            *stream,
                            global(kAudioStreamPropertyVirtualFormat),
                        ));
                        formats
                    })
                    .collect(),
            }
        }
    }

    /// Plays silence on the default output, or on the device id in `OPENCOMM_TEST_ALERT_DEVICE`.
    #[test]
    fn a_tone_changes_no_setting_of_the_device() {
        let id = std::env::var("OPENCOMM_TEST_ALERT_DEVICE").unwrap_or_else(|_| {
            // SAFETY: the types are those of the CoreAudio documentation. The caller owns the UID.
            unsafe {
                let system = kAudioObjectSystemObject as AudioObjectID;
                let default = read::<AudioObjectID>(
                    system,
                    global(kAudioHardwarePropertyDefaultOutputDevice),
                );
                let Some(device) = default.first().filter(|device| **device != 0) else {
                    return String::new();
                };
                let uid = read::<*mut CFString>(*device, global(kAudioDevicePropertyDeviceUID));
                let uid = CFRetained::from_raw(NonNull::new(uid[0]).unwrap());
                format!("coreaudio:{uid}")
            }
        });
        if id.is_empty() {
            println!("skipped: this Mac has no output device");
            return;
        }
        let device = device_from_uid(id.strip_prefix("coreaudio:").unwrap()).unwrap();
        let before = settings(device);
        println!("{id}: {before:?}");

        let tone = AlertTone {
            level: AlertLevel::Keyword,
            device: id,
            volume: 0.0,
        };
        let playing = DeviceOutput.open(&tone.device, &tone).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !playing.is_finished() {
            assert!(!playing.has_failed(), "the device stopped");
            assert!(Instant::now() < end, "the device does not play");
            assert_eq!(settings(device), before);
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(playing);
        // A change of the format would arrive with a delay.
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(settings(device), before);
    }

    #[test]
    fn a_missing_device_and_a_foreign_id_are_errors() {
        let tone = |device: &str| AlertTone {
            level: AlertLevel::Normal,
            device: device.into(),
            volume: 0.0,
        };
        for id in ["coreaudio:no-such-device", "alsa:default", ""] {
            assert!(DeviceOutput.open(id, &tone(id)).is_err(), "{id}");
        }
    }
}
