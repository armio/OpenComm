//! What the app is doing now. All of it is returned by `get_status`.

use crate::{
    api::ApiError,
    config::ConfigIssue,
    model::{ChannelIndex, MessageId, SessionMeta},
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureState {
    #[default]
    Stopped,
    /// First attempt to open the device.
    Starting,
    Running,
    /// The device is missing or failed. The app tries again by itself and never uses another one.
    Reconnecting,
}

impl CaptureState {
    /// True from the start request until the stop request, also while the device is missing.
    pub fn is_active(self) -> bool {
        self != Self::Stopped
    }
}

/// Why the input device gives no audio although capture is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceFailure {
    /// The audio system does not list the device. Only this may be called "not connected".
    NotConnected,
    /// Two or more inputs have the configured name, and none has the saved id. The app never guesses: the user must choose one. All of them are connected.
    Ambiguous,
    /// The system reports that another program has taken the device for itself. Never a guess from an open that failed.
    InUse,
    /// The device is there but cannot be opened or started, for any other reason. `reason` has the words of the system.
    CannotOpen,
    /// The device is there and was open, but it sends no audio, or it stopped with an error.
    NoAudio,
    /// The audio driver does not answer.
    DriverStuck,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureStatus {
    pub state: CaptureState,
    /// Id of the open device. While none is open, also while capture is stopped, the configured id or name; null when none is configured. After the device was found again by its name this is its new id.
    pub device: Option<String>,
    /// Name of the open device, or the last known name.
    pub device_name: Option<String>,
    /// true when two or more connected inputs with this name were seen since capture started; while none is open, the value of input.device_name_shared. If the device is gone then, another one with its name is never opened by itself: the user must choose.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub device_name_shared: bool,
    /// Set while running.
    pub sample_rate_hz: Option<u32>,
    /// Number of inputs of the open device. Set while running.
    pub device_channels: Option<u16>,
    /// When `state` last changed.
    pub since: Option<DateTime<Utc>>,
    /// Why nothing is heard, for example "Dante Virtual Soundcard is not available". Never null in get_status while capture is wanted and `state` is not "running".
    pub reason: Option<String>,
    /// The kind of `reason` when the device failed. null while running, while stopped on request, and before the first attempt has ended.
    #[serde(default)]
    pub failure: Option<DeviceFailure>,
    /// true when opening the device takes longer than 3 s. Some devices need up to 10 s; nothing is wrong yet, and there is no alert. false as soon as the device runs or counts as failed.
    #[serde(default)]
    pub slow: bool,
    /// true while the audio driver does not answer a call to open, check or close the device. Reconnecting the device or restarting the computer may help.
    #[serde(default)]
    pub driver_stuck: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChannelStatus {
    pub index: ChannelIndex,
    pub name: String,
    pub enabled: bool,
    /// false when the open device has fewer channels than this index.
    pub available: bool,
    /// Highest recent peak in dBFS (0 = full scale, below -90 = silence). Unset when no device is open.
    pub peak_dbfs: Option<f32>,
    pub speaking: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelState {
    #[default]
    NotDownloaded,
    Downloading,
    /// The file is complete and verified, but not in memory.
    Downloaded,
    /// Being read into memory.
    Loading,
    /// In memory and used for new speech.
    Ready,
    /// The last download or load failed; `error` says why.
    Failed,
}

/// Where a speech model runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelBackend {
    /// The graphics processor, through Metal on a Mac.
    Gpu,
    /// The processor. Much slower: on a Mac with Apple silicon this is a problem.
    Processor,
}

/// The configured model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelStatus {
    pub id: String,
    pub state: ModelState,
    /// 0.0 to 1.0 while downloading.
    pub progress: Option<f32>,
    pub error: Option<String>,
    /// Model in memory. Differs from `id` while a new model is downloaded or loaded.
    pub loaded_id: Option<String>,
    /// Where the model in memory runs. Unset while none is loaded, and when the model cannot tell.
    #[serde(default)]
    pub backend: Option<ModelBackend>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueueStatus {
    /// Utterances waiting for transcription.
    pub depth: u32,
    /// How far the transcription is behind: time since the end of the speech of the oldest waiting utterance, 0 when none waits.
    pub oldest_wait_ms: u32,
    /// Utterances lost since the app started, because the queue was full or they waited longer than transcription.max_wait_s.
    pub dropped: u64,
}

/// The transcription is behind when the oldest utterance waits longer than this.
pub const BEHIND_AFTER_MS: u32 = 4000;

/// Decides when `ProblemKind::TranscriptionBehind` appears and goes away. The delay must stay on
/// the other side of [`BEHIND_AFTER_MS`] for [`Self::HOLD`], so the band in the UI does not blink.
#[derive(Clone, Copy, Debug, Default)]
pub struct BehindDetector {
    behind: bool,
    /// Since when the delay contradicts `behind`.
    since: Option<Instant>,
}

impl BehindDetector {
    pub const HOLD: Duration = Duration::from_secs(2);

    /// Call it about twice per second while capture is active or speech waits. Returns whether the
    /// transcription is behind.
    pub fn update(&mut self, oldest_wait_ms: u32, now: Instant) -> bool {
        if (oldest_wait_ms > BEHIND_AFTER_MS) == self.behind {
            self.since = None;
        } else {
            let since = *self.since.get_or_insert(now);
            if now.saturating_duration_since(since) >= Self::HOLD {
                self.behind = !self.behind;
                self.since = None;
            }
        }
        self.behind
    }
}

/// What a lasting problem is about. The UI shows a translated title for each kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// Messages are not saved in the sessions folder. They are kept in memory until they are.
    Log,
    /// The session is saved, but one of its text files (txt, csv, srt) is not. It is written again from the session as soon as that works.
    TextFiles,
    /// Audio clips are not saved.
    Clips,
    /// The configured model is not in memory.
    Model,
    /// The model works, but on the processor instead of the graphics processor: slow.
    ModelOnProcessor,
    /// Text comes late or speech is lost, because the model is too slow for this computer.
    TranscriptionBehind,
    /// The last download failed.
    Download,
    /// Capture could not start.
    Capture,
    /// The configured input device gives no audio. `error.code` is device_not_found when it is not connected, and device_ambiguous when several inputs have its name: choose one by its id with set_input. Otherwise it is there but does not open or sends nothing, and the message says why.
    InputDevice,
    /// Capture is wanted, but no input device is set. Nothing is heard.
    NoInputDevice,
    /// Capture is wanted, but no channel is enabled. Nothing is transcribed.
    NoChannels,
    /// The audio driver does not answer.
    AudioDriver,
    /// The last alert sound could not play.
    Sound,
    /// The command line and the MCP bridge cannot reach the app.
    Socket,
}

/// Something that is wrong now. It disappears from the list by itself when it is solved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Problem {
    pub kind: ProblemKind,
    /// When it began.
    pub since: DateTime<Utc>,
    pub error: ApiError,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpHttpState {
    /// Switched off in the configuration.
    #[default]
    Disabled,
    Listening,
    /// Another program uses the port. The app tries again and never moves to another port.
    PortBusy,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpHttpStatus {
    pub state: McpHttpState,
    pub url: Option<String>,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    /// The user has not been asked yet.
    #[default]
    NotDetermined,
    Granted,
    Denied,
    /// Blocked by a policy (device management, Screen Time). The user cannot change it.
    Restricted,
    /// Does not exist here: not on macOS, or the app does not run from its bundle.
    NotApplicable,
}

impl PermissionState {
    /// Whether trying makes sense: granted, or there is nothing to grant.
    pub fn allows_use(self) -> bool {
        matches!(self, Self::Granted | Self::NotApplicable)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Permissions {
    /// macOS asks for this for every audio input, Dante included.
    pub microphone: PermissionState,
    pub notifications: PermissionState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Status {
    pub app_version: String,
    pub capture: CaptureStatus,
    /// The configured channels, in the order of the configuration.
    pub channels: Vec<ChannelStatus>,
    pub model: ModelStatus,
    pub queue: QueueStatus,
    pub session: SessionMeta,
    /// Id of the newest message, 0 if there is none.
    pub last_message_id: MessageId,
    /// Messages since the user last looked.
    pub unread: u32,
    /// The value of `alerts.muted`.
    pub alerts_muted: bool,
    pub config_revision: u64,
    /// Not empty when `config.toml` on disk is invalid: the app keeps the last valid configuration.
    pub config_issues: Vec<ConfigIssue>,
    /// true when the app runs only with the built-in defaults, because `config.toml` is invalid and there is no valid copy of it. The channels and keywords of the user are not in use, and there is nothing to restore: the user must correct the lines in config_issues by hand, or delete the file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub config_only_defaults: bool,
    /// Parts of the valid `config.toml` that are not used, because they are above a limit, for example the 21st alias of a keyword. The next change removes them from the file; its backup keeps them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_unused: Vec<ConfigIssue>,
    pub mcp_http: McpHttpStatus,
    pub permissions: Permissions,
    /// Everything that is wrong now, oldest first, at most one of each kind. Empty when all is well.
    #[serde(default)]
    pub problems: Vec<Problem>,
    /// The newest entry of problems.
    pub last_error: Option<ApiError>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_delay_is_no_problem_and_a_long_one_clears_by_itself() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut detector = BehindDetector::default();
        assert!(!detector.update(BEHIND_AFTER_MS + 1, at(0)));
        assert!(!detector.update(BEHIND_AFTER_MS + 1, at(1)));
        // One utterance was long. The delay is gone before anybody needs to know.
        assert!(!detector.update(0, at(2)));
        assert!(!detector.update(BEHIND_AFTER_MS + 1, at(3)));
        assert!(detector.update(BEHIND_AFTER_MS + 1, at(5)));
        assert!(detector.update(BEHIND_AFTER_MS, at(6)));
        assert!(detector.update(BEHIND_AFTER_MS + 1, at(7)));
        assert!(detector.update(BEHIND_AFTER_MS, at(8)));
        assert!(!detector.update(BEHIND_AFTER_MS, at(10)));
    }
}
