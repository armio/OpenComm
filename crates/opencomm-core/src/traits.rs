//! Interfaces between the controller and the crates that do the work.
//!
//! | Trait | Implemented by | Used by |
//! |---|---|---|
//! | [`FrameSink`](crate::frames::FrameSink) | `opencomm-core` (queue owned by the engine) | `opencomm-audio` |
//! | [`CaptureControl`], [`AudioDevices`] | `opencomm-audio` | controller, command line |
//! | [`EngineControl`] | `opencomm-engine` | controller |
//! | [`Transcriber`], [`TranscriberLoader`] | `opencomm-stt` | `opencomm-engine` |
//! | [`ModelCatalog`] | `opencomm-stt` | controller |
//! | [`Platform`] | `opencomm-platform` | controller, UI |
//! | [`AppBackend`](crate::backend::AppBackend) | `opencomm-control`, demo in `opencomm` | UI |
//!
//! Unless a method says otherwise, it returns quickly and never waits for a device, a download or a
//! model. Results of slow work arrive as events.

use crate::{
    api::{ApiError, DeviceList, ErrorCode, ModelInfo},
    config::{Config, VadConfig},
    events::AlertLevel,
    model::ChannelIndex,
    status::{CaptureStatus, PermissionState, QueueStatus},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

/// Runs once at the top of each worker thread that must stay responsive (audio worker, engine
/// worker, transcription). On macOS it raises the quality-of-service class. The app passes
/// `opencomm_platform::set_worker_thread_priority`; tests pass `Arc::new(|| {})`.
pub type ThreadInit = Arc<dyn Fn() + Send + Sync>;

// ---------- audio ----------

/// What to capture. Built from the configuration by [`CaptureRequest::from_config`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureRequest {
    /// Id or exact name, see [`DeviceList::find_input`].
    pub device: String,
    /// Channels sent to the engine. All channels of the device are metered in any case. Empty is
    /// valid and gives meters only, so that the user can see which inputs carry a signal.
    pub channels: Vec<ChannelIndex>,
}

impl CaptureRequest {
    /// `None` when no input device is configured.
    pub fn from_config(config: &Config) -> Option<Self> {
        Some(Self {
            device: config.input.device.clone()?,
            channels: config.enabled_channels().map(|c| c.index).collect(),
        })
    }
}

/// Owns the audio input. The status arrives as `CaptureEvent::State`.
pub trait CaptureControl: Send + Sync {
    /// Opens the device and keeps it open: when it is missing or fails, tries again with 0.25 s
    /// growing to 5 s between attempts, for as long as it takes, and never opens another device.
    /// When capture already runs with the same device, only the channels change, without a gap.
    /// Another device ends the old stream first.
    fn start(&self, request: CaptureRequest);

    /// Closes the device. The frame sink gets `StreamEnded` before the state becomes `Stopped`.
    /// Does nothing when capture is stopped.
    fn stop(&self);

    /// Changes the transcribed channels of the running stream without reopening it. Channels that
    /// the device does not have are ignored until a device has them. Does nothing when stopped.
    fn set_channels(&self, channels: Vec<ChannelIndex>);

    fn status(&self) -> CaptureStatus;
}

/// Lists audio devices without opening a stream or changing a setting. The command line uses it
/// while the app is closed, so an implementation must not need the rest of the app.
pub trait AudioDevices: Send + Sync {
    /// May take some hundred milliseconds. Never call it on the UI thread.
    ///
    /// A device that reports an error is left out and logged. An empty list is not an error.
    /// `is_internal_speaker` must be false when in doubt: the headphone jack of a Mac also counts
    /// as built in, and it may feed the PA.
    fn list(&self) -> Result<DeviceList, AudioError>;
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
    #[error("the audio system is not available: {0}")]
    Unavailable(String),
    #[error("microphone access is denied")]
    PermissionDenied,
    #[error("audio device error: {0}")]
    Device(String),
}

impl From<AudioError> for ApiError {
    fn from(error: AudioError) -> Self {
        let message = error.to_string();
        match error {
            AudioError::PermissionDenied => Self::new(ErrorCode::PermissionDenied, message).hint(
                "allow OpenComm in System Settings, Privacy & Security, Microphone, then start it again",
            ),
            _ => Self::new(ErrorCode::Audio, message),
        }
    }
}

