//! Records from a CoreAudio device without changing it.
//!
//! cpal sets the physical format of a device when it opens an input, for every app that uses the
//! device. This is an output unit of the audio HAL with only its input side switched on. Every
//! property that is written here belongs to the unit, which is ours alone, and none to the device:
//! the crate never calls `AudioObjectSetPropertyData`. The unit converts samples to `f32` but no
//! sample rates, so it has to be opened again when the rate of the device changes.

use crate::{
    macos::{self, PropertyListener},
    ring::{Fault, RtSink, StreamStats, os_status},
    stream::StreamFormat,
};
use objc2_audio_toolbox::{
    AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitGetProperty, AudioUnitInitialize, AudioUnitPropertyID,
    AudioUnitRender, AudioUnitRenderActionFlags, AudioUnitScope, AudioUnitSetProperty,
    AudioUnitUninitialize, kAudioOutputUnitProperty_CurrentDevice,
    kAudioOutputUnitProperty_EnableIO, kAudioOutputUnitProperty_SetInputCallback,
    kAudioUnitManufacturer_Apple, kAudioUnitProperty_MaximumFramesPerSlice,
    kAudioUnitProperty_StreamFormat, kAudioUnitScope_Global, kAudioUnitScope_Input,
    kAudioUnitScope_Output, kAudioUnitSubType_HALOutput, kAudioUnitType_Output,
};
use objc2_core_audio::{
    AudioObjectID, AudioObjectPropertyScope, AudioObjectPropertySelector,
    kAudioDeviceProcessorOverload, kAudioDevicePropertyBufferFrameSize,
    kAudioDevicePropertyDeviceIsAlive, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyStreamConfiguration, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};
use std::{
    ffi::c_void,
    ptr::{self, NonNull},
    sync::{
        Arc,
        atomic::Ordering::{Relaxed, Release},
    },
};

/// Elements of the unit.
const OUTPUT: u32 = 0;
const INPUT: u32 = 1;
/// The callback cannot allocate, and another app may ask the device for larger buffers at any time.
const LEAST_BUFFER_FRAMES: u32 = 8192;

/// Belongs to the device callback while the unit runs.
struct Context {
    unit: AudioUnit,
    sink: RtSink,
    stats: Arc<StreamStats>,
    buffer: Vec<f32>,
    channels: u32,
}

/// An open input. Dropping it stops the audio.
pub struct InputUnit {
    unit: AudioUnit,
    context: *mut Context,
    listeners: Vec<PropertyListener>,
}

// SAFETY: CoreAudio allows calls about a unit from any thread, and this type makes them only in
// `open` and `drop`, one after the other. `Context` holds only types that are `Send`, apart from the
// unit.
unsafe impl Send for InputUnit {}

/// Runs on the realtime thread of the device: no allocation, lock, log or system call.
unsafe extern "C-unwind" fn on_input(
    context: NonNull<c_void>,
    flags: NonNull<AudioUnitRenderActionFlags>,
    time: NonNull<AudioTimeStamp>,
    element: u32,
    frames: u32,
    _data: *mut AudioBufferList,
) -> i32 {
    // SAFETY: the pointer registered in `open`. The unit makes one call at a time, and the context
    // is freed only after the unit is gone.
    let context = unsafe { context.cast::<Context>().as_mut() };
    let samples = frames as usize * context.channels as usize;
    let Some(buffer) = context.buffer.get_mut(..samples) else {
        // Opening again makes a larger buffer.
        context.sink.missed(frames);
        context.stats.set_fault(Fault::Invalidated);
        return 0;
    };
    let mut list = AudioBufferList {
        mNumberBuffers: 1,
        mBuffers: [AudioBuffer {
            mNumberChannels: context.channels,
            mDataByteSize: size_of_val(buffer) as u32,
            mData: buffer.as_mut_ptr().cast(),
        }],
    };
    // SAFETY: the arguments come from the unit, and the list describes `buffer`, which has room for
    // `frames` frames in the format set in `open`.
    let status = unsafe {
        AudioUnitRender(
            context.unit,
            flags.as_ptr(),
            time,
            element,
            frames,
            NonNull::from(&mut list),
        )
    };
    if status == 0 {
        context.sink.push(buffer, |sample| sample);
    } else {
        // No callback is counted, so the supervisor opens the device again when this goes on.
        context.sink.missed(frames);
        context.stats.render_error.store(status, Relaxed);
    }
    status
}

