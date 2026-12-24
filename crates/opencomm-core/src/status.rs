//! What the app is doing now. All of it is returned by `get_status`.

use crate::{
    api::ApiError,
    config::ConfigIssue,
    model::{ChannelIndex, MessageId, SessionMeta},
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureStatus {
    pub state: CaptureState,
    /// Id of the open device, or the configured id or name when none is open.
    pub device: Option<String>,
    /// Name of the open device, or the last known name.
    pub device_name: Option<String>,
    /// Set while running.
    pub sample_rate_hz: Option<u32>,
    /// Number of inputs of the open device. Set while running.
    pub device_channels: Option<u16>,
    /// When `state` last changed.
    pub since: Option<DateTime<Utc>>,
    /// Why the device is not open, for example "Dante Virtual Soundcard is not available".
    pub reason: Option<String>,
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
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueueStatus {
    /// Utterances waiting for transcription. Above about 5 the log is running late.
    pub depth: u32,
    /// Age of the oldest waiting utterance.
    pub oldest_wait_ms: u32,
    /// Utterances dropped because the queue was full, since the app started.
    pub dropped: u64,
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
    pub mcp_http: McpHttpStatus,
    pub permissions: Permissions,
    pub last_error: Option<ApiError>,
}