// ---------- engine ----------

#[derive(Clone, Debug, PartialEq)]
pub struct EngineChannel {
    pub index: ChannelIndex,
    /// Overrides the level gate of `vad` for this channel.
    pub gate_dbfs: Option<f64>,
}

/// The part of the configuration that the engine needs. Every change applies to a running show; no
/// open utterance is lost.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineSettings {
    /// Enabled channels. A block of another channel is ignored. A channel that disappears from the
    /// list closes its open utterance.
    pub channels: Vec<EngineChannel>,
    pub vad: VadConfig,
    /// See [`TranscribeOptions::vocabulary`].
    pub vocabulary: Vec<String>,
    /// Put the audio into `TranscribedUtterance`, for `logging.save_audio_clips`.
    pub keep_audio: bool,
}

impl From<&Config> for EngineSettings {
    fn from(config: &Config) -> Self {
        Self {
            channels: config
                .enabled_channels()
                .map(|c| EngineChannel {
                    index: c.index,
                    gate_dbfs: c.gate_dbfs,
                })
                .collect(),
            vad: config.vad.clone(),
            vocabulary: config.transcription.vocabulary.clone(),
            keep_audio: config.logging.save_audio_clips,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineSnapshot {
    pub queue: QueueStatus,
    /// Model in memory.
    pub loaded_model: Option<String>,
}

/// What the controller asks of the engine. Answers arrive as `EngineEvent`.
pub trait EngineControl: Send + Sync {
    fn apply(&self, settings: EngineSettings);

    /// Begins to accept audio. Call it before the capture starts. Speech without a loaded model is
    /// reported as `Dropped` with `NoModel`.
    fn start(&self);

    /// Processes the audio that is already in the frame queue, closes all open utterances, then
    /// ignores audio until `start`. Utterances in the queue are still transcribed. Call it after
    /// `CaptureControl::stop`, so that the last words are not lost.
    fn stop(&self);

    /// Loads a model on the transcription thread, after the work that is already queued. The old
    /// model stays in use until the new one is ready, and stays for good if loading fails.
    fn load_model(&self, spec: ModelSpec);

    fn snapshot(&self) -> EngineSnapshot;

    /// Cancels the running transcription, drops the queue with `Cancelled` and ends the threads.
    /// Waits for them for at most `timeout`. The object is useless afterwards.
    fn shutdown(&self, timeout: std::time::Duration);
}

// ---------- speech to text ----------

/// A model that is ready to load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSpec {
    pub id: String,
    /// From [`ModelCatalog::ready_path`].
    pub path: PathBuf,
    pub threads: u16,
}

/// Stops a running transcription from another thread. Clones share the state.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Relaxed)
    }
}

#[derive(Clone, Debug, Default)]
pub struct TranscribeOptions {
    /// Names and jargon to prefer when the model hears something close, most important first. A
    /// model without this feature ignores it.
    pub vocabulary: Vec<String>,
    pub cancel: CancelToken,
}

/// Why the text filter rejected a transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RejectReason {
    TooShort,
    /// The audio is too quiet to contain speech.
    Silent,
    Empty,
    /// A known invented phrase.
    Blocklist,
    /// "Uh", "Mm-hmm" and similar.
    Vocalization,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    /// Trimmed, on one line.
    pub text: String,
    /// 0.0 to 1.0, when the model gives one.
    pub confidence: Option<f32>,
    pub audio_ms: u32,
    /// Time the model needed.
    pub decode_ms: u32,
    /// Set when the text must not become a message. `text` still holds what was decoded.
    pub rejected: Option<RejectReason>,
    /// Somebody spoke, but the text is not reliable (low confidence, a loop, too many words
    /// for the time). The message is still shown, marked as unclear, and never raises a
    /// keyword alert. Never set together with `rejected`.
    pub unclear: bool,
}

/// Real audio to keep around the speech. Some models get worse when the audio is cut close to the
/// words. `None` keeps the default of the voice detection (300 ms before, 200 ms after).
///
/// The audio after the speech cannot be longer than the silence that ended the utterance, which is
/// 400 ms with the party-line preset. These values add no delay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpeechMargins {
    pub pre_roll_ms: Option<u32>,
    pub post_roll_ms: Option<u32>,
}

