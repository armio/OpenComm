//! The controller thread.
//!
//! It is the only owner of the configuration, the status and the session log, and the only publisher
//! of `AppEvent`. It never waits for a device, a download or a model. For each finished utterance it
//! guesses the language, finds the keywords, appends the message to the log, publishes `Message`,
//! saves the audio clip when asked to, and raises the alerts that the configuration allows.
//!
//! Start: load the configured model when its file is ready, and start the capture when
//! `input.auto_start` is on. Capture does not wait for the model.

use opencomm_core::{
    api::Request,
    backend::{AppBackend, PendingReply},
    config::Config,
    events::{AppEvent, CaptureEvent, EngineEvent, EventSink, ModelEvent},
    levels::Meters,
    paths::AppPaths,
    traits::{AudioDevices, CaptureControl, EngineControl, ModelCatalog, Platform},
};
use std::{sync::Arc, time::Duration};

/// Creates the entrance of the controller before the controller itself exists. The capture, the
/// engine and the model catalog need their event sinks to be created, and the controller needs all
/// three of them.
pub fn inbox() -> (InboxSender, Inbox) {
    unimplemented!("opencomm-control, phase 2")
}

/// Hands out the event sinks. Events sent before [`spawn`] are kept.
#[derive(Clone)]
pub struct InboxSender {
    _private: (),
}

impl InboxSender {
    pub fn capture_events(&self) -> EventSink<CaptureEvent> {
        unimplemented!("opencomm-control, phase 2")
    }
    pub fn engine_events(&self) -> EventSink<EngineEvent> {
        unimplemented!("opencomm-control, phase 2")
    }
    pub fn model_events(&self) -> EventSink<ModelEvent> {
        unimplemented!("opencomm-control, phase 2")
    }
}

pub struct Inbox {
    _private: (),
}

pub struct ControllerParts {
    pub paths: AppPaths,
    pub meters: Arc<Meters>,
    pub capture: Arc<dyn CaptureControl>,
    pub devices: Arc<dyn AudioDevices>,
    pub engine: Arc<dyn EngineControl>,
    pub models: Arc<dyn ModelCatalog>,
    pub platform: Arc<dyn Platform>,
}

#[derive(Debug, thiserror::Error)]
pub enum ControllerError {
    #[error("cannot start the controller thread: {0}")]
    Spawn(#[from] std::io::Error),
}

/// Loads the configuration and the session log, then starts the thread. Problems with files are not
/// errors here: they appear in the status, and the app works without a log on disk.
pub fn spawn(_inbox: Inbox, _parts: ControllerParts) -> Result<ControllerHandle, ControllerError> {
    unimplemented!("opencomm-control, phase 2")
}

/// Cheap to clone. Works from any thread.
#[derive(Clone)]
pub struct ControllerHandle {
    _private: (),
}

impl ControllerHandle {
    /// Stops the capture, shuts the engine down, closes the session and ends the thread. Waits at
    /// most `timeout`. Everything important is already on disk before this is called.
    pub fn shutdown(&self, _timeout: Duration) {
        unimplemented!("opencomm-control, phase 2")
    }
}

impl AppBackend for ControllerHandle {
    fn request(&self, _request: Request) -> PendingReply {
        unimplemented!("opencomm-control, phase 2")
    }
    fn subscribe(&self) -> async_channel::Receiver<AppEvent> {
        unimplemented!("opencomm-control, phase 2")
    }
    fn meters(&self) -> Arc<Meters> {
        unimplemented!("opencomm-control, phase 2")
    }
    fn config(&self) -> Arc<Config> {
        unimplemented!("opencomm-control, phase 2")
    }
}
