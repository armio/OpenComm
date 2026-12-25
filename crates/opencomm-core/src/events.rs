//! Events that flow into the controller, and the events it publishes.
//!
//! ```text
//! capture   -- CaptureEvent --+
//! engine    -- EngineEvent  --+--> controller --> AppEvent --> every subscriber (UI)
//! catalog   -- ModelEvent   --+
//! ```
//! Only the controller publishes [`AppEvent`]s: it adds the message id, saves the message, finds
//! the keywords and decides about alerts first.

use crate::{
    api::{ApiError, ModelInfo},
    config::{Config, ConfigEffect, ConfigIssue},
    model::{ChannelIndex, LossCause, Message, MessageId, SessionMeta, UtteranceId},
    status::{CaptureStatus, DeviceFailure, McpHttpStatus, ModelState, Problem, QueueStatus},
    traits::Transcript,
};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// How a component reports to the controller. Must return at once and may be called from any
/// thread except the audio device callback.
pub type EventSink<E> = Arc<dyn Fn(E) + Send + Sync>;

/// From the capture crate.
#[derive(Clone, Debug, PartialEq)]
pub enum CaptureEvent {
    /// Sent on every change of the status, including each new `reason`.
    State(CaptureStatus),
    /// The device is not there although capture is wanted: it disappeared, stopped sending audio,
    /// its driver does not answer, or it could not be opened in the time that
    /// [`CaptureControl::start`](crate::traits::CaptureControl::start) allows. A device that
    /// is slow but has not failed is only `CaptureStatus::slow` before that. Followed by `State` with
    /// `Reconnecting` and the same `failure`.
    ///
    /// Sent as soon as the loss is known, before the old stream is closed, because closing can block
    /// for ever when the driver hangs. Sent once for each outage.
    DeviceLost {
        device_name: String,
        /// "Not connected" is said only for [`DeviceFailure::NotConnected`].
        failure: DeviceFailure,
        /// The same text as `CaptureStatus::reason`.
        reason: String,
    },
    /// The device runs again after `DeviceLost`. `missed_ms` is the time from the last audio before
    /// the outage to the first audio after it, or from the `start` when there was none before. That
    /// time is never reported as `AudioLost` too.
    DeviceRecovered { device_name: String, missed_ms: u64 },
    /// The device reopened with another rate or number of channels.
    FormatChanged { sample_rate_hz: u32, channels: u16 },
    /// Audio of a device that is present did not reach the engine. This is the only event for such
    /// losses; an outage with `DeviceLost` is measured by `DeviceRecovered` instead, and no stretch
    /// of audio is ever in both.
    ///
    /// For each cause sent at most once per second with the sum, and once more for the rest when
    /// the stream ends. The controller turns it into an `AudioMissed` marker with this cause.
    AudioLost {
        /// `Overrun`, `EngineBusy`, `Paused` or `Reopened`.
        cause: LossCause,
        /// Real time that is missing. When several channels lost the same stretch, it counts once:
        /// the value of the channel that lost most. A step of the wall clock is not lost audio.
        lost_ms: u32,
        /// Wall clock time at which the first loss in this sum began.
        at: DateTime<Utc>,
    },
}

/// Why a stretch of speech gave no message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    /// Detected as speech at first, then judged to be a tone, a click or too short.
    NotSpeech,
    /// The text filter rejected the text as invented or empty.
    Filtered,
    /// The transcription queue was full. The controller adds an `AudioMissed` marker.
    QueueFull,
    /// It waited longer than `transcription.max_wait_s` for its transcription to start. The
    /// controller adds an `AudioMissed` marker.
    TooLate,
    /// No model is loaded. The controller adds an `AudioMissed` marker, and an error once.
    NoModel,
    /// The model returned an error. The controller adds a `TranscriptionFailed` marker.
    EngineError,
    /// Stopped on purpose, and nobody needs to know, for example when a test ends. Never used for
    /// speech that waited when the app was closed: that is `Shutdown`.
    Cancelled,
    /// The app was closed while the speech waited or was being transcribed. The controller adds
    /// `AudioMissed` markers before it closes the session.
    Shutdown,
}

impl DropReason {
    /// Real speech was lost, so the user must see a marker in the log.
    pub fn is_loss(self) -> bool {
        self.loss_cause().is_some()
    }

    /// The cause for the marker in the log. `None` when nothing of value was lost.
    pub fn loss_cause(self) -> Option<LossCause> {
        match self {
            Self::QueueFull => Some(LossCause::QueueFull),
            Self::TooLate => Some(LossCause::TooLate),
            Self::NoModel => Some(LossCause::NoModel),
            Self::EngineError => Some(LossCause::EngineError),
            Self::Shutdown => Some(LossCause::Shutdown),
            Self::NotSpeech | Self::Filtered | Self::Cancelled => None,
        }
    }
}

/// A finished transcription, before it is a message.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscribedUtterance {
    pub utterance: UtteranceId,
    pub channel: ChannelIndex,
    /// Wall clock time of the first speech.
    pub started_at: DateTime<Utc>,
    /// Speech without pre-roll and post-roll.
    pub duration_ms: u32,
    /// From the end of the speech to now.
    pub latency_ms: u32,
    /// `rejected` is always `None` here. An empty text with `unclear` means that somebody spoke and
    /// the model understood nothing: it becomes a message like any other.
    pub transcript: Transcript,
    /// The utterance before this one on the same channel was cut at the length limit.
    pub continued: bool,
    /// The transcribed 16 kHz mono audio, only when `EngineSettings::keep_audio` is on.
    pub audio: Option<Arc<[f32]>>,
}