impl InputUnit {
    /// Starts to record all channels of the device with this uid. The error names the step.
    pub fn open(
        uid: &str,
        format: StreamFormat,
        sink: RtSink,
        stats: Arc<StreamStats>,
    ) -> Result<Self, String> {
        let device = macos::device_from_uid(uid).ok_or("the device is gone")?;
        let unit = new_unit()?;
        let buffer_frames = macos::property_u32(
            device,
            kAudioDevicePropertyBufferFrameSize,
            kAudioObjectPropertyScopeGlobal,
        )
        .unwrap_or_default()
        .saturating_mul(2)
        .max(LEAST_BUFFER_FRAMES);
        let channels = u32::from(format.channels);
        let context = Box::into_raw(Box::new(Context {
            unit,
            sink,
            stats: stats.clone(),
            buffer: vec![0.0; buffer_frames as usize * channels as usize],
            channels,
        }));
        // From here on, `drop` cleans up after an error.
        let mut input = Self {
            unit,
            context,
            listeners: vec![],
        };
        input.set_up(device, format, buffer_frames)?;
        input.watch(device, format, &stats)?;
        // SAFETY: the unit is complete and initialized.
        check("start", unsafe { AudioOutputUnitStart(unit) })?;
        Ok(input)
    }

    fn set_up(
        &self,
        device: AudioObjectID,
        format: StreamFormat,
        buffer_frames: u32,
    ) -> Result<(), String> {
        const ON: u32 = 1;
        const OFF: u32 = 0;
        // The order matters: the unit accepts a device without outputs only after its output side
        // is off.
        let enable = kAudioOutputUnitProperty_EnableIO;
        self.set("enable input", enable, kAudioUnitScope_Input, INPUT, &ON)?;
        self.set(
            "disable output",
            enable,
            kAudioUnitScope_Output,
            OUTPUT,
            &OFF,
        )?;
        self.set(
            "choose the device",
            kAudioOutputUnitProperty_CurrentDevice,
            kAudioUnitScope_Global,
            OUTPUT,
            &device,
        )?;

        // What the device sends. The rate has to be repeated exactly, also when it is not a whole
        // number, such as 47952.05 Hz.
        let rate = self.device_format()?.mSampleRate;
        if rate as u32 != format.sample_rate {
            return Err(format!("its sample rate is changing to {rate} Hz"));
        }
        let frame_bytes = u32::from(format.channels) * size_of::<f32>() as u32;
        let wanted = AudioStreamBasicDescription {
            mSampleRate: rate,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: frame_bytes,
            mFramesPerPacket: 1,
            mBytesPerFrame: frame_bytes,
            mChannelsPerFrame: format.channels.into(),
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        // The side of the unit that points to us, not the side of the device.
        self.set(
            "set the sample format",
            kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output,
            INPUT,
            &wanted,
        )?;
        self.set(
            "set the callback",
            kAudioOutputUnitProperty_SetInputCallback,
            kAudioUnitScope_Global,
            OUTPUT,
            &AURenderCallbackStruct {
                inputProc: Some(on_input),
                inputProcRefCon: self.context.cast(),
            },
        )?;
        // The unit refuses to render more frames than this at once, and its own limit can be smaller
        // than the buffer of the device. It is a property of the unit; the device does not see it.
        let limit = self.set(
            "raise the buffer limit",
            kAudioUnitProperty_MaximumFramesPerSlice,
            kAudioUnitScope_Global,
            OUTPUT,
            &buffer_frames,
        );
        if let Err(error) = limit {
            // Most devices work without it.
            tracing::warn!("{error}");
        }
        // SAFETY: a valid unit.
        check("initialize", unsafe { AudioUnitInitialize(self.unit) })
    }

    /// Listens before the start, so that no change is missed.
    fn watch(
        &mut self,
        device: AudioObjectID,
        format: StreamFormat,
        stats: &Arc<StreamStats>,
    ) -> Result<(), String> {
        let rate = macos::nominal_rate(device).ok_or("the device does not tell its sample rate")?;
        let global = kAudioObjectPropertyScopeGlobal;

        let on_alive = stats.clone();
        self.listen(
            device,
            kAudioDevicePropertyDeviceIsAlive,
            global,
            move || {
                let alive = macos::property_u32(device, kAudioDevicePropertyDeviceIsAlive, global);
                if alive != Some(1) {
                    on_alive.set_fault(Fault::Disconnected);
                }
            },
        )?;
        let on_rate = stats.clone();
        self.listen(
            device,
            kAudioDevicePropertyNominalSampleRate,
            global,
            move || {
                if macos::nominal_rate(device).is_some_and(|now| now != rate) {
                    on_rate.set_fault(Fault::Invalidated);
                }
            },
        )?;
        // Comes on the realtime thread.
        let on_overload = stats.clone();
        self.listen(device, kAudioDeviceProcessorOverload, global, move || {
            on_overload.xruns.fetch_add(1, Relaxed);
        })?;
        // Without a new device in the list, for example when somebody edits an aggregate device.
        let on_channels = stats.clone();
        self.listen(
            device,
            kAudioDevicePropertyStreamConfiguration,
            kAudioObjectPropertyScopeInput,
            move || on_channels.check_format.store(true, Release),
        )?;
        // Changed after somebody read it, and before the listener was there.
        if self.device_format()?.mSampleRate as u32 != rate as u32 {
            return Err("its sample rate is changing".into());
        }
        if macos::input_channels(device) != Some(u32::from(format.channels)) {
            return Err("its number of inputs is changing".into());
        }
        Ok(())
    }

    fn listen(
        &mut self,
        device: AudioObjectID,
        selector: AudioObjectPropertySelector,
        scope: AudioObjectPropertyScope,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> Result<(), String> {
        let listener = PropertyListener::new(device, selector, scope, callback)
            .map_err(|status| failure("watch the device", status))?;
        self.listeners.push(listener);
        Ok(())
    }

    /// The format at the device side of the unit.
    fn device_format(&self) -> Result<AudioStreamBasicDescription, String> {
        let mut format = NO_FORMAT;
        let mut size = size_of_val(&format) as u32;
        // SAFETY: the property is an AudioStreamBasicDescription, and `size` is its size.
        let status = unsafe {
            AudioUnitGetProperty(
                self.unit,
                kAudioUnitProperty_StreamFormat,
                kAudioUnitScope_Input,
                INPUT,
                NonNull::from(&mut format).cast(),
                NonNull::from(&mut size),
            )
        };
        check("read the format", status).map(|()| format)
    }

    /// Sets a property of the unit. `T` must be the type of the property.
    fn set<T>(
        &self,
        step: &str,
        property: AudioUnitPropertyID,
        scope: AudioUnitScope,
        element: u32,
        value: &T,
    ) -> Result<(), String> {
        // SAFETY: a valid unit, and a pointer to a value of the given size.
        let status = unsafe {
            AudioUnitSetProperty(
                self.unit,
                property,
                scope,
                element,
                ptr::from_ref(value).cast(),
                size_of::<T>() as u32,
            )
        };
        check(step, status)
    }
}

impl Drop for InputUnit {
    fn drop(&mut self) {
        self.listeners.clear();
        // SAFETY: a valid unit, used for the last time. Errors are normal when the device is gone.
        let status = unsafe {
            AudioOutputUnitStop(self.unit);
            AudioUnitUninitialize(self.unit);
            AudioComponentInstanceDispose(self.unit)
        };
        if status == 0 {
            // SAFETY: made by `Box::into_raw` in `open`, and the unit that used it is gone.
            drop(unsafe { Box::from_raw(self.context) });
        } else {
            // The callback may still come, so its memory has to stay.
            tracing::warn!(status, "the audio input could not be closed cleanly");
        }
    }
}

pub(crate) const NO_FORMAT: AudioStreamBasicDescription = AudioStreamBasicDescription {
    mSampleRate: 0.0,
    mFormatID: 0,
    mFormatFlags: 0,
    mBytesPerPacket: 0,
    mFramesPerPacket: 0,
    mBytesPerFrame: 0,
    mChannelsPerFrame: 0,
    mBitsPerChannel: 0,
    mReserved: 0,
};

fn new_unit() -> Result<AudioUnit, String> {
    let description = AudioComponentDescription {
        componentType: kAudioUnitType_Output,
        componentSubType: kAudioUnitSubType_HALOutput,
        componentManufacturer: kAudioUnitManufacturer_Apple,
        componentFlags: 0,
        componentFlagsMask: 0,
    };
    // SAFETY: null starts the search at the beginning, and the description is valid.
    let component = unsafe { AudioComponentFindNext(ptr::null_mut(), NonNull::from(&description)) };
    if component.is_null() {
        return Err("macOS has no audio input unit".into());
    }
    let mut unit: AudioUnit = ptr::null_mut();
    // SAFETY: a valid component and a valid place for the result.
    check("create the audio unit", unsafe {
        AudioComponentInstanceNew(component, NonNull::from(&mut unit))
    })?;
    Ok(unit)
}

fn check(step: &str, status: i32) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(failure(step, status))
    }
}

