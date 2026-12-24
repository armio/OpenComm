//! Device enumeration.

use opencomm_core::{
    api::DeviceList,
    traits::{AudioDevices, AudioError},
};

/// Lists the devices of the default cpal host. Keeps no state and opens no stream.
///
/// The number of input channels is the maximum over `supported_input_configs()`: on macOS the
/// default configuration covers only the first CoreAudio stream of a device. On macOS an output is
/// an internal speaker only with data source `ispk` or the uid `BuiltInSpeakerDevice` (code in
/// `macos-platform.md`, section 5).
#[derive(Clone, Copy, Debug, Default)]
pub struct CpalDevices;

impl AudioDevices for CpalDevices {
    fn list(&self) -> Result<DeviceList, AudioError> {
        unimplemented!("opencomm-audio, phase 2")
    }
}
