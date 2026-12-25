//! Compares the audio devices named in a change with the connected ones, before the change is
//! saved. A typo must not silence a running show, and it must not go unnoticed at any other time.

use opencomm_core::{
    api::{ApiError, DeviceList, ErrorCode, Request, UpdateConfig},
    config::Config,
    traits::AudioDevices,
};
use serde_json::Value;
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

/// How long a change waits for the list of devices. After this it is accepted with a warning, because
/// an audio driver that hangs must not make the configuration unusable. Only a new input is refused
/// while the old one is heard.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(3);

fn text<'a>(update: &'a UpdateConfig, path: &[&str]) -> Option<&'a str> {
    let (first, rest) = path.split_first()?;
    rest.iter()
        .try_fold(update.patch.get(*first)?, |value, key| value.get(*key))?
        .as_str()
}

/// The input device in the request and its name.
fn input(request: &Request) -> Option<(&str, Option<&str>)> {
    Some(match request {
        Request::SetInput(input) => (input.device.as_deref()?, input.device_name.as_deref()),
        Request::UpdateConfig(update) => (
            text(update, &["input", "device"])?,
            text(update, &["input", "device_name"]),
        ),
        _ => return None,
    })
}

fn is_configured(device: &str, config: &Config) -> bool {
    config.input.device.as_deref() == Some(device)
}

/// [`input`], when the request changes the device.
fn new_input<'a>(request: &'a Request, config: &Config) -> Option<(&'a str, Option<&'a str>)> {
    input(request).filter(|(device, _)| !is_configured(device, config))
}

/// The configured device once more, while only its id counts.
fn same_input_by_id<'a>(request: &'a Request, config: &Config) -> Option<&'a str> {
    let (device, _) = input(request)?;
    (config.input.device_name_shared && is_configured(device, config)).then_some(device)
}

/// Leaves the input device as it is.
fn keep_input(request: &mut Request) {
    match request {
        Request::SetInput(input) => (input.device, input.device_name) = (None, None),
        Request::UpdateConfig(update) => {
            if let Some(Value::Object(input)) = update.patch.get_mut("input") {
                input.remove("device");
                input.remove("device_name");
            }
        }
        _ => {}
    }
}

fn new_output<'a>(request: &'a Request, config: &Config) -> Option<&'a str> {
    let Request::UpdateConfig(update) = request else {
        return None;
    };
    let device = text(update, &["alerts", "sound", "device"])?;
    (config.alerts.sound.device != device).then_some(device)
}

/// Whether [`check`] wants to know the connected devices.
pub fn needs_devices(request: &Request, config: &Config) -> bool {
    new_input(request, config).is_some()
        || same_input_by_id(request, config).is_some()
        || new_output(request, config).is_some()
}

/// Returns warnings, and completes the request with the name of the device. While `running`, an
/// input that is not there, or that nobody could check, is an error, unless `set_input` says `force`.
/// `devices` is `None` when the audio system did not answer.
pub fn check(
    request: &mut Request,
    config: &Config,
    devices: Option<&DeviceList>,
    running: bool,
) -> Result<Vec<String>, ApiError> {
    let mut warnings = Vec::new();
    let mut found_name = None;
    let unknown = |device: &str| {
        format!(
            "nobody could check whether the audio device {device:?} is connected, because the audio system does not answer"
        )
    };
    if let Some((device, name)) = new_input(request, config) {
        let force = matches!(&*request, Request::SetInput(input) if input.force);
        // Two inputs had this name, so it does not say which one is meant.
        let shared = config.input.shared_name();
        let is_shared = shared.is_some_and(|shared| device == shared || name == Some(shared));
        match devices.map(|list| list.find_input_device(device, name, is_shared)) {
            // The same code as for a device that is not there, so that the window offers `force` too.
            None if running && !force => {
                return Err(ApiError::new(ErrorCode::DeviceNotFound, unknown(device)).hint(
                    "nothing was changed, because capture is running and a wrong device would silence it. Try again in a moment. To choose this one all the same, call set_input with force = true",
                ));
            }
            None => warnings.push(unknown(device)),
            // A device that was chosen by its name needs no second name.
            Some(Ok(found)) if found.id == device && name.is_none() => {
                found_name = Some(found.name.clone());
            }
            Some(Ok(_)) => {}
            Some(Err(error)) => {
                if running && !force {
                    return Err(error.hint(
                        "nothing was changed, because capture is running. Use the id of a connected device from list_audio_devices. To choose this one all the same, which stops the audio until it is connected, call set_input with force = true",
                    ));
                }
                warnings.push(format!(
                    "{error}. Nothing is heard until this is solved: see list_audio_devices"
                ));
            }
        }
    }
    // Nobody chose the other input with this name, so it must not be opened in place of this one.
    let mut keeps_input = false;
    if let Some(device) = same_input_by_id(request, config) {
        let name = config.input.device_name.as_deref();
        match devices.map(|list| list.find_input_device(device, name, true)) {
            Some(Ok(_)) => {}
            None => {
                keeps_input = true;
                warnings.push(unknown(device));
            }
            Some(Err(error)) => {
                keeps_input = true;
                warnings.push(format!(
                    "{error}. Nothing is heard until this is solved: see list_audio_devices"
                ));
            }
        }
    }
    if let Some(device) = new_output(request, config) {
        match devices.map(|list| list.find_output(device)) {
            None => warnings.push(unknown(device)),
            Some(Ok(_)) => {}
            Some(Err(error)) => warnings.push(format!(
                "{error}. Alert sounds do not play until this is solved: see list_audio_devices"
            )),
        }
    }
    if keeps_input {
        keep_input(request);
    }
    if let Some(name) = found_name {
        match request {
            Request::SetInput(input) => input.device_name = Some(name),
            Request::UpdateConfig(update) => {
                if let Some(Value::Object(input)) = update.patch.get_mut("input") {
                    input.insert("device_name".into(), name.into());
                }
            }
            _ => {}
        }
    }
    Ok(warnings)
}

/// For a process without the controller. `None` when the audio system does not answer in time.
pub fn list(devices: Arc<dyn AudioDevices>) -> Option<DeviceList> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("list-devices".into())
        .spawn(move || {
            let _ = tx.send(devices.list());
        })
        .inspect_err(|e| tracing::error!("cannot start a thread: {e}"))
        .ok()?;
    let list = rx.recv_timeout(LIST_TIMEOUT).ok()?;
    list.inspect_err(|e| tracing::warn!("cannot list the audio devices: {e}"))
        .ok()
}