impl SpeechMargins {
    /// Fills only what the user did not set in `vad.advanced`.
    pub fn apply_to(&self, vad: &mut VadConfig) {
        let advanced = &mut vad.advanced;
        advanced.pre_roll_ms = advanced.pre_roll_ms.or(self.pre_roll_ms);
        advanced.post_roll_ms = advanced.post_roll_ms.or(self.post_roll_ms);
    }
}

/// A loaded model. It lives on the transcription thread and handles one call at a time.
pub trait Transcriber: Send {
    fn model_id(&self) -> &str;

    /// Real audio that this model wants around the speech. The engine asks once, after loading.
    fn margins(&self) -> SpeechMargins {
        SpeechMargins::default()
    }

    /// Blocks until the text is ready. `audio` is 16 kHz mono of any length from 0 samples to 30 s;
    /// NaN and infinite samples must not cause a failure. The implementation runs its text filter
    /// and sets `rejected` or `unclear`.
    fn transcribe(
        &mut self,
        audio: &[f32],
        options: &TranscribeOptions,
    ) -> Result<Transcript, SttError>;
}

/// Gives the engine a model without a dependency on the speech crate.
pub trait TranscriberLoader: Send + Sync {
    /// Blocks for seconds. Runs one short warm-up, so that the first message is not late.
    fn load(&self, spec: &ModelSpec) -> Result<Box<dyn Transcriber>, SttError>;
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SttError {
    #[error("cannot load model {}: {reason}", path.display())]
    Load { path: PathBuf, reason: String },
    #[error("transcription was cancelled")]
    Cancelled,
    #[error("speech engine: {0}")]
    Engine(String),
}

impl From<SttError> for ApiError {
    fn from(error: SttError) -> Self {
        Self::new(ErrorCode::Transcription, error.to_string())
    }
}

/// Models on disk and downloads. Progress arrives as `ModelEvent`.
pub trait ModelCatalog: Send + Sync {
    /// All models of the registry, in the order to show them. `state` is `NotDownloaded`,
    /// `Downloading`, `Downloaded` or `Failed`; the controller sets `Loading`, `Ready` and `active`,
    /// which only it knows. A partial file gives `NotDownloaded` with `progress`.
    fn list(&self) -> Vec<ModelInfo>;

    /// Starts or continues a download on its own thread. `Ok` when it already runs or the model is
    /// complete; in that case `Downloaded` is sent again.
    fn start_download(&self, id: &str) -> Result<(), ModelError>;

    /// Does nothing when no download of this model runs.
    fn cancel_download(&self, id: &str) -> Result<(), ModelError>;

    /// Path of a complete file. `None` when it must be downloaded first.
    fn ready_path(&self, id: &str) -> Result<Option<PathBuf>, ModelError>;
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("unknown model {0:?}")]
    Unknown(String),
    #[error("the server limits downloads; try again in {retry_after_s} s")]
    RateLimited { retry_after_s: u64 },
    #[error("download failed: {0}")]
    Http(String),
    #[error("the downloaded file is damaged and was deleted")]
    Checksum,
    #[error("model file: {0}")]
    Io(String),
}

impl From<ModelError> for ApiError {
    fn from(error: ModelError) -> Self {
        let message = error.to_string();
        match error {
            ModelError::Unknown(_) => {
                Self::new(ErrorCode::UnknownModel, message).hint("use an id from list_models")
            }
            ModelError::RateLimited { .. } => Self::new(ErrorCode::RateLimited, message),
            ModelError::Http(_) | ModelError::Checksum => {
                Self::new(ErrorCode::DownloadFailed, message)
                    .hint("check the internet connection and start the download again")
            }
            ModelError::Io(_) => Self::new(ErrorCode::Io, message),
        }
    }
}

// ---------- operating system ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    /// A new notification with the same tag replaces the old one. Use one tag per channel.
    pub tag: String,
    /// Notifications of one group are stacked.
    pub group: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub body: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeepAwake {
    #[default]
    Off,
    /// The computer stays awake and the app is not slowed down; the screen may switch off.
    System,
    /// The screen stays on too. Used while capture is active.
    SystemAndDisplay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPane {
    Microphone,
    Notifications,
}

/// Windows that the platform code can find. It looks for the window title, so the UI must create
/// each window with [`AppWindow::title`], in every language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppWindow {
    Main,
    /// Compact always-on-top window.
    Overlay,
}