/// From the engine crate.
///
/// Each `SpeechStarted` is followed by exactly one `Transcribed` or `Dropped` with the same
/// utterance id, also when capture stops, so a "speaking" bubble can never stay behind.
/// `SpeechEnded` and `Transcribing` come in between, in this order, and may be missing.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineEvent {
    SpeechStarted {
        utterance: UtteranceId,
        channel: ChannelIndex,
        started_at: DateTime<Utc>,
    },
    /// The utterance is complete and waits in the queue.
    SpeechEnded {
        utterance: UtteranceId,
        channel: ChannelIndex,
        duration_ms: u32,
    },
    Transcribing {
        utterance: UtteranceId,
        channel: ChannelIndex,
    },
    Transcribed(TranscribedUtterance),
    Dropped {
        utterance: UtteranceId,
        channel: ChannelIndex,
        started_at: DateTime<Utc>,
        duration_ms: u32,
        reason: DropReason,
        /// Rejected text or error message, for the diagnostic log.
        detail: Option<String>,
    },
    /// Loading, ready or failed. `Downloaded` means that the model was unloaded.
    ///
    /// Sent again with `Ready` when the model was loaded again after a failure of the graphics
    /// processor. `EngineSnapshot::backend` then tells where it runs.
    Model {
        id: String,
        state: ModelState,
        /// Why it failed. With `Ready`: why the model runs on the processor although it was meant
        /// for the graphics processor. The controller shows it as `ProblemKind::ModelOnProcessor`.
        error: Option<String>,
    },
}

/// From the model catalog.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelEvent {
    /// At most about 5 per second for each download.
    Progress {
        id: String,
        done_bytes: u64,
        total_bytes: u64,
    },
    /// The file is complete and verified.
    Downloaded {
        id: String,
    },
    /// The partial file stays and the next download continues it.
    Cancelled {
        id: String,
    },
    Failed {
        id: String,
        error: ApiError,
    },
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AlertLevel {
    /// Any new message.
    Normal,
    /// The message contains a keyword.
    Keyword,
}

/// Tells the UI to flash. The controller already took care of the notification, the Dock and the
/// sound through `Platform`.
#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub level: AlertLevel,
    pub channel: Option<ChannelIndex>,
    /// Unset for a test alert.
    pub message_id: Option<MessageId>,
}

/// From the controller to every subscriber.
///
/// For one utterance the order is `SpeechStarted`, `SpeechEnded`, `Transcribing`, then `Message` or
/// `SegmentDropped`. An `Alert` comes directly after its `Message`.
#[derive(Clone, Debug, PartialEq)]
pub enum AppEvent {
    SpeechStarted {
        utterance: UtteranceId,
        channel: ChannelIndex,
        started_at: DateTime<Utc>,
    },
    SpeechEnded {
        utterance: UtteranceId,
        channel: ChannelIndex,
        duration_ms: u32,
    },
    Transcribing {
        utterance: UtteranceId,
        channel: ChannelIndex,
    },
    /// Saved in the session log. `utterance` is the pending bubble that it replaces.
    Message {
        message: Arc<Message>,
        utterance: Option<UtteranceId>,
    },
    /// A stored message changed (flag).
    MessageUpdated(Arc<Message>),
    /// Remove the pending bubble. If audio was lost, a system `Message` follows.
    SegmentDropped {
        utterance: UtteranceId,
        channel: ChannelIndex,
        reason: DropReason,
    },
    CaptureChanged(CaptureStatus),
    /// How far the transcription is behind. At most one per second, and only when it changed.
    QueueChanged(QueueStatus),
    /// The complete list of the problems that exist now, the same as `Status::problems`. Sent when
    /// one appears, changes or goes away. A new problem is also sent as `Error` once.
    ProblemsChanged(Vec<Problem>),
    DeviceLost {
        device_name: String,
        at: DateTime<Utc>,
    },
    DeviceRecovered {
        device_name: String,
        missed_ms: u64,
    },
    /// State of one model changed. Also sent for models other than the configured one.
    ModelChanged(ModelInfo),
    DownloadProgress {
        id: String,
        done_bytes: u64,
        total_bytes: u64,
    },
    /// A new configuration is active.
    ConfigChanged {
        config: Arc<Config>,
        revision: u64,
        /// Paths of the changed values, for example "alerts.sound.volume".
        changed: Vec<String>,
        effects: Vec<ConfigEffect>,
    },
    /// `config.toml` was edited and is invalid; the active configuration stays. Empty when the file
    /// is valid again.
    ConfigInvalid(Vec<ConfigIssue>),
    /// `Status::config_unused` or `Status::config_only_defaults` changed. Comes after the
    /// `ConfigInvalid` or `ConfigChanged` of the same moment.
    ConfigFileState {
        unused: Vec<ConfigIssue>,
        only_defaults: bool,
    },
    SessionChanged(SessionMeta),
    UnreadChanged(u32),
    Alert(Alert),
    McpHttpChanged(McpHttpStatus),
    /// Open the main window if it is closed. The controller already raised an open window.
    ShowWindow,
    /// Show this to the user.
    Error(ApiError),
    /// This subscriber was too slow and lost this many events. Read the status and the transcript
    /// again, starting from the last message id.
    Lagged {
        missed: u64,
    },
}
