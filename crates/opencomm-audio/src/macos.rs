//! CoreAudio calls that cpal does not offer. Read-only: nothing here writes a device property.

use objc2_core_audio::{
    AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector,
    AudioObjectRemovePropertyListener, kAudioDevicePropertyDataSource,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyTransportType,
    kAudioDeviceTransportTypeBuiltIn, kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_foundation::CFString;
use std::{ffi::c_void, ptr::NonNull};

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