fn failure(step: &str, status: i32) -> String {
    format!("cannot {step}: {}", os_status(status))
}

/// Decision D13: opening an input must not change the device for the other apps of the show.
/// Unproven until this ran on a Mac with real devices; the runner of the CI has virtual ones only.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CpalDevices, devices::DeviceOpener, ring::rt_ring, stream::Opener};
    use cpal::traits::{DeviceTrait, HostTrait};
    use objc2_core_audio::{
        AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectHasProperty,
        AudioObjectPropertyAddress, AudioObjectPropertyScope, kAudioDevicePropertyStreams,
        kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeInput,
        kAudioObjectPropertyScopeOutput, kAudioStreamPropertyPhysicalFormat,
        kAudioStreamPropertyVirtualFormat,
    };
    use opencomm_core::traits::AudioDevices;
    use std::{
        fmt,
        io::Write,
        sync::{Mutex, PoisonError, atomic::AtomicU64},
        thread,
        time::{Duration, Instant},
    };

    /// One test at a time, because each looks at what the device does while it is open.
    static DEVICES: Mutex<()> = Mutex::new(());

    /// Past the output capture of the test harness, so that the CI log is evidence.
    macro_rules! log {
        ($($text:tt)*) => {
            let _ = writeln!(std::io::stderr(), "[read-only input] {}", format_args!($($text)*));
        };
    }

    /// Everything that opening a stream could change for other apps.
    #[derive(Clone, Debug, PartialEq)]
    struct State {
        rate: Option<f64>,
        buffer_frames: Option<u32>,
        /// Stream, physical format, virtual format; inputs and outputs.
        streams: Vec<(
            u32,
            AudioStreamBasicDescription,
            AudioStreamBasicDescription,
        )>,
    }

    impl fmt::Display for State {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{:?} Hz, buffer {:?}", self.rate, self.buffer_frames)?;
            for (id, physical, virtual_) in &self.streams {
                write!(f, "; stream {id}")?;
                for (kind, x) in [("physical", physical), ("virtual", virtual_)] {
                    write!(
                        f,
                        " {kind} {} Hz {} ch {} bit flags {:#x}",
                        x.mSampleRate, x.mChannelsPerFrame, x.mBitsPerChannel, x.mFormatFlags
                    )?;
                }
            }
            Ok(())
        }
    }

    /// The streams of both directions. A driver need not answer for the wildcard scope.
    fn streams(device: AudioObjectID) -> Vec<u32> {
        let inputs = streams_in(device, kAudioObjectPropertyScopeInput);
        assert!(
            !inputs.is_empty(),
            "an input without a stream proves nothing"
        );
        let outputs = streams_in(device, kAudioObjectPropertyScopeOutput);
        [inputs, outputs].concat()
    }

    fn streams_in(device: AudioObjectID, scope: AudioObjectPropertyScope) -> Vec<u32> {
        let address = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyStreams,
            mScope: scope,
            mElement: kAudioObjectPropertyElementMain,
        };
        // SAFETY: a valid pointer.
        if !unsafe { AudioObjectHasProperty(device, NonNull::from(&address)) } {
            return Vec::new();
        }
        let mut size = 0u32;
        // SAFETY: valid pointers; the property is a list of 32 bit ids.
        unsafe {
            let status = AudioObjectGetPropertyDataSize(
                device,
                NonNull::from(&address),
                0,
                ptr::null(),
                NonNull::from(&mut size),
            );
            assert_eq!(status, 0, "size of the stream list");
            let mut ids = vec![0u32; size as usize / size_of::<u32>()];
            if let Some(first) = NonNull::new(ids.as_mut_ptr()) {
                let status = AudioObjectGetPropertyData(
                    device,
                    NonNull::from(&address),
                    0,
                    ptr::null(),
                    NonNull::from(&mut size),
                    first.cast(),
                );
                assert_eq!(status, 0, "stream list");
            }
            ids
        }
    }

    fn format_of(
        stream: u32,
        selector: AudioObjectPropertySelector,
    ) -> AudioStreamBasicDescription {
        // SAFETY: both properties read here are an AudioStreamBasicDescription.
        unsafe { macos::property(stream, selector, kAudioObjectPropertyScopeGlobal, NO_FORMAT) }
            .expect("the format of a stream")
    }

    fn state(device: AudioObjectID) -> State {
        State {
            rate: macos::nominal_rate(device),
            buffer_frames: macos::property_u32(
                device,
                kAudioDevicePropertyBufferFrameSize,
                kAudioObjectPropertyScopeGlobal,
            ),
            streams: streams(device)
                .into_iter()
                .map(|id| {
                    (
                        id,
                        format_of(id, kAudioStreamPropertyPhysicalFormat),
                        format_of(id, kAudioStreamPropertyVirtualFormat),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn opening_an_input_changes_nothing_on_the_device() {
        let _alone = DEVICES.lock().unwrap_or_else(PoisonError::into_inner);
        let inputs = CpalDevices.list().expect("the device list").inputs;
        if inputs.is_empty() {
            log!("SKIPPED: this computer has no audio input, so nothing is proven");
            return;
        }
        let mut proven = 0;
        for input in &inputs {
            log!("device {:?} ({})", input.name, input.id);
            let uid = input.id.split_once(':').expect("a CoreAudio id").1;
            let device = macos::device_from_uid(uid).expect("a listed device");
            let before = state(device);
            log!("  before: {before}");
            // Also a change that is taken back at once counts.
            let changes = Arc::new(AtomicU64::new(0));
            let mut watched = vec![(device, kAudioDevicePropertyNominalSampleRate)];
            for (id, ..) in &before.streams {
                watched.push((*id, kAudioStreamPropertyPhysicalFormat));
            }
            let _listeners: Vec<_> = watched
                .into_iter()
                .map(|(object, selector)| {
                    let changes = changes.clone();
                    PropertyListener::new(
                        object,
                        selector,
                        kAudioObjectPropertyScopeGlobal,
                        move || {
                            changes.fetch_add(1, Relaxed);
                        },
                    )
                    .expect("a listener")
                })
                .collect();

            let stream = match DeviceOpener.open(&input.id, None, false) {
                Ok(stream) => stream,
                Err(error) => {
                    log!("  not opened: {error}");
                    assert_eq!(state(device), before, "{}", input.name);
                    continue;
                }
            };
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(10)
                && stream.stats.callbacks.load(Relaxed) < 50
            {
                thread::sleep(Duration::from_millis(20));
            }
            let callbacks = stream.stats.callbacks.load(Relaxed);
            let during = state(device);
            let elapsed = start.elapsed();
            let fault = stream.stats.fault();
            drop(stream);
            thread::sleep(Duration::from_millis(300));
            let after = state(device);
            let changes = changes.load(Relaxed);
            log!("  during: {during}");
            log!("  after:  {after}");
            log!("  {callbacks} callbacks in {elapsed:?}, {changes} change notifications");
            // The device's own buffer size can follow the apps that use it, but a write to it
            // would stay after the close.
            assert_eq!(during.rate, before.rate, "{}", input.name);
            assert_eq!(during.streams, before.streams, "{}", input.name);
            assert_eq!(after, before, "{}", input.name);
            assert_eq!(changes, 0, "{}", input.name);
            assert_eq!(fault, None, "{}", input.name);
            assert!(callbacks > 0, "no audio from {}", input.name);
            proven += 1;
        }
        log!("{proven} of {} inputs opened and unchanged", inputs.len());
        assert!(proven > 0, "no input could be opened");
    }

    /// Our own getters against cpal, which gives up on devices with other sample formats, and the
    /// buffer limit of the unit.
    #[test]
    fn every_input_is_listed_with_all_channels_and_a_large_buffer_limit() {
        let _alone = DEVICES.lock().unwrap_or_else(PoisonError::into_inner);
        let listed = CpalDevices.list().expect("the device list").inputs;
        for device in cpal::default_host().input_devices().expect("the inputs") {
            let id = device.id().expect("an id").to_string();
            let channels = device
                .supported_input_configs()
                .expect("the configurations")
                .map(|range| range.channels())
                .max();
            let input = listed.iter().find(|input| input.id == id);
            assert_eq!(input.map(|input| input.channels), channels, "{id}");
        }
        if listed.is_empty() {
            log!("SKIPPED: this computer has no audio input, so no buffer limit is proven");
            return;
        }
        let mut proven = 0;
        for input in &listed {
            let format = StreamFormat {
                sample_rate: input.sample_rate_hz,
                channels: input.channels,
            };
            let uid = input.id.split_once(':').expect("a CoreAudio id").1;
            // Shows whether the system answers.
            let owner = macos::device_from_uid(uid).and_then(macos::hog_owner);
            log!("{:?}: hog mode {owner:?} (-1 is free)", input.name);
            let (sink, _reader, stats) = rt_ring(format.channels, format.ring_frames());
            let unit = match InputUnit::open(uid, format, sink, stats) {
                Ok(unit) => unit,
                Err(error) => {
                    log!("{:?} not opened: {error}", input.name);
                    continue;
                }
            };
            let mut frames = 0u32;
            let mut size = size_of_val(&frames) as u32;
            // SAFETY: the property is a 32 bit integer, and `size` is its size.
            let status = unsafe {
                AudioUnitGetProperty(
                    unit.unit,
                    kAudioUnitProperty_MaximumFramesPerSlice,
                    kAudioUnitScope_Global,
                    OUTPUT,
                    NonNull::from(&mut frames).cast(),
                    NonNull::from(&mut size),
                )
            };
            log!(
                "{:?}: {} channels, buffer limit of the unit {frames} frames",
                input.name,
                input.channels
            );
            assert_eq!(status, 0);
            assert!(frames >= LEAST_BUFFER_FRAMES, "{frames}");
            proven += 1;
        }
        log!(
            "{proven} of {} inputs with a proven buffer limit",
            listed.len()
        );
        assert!(proven > 0, "no input could be opened");
    }
}