impl AppWindow {
    pub fn title(self) -> &'static str {
        match self {
            Self::Main => "OpenComm",
            Self::Overlay => "OpenComm Overlay",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlertTone {
    pub level: AlertLevel,
    /// `alerts.sound.device`, see [`DeviceList::find_output`].
    pub device: String,
    /// 0.0 to 1.0.
    pub volume: f32,
}

pub type ToneCallback = Box<dyn FnOnce(Result<(), PlatformError>) + Send>;

/// Services of the operating system.
///
/// Every method may be called from any thread and returns at once. An implementation moves work for
/// AppKit to the main thread by itself, and must not touch `NSApplication` before the GPUI main loop
/// runs. Failures are logged, not returned: a lost banner must not disturb a show.
///
/// Nothing here may play through the system default output, because it may feed the PA. That rules
/// out notification sounds and the system beep.
pub trait Platform: Send + Sync {
    fn notify(&self, notification: Notification);

    /// Bounces the Dock icon, once for `Normal` and until the app is activated for `Keyword`. Does
    /// nothing while the app is active.
    fn request_attention(&self, level: AlertLevel);

    /// Number on the Dock icon. 0 removes it.
    fn set_badge(&self, unread: u32);

    fn set_keep_awake(&self, mode: KeepAwake);

    /// Brings the window in front of other apps without taking the keyboard focus from them. Does
    /// nothing when the window does not exist.
    fn raise_window(&self, window: AppWindow);

    /// Keeps the window above all other windows. Call it again after the window was recreated.
    fn set_always_on_top(&self, window: AppWindow, on: bool);

    fn microphone_permission(&self) -> PermissionState;

    /// Shows the system question when the state is `NotDetermined`; otherwise calls `done` with the
    /// current state. `done` may run on any thread.
    fn request_microphone_permission(&self, done: Box<dyn FnOnce(PermissionState) + Send>);

    /// The last known state. It is refreshed in the background.
    fn notification_permission(&self) -> PermissionState;

    fn request_notification_permission(&self);

    fn open_settings(&self, pane: SettingsPane);

    /// Synthesizes and plays a tone on exactly the device in `tone`. When that device is missing or
    /// busy there is no sound. A tone that comes while another one plays replaces it only when its
    /// level is higher. `done` reports the result, for a test alert.
    fn play_alert_tone(&self, tone: AlertTone, done: Option<ToneCallback>);

    /// Opens a folder in Finder or the file manager.
    fn open_folder(&self, path: &Path);
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PlatformError {
    #[error("alert sound: {0}")]
    Device(ApiError),
    #[error("alert sound: {0}")]
    Playback(String),
    #[error("not available on this system")]
    Unsupported,
}

impl From<PlatformError> for ApiError {
    fn from(error: PlatformError) -> Self {
        let message = error.to_string();
        match error {
            PlatformError::Device(inner) => Self { message, ..inner },
            PlatformError::Playback(_) => Self::new(ErrorCode::Audio, message),
            PlatformError::Unsupported => Self::new(ErrorCode::Unsupported, message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ChannelConfig;

    #[test]
    fn only_enabled_channels_reach_capture_and_engine() {
        let mut config = Config::default();
        assert_eq!(CaptureRequest::from_config(&config), None);

        let channel = |n| ChannelIndex::new(n).unwrap();
        config.input.device = Some("Dante Virtual Soundcard".into());
        config.channels = vec![
            ChannelConfig::new(channel(3), "Director"),
            ChannelConfig {
                enabled: false,
                ..ChannelConfig::new(channel(4), "Video")
            },
        ];
        config.channels[0].gate_dbfs = Some(-40.0);
        let request = CaptureRequest::from_config(&config).unwrap();
        assert_eq!(request.channels, [channel(3)]);
        let settings = EngineSettings::from(&config);
        assert_eq!(settings.channels.len(), 1);
        assert_eq!(settings.channels[0].gate_dbfs, Some(-40.0));
    }

    #[test]
    fn a_missing_alert_device_keeps_its_error_code() {
        let missing = DeviceList::default().find_output("auto").unwrap_err();
        let error = ApiError::from(PlatformError::Device(missing));
        assert_eq!(error.code, ErrorCode::DeviceNotFound);
        assert!(error.hint.is_some());
    }
}
