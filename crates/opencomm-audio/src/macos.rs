//! CoreAudio calls that cpal does not offer. Read-only: nothing here writes a device property.

use objc2_core_audio::{
    AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize,
    AudioObjectID, AudioObjectPropertyAddress, AudioObjectPropertyScope,
    AudioObjectPropertySelector, AudioObjectRemovePropertyListener, kAudioDevicePropertyDataSource,
    kAudioDevicePropertyHogMode, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyStreamConfiguration, kAudioDevicePropertyTransportType,
    kAudioDeviceTransportTypeBuiltIn, kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList};
use objc2_core_foundation::CFString;
use std::{ffi::c_void, mem::offset_of, ptr::NonNull};

type Callback = Box<dyn Fn() + Send + Sync>;

/// Calls a function on a CoreAudio thread when a property changes.
pub struct PropertyListener {
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    context: *mut Callback,
}

// SAFETY: `context` is only used through a shared reference to a `Fn + Send + Sync`.
unsafe impl Send for PropertyListener {}
// SAFETY: as above; the listener has no methods that take `&self`.
unsafe impl Sync for PropertyListener {}

unsafe extern "C-unwind" fn on_change(
    _object: AudioObjectID,
    _count: u32,
    _addresses: NonNull<AudioObjectPropertyAddress>,
    context: *mut c_void,
) -> i32 {
    // SAFETY: `context` is the pointer registered in `new`, which is never freed after a
    // successful registration.
    let callback = unsafe { &*context.cast::<Callback>() };
    callback();
    0
}

impl PropertyListener {
    /// `Err` holds the CoreAudio status.
    pub fn new(
        object: AudioObjectID,
        selector: AudioObjectPropertySelector,
        scope: AudioObjectPropertyScope,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, i32> {
        let address = AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: scope,
            mElement: kAudioObjectPropertyElementMain,
        };
        let context = Box::into_raw(Box::new(Box::new(callback) as Callback));
        // SAFETY: the address is valid, the function has the right signature, and `context` lives
        // longer than the registration.
        let status = unsafe {
            AudioObjectAddPropertyListener(
                object,
                NonNull::from(&address),
                Some(on_change),
                context.cast(),
            )
        };
        if status != 0 {
            // SAFETY: the registration failed, so nobody else has the pointer.
            drop(unsafe { Box::from_raw(context) });
            return Err(status);
        }
        Ok(Self {
            object,
            address,
            context,
        })
    }

    /// A device appeared or disappeared.
    pub fn device_list(callback: impl Fn() + Send + Sync + 'static) -> Result<Self, i32> {
        Self::new(
            kAudioObjectSystemObject as AudioObjectID,
            kAudioHardwarePropertyDevices,
            kAudioObjectPropertyScopeGlobal,
            callback,
        )
    }
}

impl Drop for PropertyListener {
    fn drop(&mut self) {
        // SAFETY: the same arguments as in `new`.
        unsafe {
            AudioObjectRemovePropertyListener(
                self.object,
                NonNull::from(&self.address),
                Some(on_change),
                self.context.cast(),
            );
        }
        // `context` is leaked on purpose: another thread may still be inside the callback.
    }
}

/// True only for the speakers inside the Mac. The headphone jack also has the built-in transport,
/// and it is a common way to feed a PA.
pub fn is_internal_speaker(uid: &str) -> bool {
    const INTERNAL_SPEAKER: u32 = u32::from_be_bytes(*b"ispk");

    let Some(device) = device_from_uid(uid) else {
        return false;
    };
    let transport = property_u32(
        device,
        kAudioDevicePropertyTransportType,
        kAudioObjectPropertyScopeGlobal,
    );
    let source = property_u32(
        device,
        kAudioDevicePropertyDataSource,
        kAudioObjectPropertyScopeOutput,
    );
    transport == Some(kAudioDeviceTransportTypeBuiltIn)
        && source.map_or(uid == "BuiltInSpeakerDevice", |s| s == INTERNAL_SPEAKER)
}

pub fn device_from_uid(uid: &str) -> Option<AudioObjectID> {
    let uid = CFString::from_str(uid);
    let uid_ptr: *const CFString = &*uid;
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut device: AudioObjectID = 0;
    let mut size = size_of::<AudioObjectID>() as u32;
    // SAFETY: the qualifier points to a live CFStringRef, and the output buffer matches `size`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&address),
            size_of::<*const CFString>() as u32,
            (&raw const uid_ptr).cast::<c_void>(),
            NonNull::from(&mut size),
            NonNull::from(&mut device).cast(),
        )
    };
    (status == 0 && device != 0).then_some(device)
}

pub fn property_u32(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Option<u32> {
    // SAFETY: every property read through this helper is a 32 bit integer.
    unsafe { property(object, selector, scope, 0u32) }
}

/// The current sample rate of a device.
pub fn nominal_rate(device: AudioObjectID) -> Option<f64> {
    // SAFETY: the property is a 64 bit float.
    unsafe {
        property(
            device,
            kAudioDevicePropertyNominalSampleRate,
            kAudioObjectPropertyScopeGlobal,
            0f64,
        )
    }
}

/// The process that holds a device for itself, -1 when it is free. Only read: a write would take the
/// device away from the show.
pub fn hog_owner(device: AudioObjectID) -> Option<i32> {
    // SAFETY: the property is a `pid_t`, a 32 bit integer.
    unsafe {
        property(
            device,
            kAudioDevicePropertyHogMode,
            kAudioObjectPropertyScopeGlobal,
            -1i32,
        )
    }
}

/// The number of inputs, over all streams of a device.
pub fn input_channels(device: AudioObjectID) -> Option<u32> {
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyStreamConfiguration,
        mScope: kAudioObjectPropertyScopeInput,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut size = 0u32;
    // SAFETY: valid pointers.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            device,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
        )
    };
    if status != 0 {
        return None;
    }
    // The list has a variable length. Whole `AudioBufferList`s, for the alignment and so that the
    // header can always be read; the zeros mean no buffer.
    let empty = AudioBufferList {
        mNumberBuffers: 0,
        mBuffers: [AudioBuffer {
            mNumberChannels: 0,
            mDataByteSize: 0,
            mData: std::ptr::null_mut(),
        }],
    };
    let length = (size as usize)
        .div_ceil(size_of::<AudioBufferList>())
        .max(1);
    let mut memory = vec![empty; length];
    let list = NonNull::new(memory.as_mut_ptr())?;
    // SAFETY: valid pointers, and `size` limits the write to `memory`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            list.cast(),
        )
    };
    if status != 0 {
        return None;
    }
    let bytes = size_of::<AudioBufferList>() * length;
    let room = (bytes - offset_of!(AudioBufferList, mBuffers)) / size_of::<AudioBuffer>();
    // SAFETY: `memory` is initialized, and `room` buffers fit after the header.
    let buffers = unsafe {
        let count = (*list.as_ptr()).mNumberBuffers as usize;
        let first = (&raw const (*list.as_ptr()).mBuffers).cast::<AudioBuffer>();
        std::slice::from_raw_parts(first, count.min(room))
    };
    Some(buffers.iter().map(|buffer| buffer.mNumberChannels).sum())
}

/// Reads a property of fixed size into `value`.
///
/// # Safety
/// `T` must be the C type of the property.
pub unsafe fn property<T: Copy>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
    mut value: T,
) -> Option<T> {
    let address = AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut size = size_of::<T>() as u32;
    // SAFETY: valid pointers, and `size` limits the write to `value`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0).then_some(value)
}
