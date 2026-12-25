//! What the interface knows about the app. It lives longer than any window.
//!
//! One task drains the backend events in batches; every request runs in the background and answers
//! into this entity. Settings are never kept here: the interface sends a patch and shows what
//! `ConfigChanged` brings.

use super::{
    i18n::{self, fill, t},
    log::ChatLog,
    strip::Strip,
    theme::{self, Look},
};
use chrono::{DateTime, Utc};
use gpui::{
    AppContext as _, AsyncApp, ClipboardItem, Context, Entity, EventEmitter, SharedString, Task,
};
use opencomm_core::{
    api::{
        ApiError, ApiResult, ChannelPatch, ConfigReply, DeviceList, ErrorCode, ExportFormat,
        ExportReply, ExportSession, FlagMessage, Folder, ModelInfo, ModelList, ModelRef,
        NewSession, OpenFolder, PermissionKind, Request, RequestPermission, Response,
        SessionMessages, SetAlertsMuted, SetInput, TestAlert, TranscriptQuery, TranscriptReply,
        UpdateConfig, UpdateReply,
    },
    backend::{AppBackend, PendingReply},
    config::{ChannelConfig, Config, ConfigIssue},
    events::{Alert, AppEvent},
    model::{ChannelIndex, MessageId, SessionMeta},
    paths::AppPaths,
    status::{
        BEHIND_AFTER_MS, CaptureState, CaptureStatus, McpHttpState, McpHttpStatus, ModelState,
        ModelStatus, PermissionState, Permissions, Problem, ProblemKind, QueueStatus, Status,
    },
    traits::Platform,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// The first tap of a confirmed action counts for this long.
pub const CONFIRM_WINDOW: Duration = Duration::from_secs(4);
/// A second tap sooner than this is a bouncing finger, not a decision.
pub const CONFIRM_REST: Duration = Duration::from_millis(300);
/// More problems than this share one band and a row that opens the rest.
pub const MAX_BANDS: usize = 2;
const POLL: Duration = Duration::from_secs(1);
const MAX_BATCH: usize = 256;
/// While another request reads the session file, the history waits this long and asks again.
const HISTORY_RETRY: Duration = Duration::from_secs(1);
const HISTORY_TRIES: u32 = 60;
/// For a message that asks for something. "Copied" needs less.
const LONG_TOAST_S: u64 = 10;
/// The first look at the log: the newest messages, which the backend has in memory.
const PAGE: u32 = opencomm_core::api::MAX_TRANSCRIPT_LIMIT;

/// Actions that need two deliberate taps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    StopCapture,
    SwitchDevice(String),
    /// The device was not connected when it was chosen.
    ForceDevice(String),
    UseOutput(String),
    RemoveChannel(ChannelIndex),
    RemoveKeyword(String),
    /// The keyword and one of its other spellings.
    RemoveAlias(String, String),
    RemoveWord(String),
    NewSession,
    RestoreConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Input,
    Transcription,
    Alerts,
    Display,
    Agents,
    Session,
}

impl Tab {
    pub const ALL: [Self; 6] = [
        Self::Input,
        Self::Transcription,
        Self::Alerts,
        Self::Display,
        Self::Agents,
        Self::Session,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sheet {
    Settings(Tab),
    /// The tab to go back to, when it was opened from the settings.
    Channel(ChannelIndex, Option<Tab>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub error: bool,
    pub title: SharedString,
    pub detail: Option<SharedString>,
}

/// Things that views do once, in contrast to state that they show.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    Alert(Alert),
    ShowWindow,
    ConfigChanged,
}

/// What the main window asks the user to solve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    MicrophoneDenied,
    MicrophoneRestricted,
    ConfigInvalid,
    /// Something in the file is above a limit and is not used. The rest of the file is active.
    ConfigUnused,
    /// Nothing is chosen yet, and nothing listens.
    ChooseInput,
    /// The user wants to hear something, but no input is set.
    NoInput,
    DeviceLost,
    /// There is no channel yet, and nothing listens.
    ChooseChannels,
    /// The user wants to hear something, but no channel is on.
    NoChannelOn,
    ModelMissing,
    ModelDownloading,
    ModelLoading,
    ModelFailed,
    /// A lasting problem without a notice of its own above.
    Problem(ProblemKind),
}

impl Notice {
    /// The lowest is the most urgent: first what stops the text, then what loses it, then the rest.
    fn urgency(self) -> u8 {
        match self {
            Self::MicrophoneDenied | Self::MicrophoneRestricted => 0,
            Self::Problem(ProblemKind::AudioDriver) => 1,
            Self::DeviceLost | Self::Problem(ProblemKind::InputDevice) => 2,
            Self::NoInput
            | Self::NoChannelOn
            | Self::Problem(
                ProblemKind::Capture | ProblemKind::NoInputDevice | ProblemKind::NoChannels,
            ) => 3,
            Self::Problem(ProblemKind::Log) => 4,
            Self::ConfigInvalid => 5,
            Self::ChooseInput | Self::ChooseChannels => 6,
            Self::ModelMissing
            | Self::ModelDownloading
            | Self::ModelLoading
            | Self::ModelFailed
            | Self::Problem(ProblemKind::Model) => 7,
            Self::Problem(ProblemKind::TranscriptionBehind) => 8,
            Self::Problem(ProblemKind::ModelOnProcessor) => 9,
            Self::Problem(ProblemKind::Socket) => 10,
            Self::Problem(ProblemKind::Clips | ProblemKind::TextFiles) => 11,
            Self::Problem(ProblemKind::Sound) => 12,
            Self::Problem(ProblemKind::Download) => 13,
            Self::ConfigUnused => 14,
        }
    }

    /// Whether it takes the place of the capture state in the floating window. The user may see
    /// nothing but that window, so the state stays readable: only a notice that means "speech is not
    /// heard, or text is lost, right now" replaces it. Every other one adds a small warning mark.
    /// While capture is stopped the window says so, whatever else is wrong. See
    /// [`AppState::replaces_state`].
    ///
    /// | Notice                                | In the floating window                          |
    /// |---------------------------------------|-------------------------------------------------|
    /// | microphone denied or restricted       | replaces the state                              |
    /// | no input set, while wanted            | replaces the state                              |
    /// | input lost, silent or does not open   | replaces the state                              |
    /// | capture does not start                | replaces the state                              |
    /// | audio driver stuck                    | replaces the state                              |
    /// | no channel on, while wanted           | replaces the state                              |
    /// | model missing, downloading or failed  | replaces the state while no model is in memory  |
    /// | transcription behind                  | replaces the state while speech is dropped;     |
    /// |                                       | otherwise it is the state "Text is late"        |
    /// | log not saved                         | replaces the state                              |
    /// | model loading                         | mark: speech is kept until it is ready          |
    /// | choose the input, choose the channels | mark: nothing listens yet                       |
    /// | config file with an error             | mark                                            |
    /// | config file with unused parts         | mark                                            |
    /// | slow model (on the processor)         | mark                                            |
    /// | command line and agents cannot connect| mark                                            |
    /// | audio clips, text files not written   | mark                                            |
    /// | alert sound does not play             | mark                                            |
    /// | download failed                       | mark                                            |
    pub fn weight(self) -> Weight {
        match self {
            Self::MicrophoneDenied
            | Self::MicrophoneRestricted
            | Self::NoInput
            | Self::DeviceLost
            | Self::NoChannelOn
            | Self::Problem(
                ProblemKind::AudioDriver
                | ProblemKind::InputDevice
                | ProblemKind::Capture
                | ProblemKind::NoInputDevice
                | ProblemKind::NoChannels
                | ProblemKind::Log,
            ) => Weight::Replaces,
            Self::ModelMissing
            | Self::ModelDownloading
            | Self::ModelFailed
            | Self::Problem(ProblemKind::Model) => Weight::WithoutModel,
            Self::Problem(ProblemKind::TranscriptionBehind) => Weight::WhileDropping,
            Self::ModelLoading
            | Self::ChooseInput
            | Self::ChooseChannels
            | Self::ConfigInvalid
            | Self::ConfigUnused
            | Self::Problem(
                ProblemKind::ModelOnProcessor
                | ProblemKind::Socket
                | ProblemKind::Clips
                | ProblemKind::TextFiles
                | ProblemKind::Sound
                | ProblemKind::Download,
            ) => Weight::Mark,
        }
    }

    /// The app works without solving it, so the user may take it off the screen.
    pub fn can_hide(self) -> bool {
        matches!(
            self,
            Self::ConfigUnused
                | Self::Problem(
                    ProblemKind::ModelOnProcessor
                        | ProblemKind::Socket
                        | ProblemKind::Clips
                        | ProblemKind::TextFiles
                        | ProblemKind::Sound
                        | ProblemKind::Download
                )
        )
    }
}

/// What a notice does to the capture state in the floating window: see [`Notice::weight`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Replaces,
    /// Replaces it while no model is in memory. An older one goes on until the new one is ready.
    WithoutModel,
    /// Replaces it while speech is lost because the transcription is behind.
    WhileDropping,
    /// The state stays, with a warning mark.
    Mark,
}

pub struct AppState {
    pub backend: Arc<dyn AppBackend>,
    pub platform: Arc<dyn Platform>,
    /// Only to name folders and files.
    pub paths: AppPaths,
    pub log: Entity<ChatLog>,
    pub config: Arc<Config>,
    /// False until the first status arrived. Nothing is a problem before that.
    pub ready: bool,
    pub capture: CaptureStatus,
    pub model: Option<ModelStatus>,
    pub models: Vec<ModelInfo>,
    pub devices: DeviceList,
    pub queue: QueueStatus,
    pub session: Option<SessionMeta>,
    pub unread: u32,
    pub issues: Vec<ConfigIssue>,
    /// What the file has above a limit, so that it is not used.
    pub unused: Vec<ConfigIssue>,
    /// The file had an error when the app started, so nothing of it was ever read: the settings in
    /// use are the built-in ones and must not be offered as something to restore.
    pub only_defaults: bool,
    hidden_unused: Vec<ConfigIssue>,
    pub problems: Vec<Problem>,
    /// Problems that the user has taken off the screen, until they begin again.
    hidden: Vec<(ProblemKind, DateTime<Utc>)>,
    /// The user looks at the problems in full instead of the log.
    pub all_notices: bool,
    /// How many there were at the last change.
    known_notices: usize,
    pub mcp: McpHttpStatus,
    pub permissions: Permissions,
    pub latency_ms: Option<u32>,
    /// `queue.dropped` when the transcription last kept up.
    dropped_before: u64,
    /// Inputs that were taken out of the configuration. The capture status still names them.
    removed_inputs: Vec<String>,
    /// Agents use this port from now on, and nobody has told the user yet.
    new_port: Option<u16>,
    /// Counts the times that the log was read again. An answer to an older request is ignored.
    history: u64,
    pub sheet: Option<Sheet>,
    /// Typed for the next session, which only its button starts.
    pub session_title: String,
    pub toasts: Vec<Toast>,
    next_toast: u64,
    armed: Option<(Confirm, std::time::Instant, Task<()>)>,
    clearing_unread: bool,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<UiEvent> for AppState {}

impl AppState {
    pub fn new(
        backend: Arc<dyn AppBackend>,
        platform: Arc<dyn Platform>,
        paths: AppPaths,
        cx: &mut Context<Self>,
    ) -> Self {
        // Subscribe before the first status, so nothing is missed in between.
        let events = backend.subscribe();
        let drain = cx.spawn(async move |this, cx| {
            while let Ok(first) = events.recv().await {
                let mut batch = vec![first];
                while batch.len() < MAX_BATCH
                    && let Ok(next) = events.try_recv()
                {
                    batch.push(next);
                }
                if this.update(cx, |this, cx| this.apply(batch, cx)).is_err() {
                    break;
                }
            }
        });
        let poll = cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |this, cx| this.refresh_status(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        });
        let config = backend.config();
        theme::install(Look::from_config(&config), cx);
        let mut this = Self {
            log: cx.new(|_| ChatLog::default()),
            config,
            backend,
            platform,
            paths,
            ready: false,
            capture: CaptureStatus::default(),
            model: None,
            models: Vec::new(),
            devices: DeviceList::default(),
            queue: QueueStatus::default(),
            session: None,
            unread: 0,
            issues: Vec::new(),
            unused: Vec::new(),
            only_defaults: false,
            hidden_unused: Vec::new(),
            problems: Vec::new(),
            hidden: Vec::new(),
            all_notices: false,
            known_notices: 0,
            mcp: McpHttpStatus::default(),
            permissions: Permissions::default(),
            latency_ms: None,
            dropped_before: 0,
            removed_inputs: Vec::new(),
            new_port: None,
            history: 0,
            sheet: None,
            session_title: String::new(),
            toasts: Vec::new(),
            next_toast: 0,
            armed: None,
            clearing_unread: false,
            _tasks: vec![drain, poll],
        };
        this.refresh_devices(cx);
        this.refresh_models(cx);
        this
    }

    // ---- requests ----

    /// Sends a request and hands the answer to `done`. Never blocks.
    pub fn request<T>(
        &mut self,
        request: Request,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<T, ApiError>, &mut Context<Self>) + 'static,
    ) where
        T: TryFrom<Response, Error = ApiError> + 'static,
    {
        let reply = self.backend.request(request);
        cx.spawn(async move |this, cx| {
            let result = answer(reply, cx).await.and_then(T::try_from);
            // The app is quitting when the entity is gone.
            let _ = this.update(cx, |this, cx| done(this, result, cx));
        })
        .detach();
    }

    /// Sends a request whose effect arrives as an event. Only a failure is shown.
    pub fn send(&mut self, request: Request, cx: &mut Context<Self>) {
        let reply = self.backend.request(request);
        cx.spawn(async move |this, cx| {
            if let Err(error) = answer(reply, cx).await {
                let _ = this.update(cx, |this, cx| this.show_error(&error, cx));
            }
        })
        .detach();
    }

    /// Merges `patch` into the configuration.
    pub fn patch(&mut self, patch: Value, cx: &mut Context<Self>) {
        self.update_config(patch, None, cx);
    }

    /// Replaces a whole list. Refused when somebody else changed the configuration meanwhile, so an
    /// edit by an agent is never undone by accident.
    pub fn patch_list(&mut self, patch: Value, cx: &mut Context<Self>) {
        self.update_config(patch, Some(self.config.revision()), cx);
    }

    fn update_config(&mut self, patch: Value, if_revision: Option<u64>, cx: &mut Context<Self>) {
        let Value::Object(patch) = patch else {
            debug_assert!(false, "a patch is an object");
            return;
        };
        let request = UpdateConfig {
            patch,
            if_revision,
            ..Default::default()
        };
        self.send(Request::UpdateConfig(request), cx);
    }

    pub fn edit_channels(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Vec<ChannelConfig>),
    ) {
        let mut channels = self.config.channels.clone();
        edit(&mut channels);
        self.patch_list(json!({ "channels": channels }), cx);
    }

    pub fn patch_channel(&mut self, patch: ChannelPatch, cx: &mut Context<Self>) {
        let input = SetInput {
            channels: vec![patch],
            ..Default::default()
        };
        self.send(Request::SetInput(input), cx);
    }

    pub fn add_channel(&mut self, index: ChannelIndex, cx: &mut Context<Self>) {
        let name = fill(t(cx).channel_n, &[&index.to_string()]);
        self.edit_channels(cx, |channels| {
            if channels.iter().all(|c| c.index != index) {
                channels.push(ChannelConfig::new(index, name));
                channels.sort_by_key(|c| c.index);
            }
        });
    }

    pub fn set_keywords(&mut self, keywords: Value, cx: &mut Context<Self>) {
        self.patch_list(json!({ "alerts": { "keywords": keywords } }), cx);
    }

    pub fn set_vocabulary(&mut self, words: Vec<String>, cx: &mut Context<Self>) {
        self.patch_list(json!({ "transcription": { "vocabulary": words } }), cx);
    }

    pub fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        self.request(Request::ListAudioDevices, cx, |this, result, cx| {
            match result {
                Ok(devices) => this.devices = devices,
                Err(error) => this.show_error(&error, cx),
            }
            cx.notify();
        });
    }

    fn refresh_models(&mut self, cx: &mut Context<Self>) {
        self.request(
            Request::ListModels,
            cx,
            |this, result: Result<ModelList, _>, cx| {
                match result {
                    Ok(list) => this.models = list.models,
                    Err(error) => this.show_error(&error, cx),
                }
                cx.notify();
            },
        );
    }

    fn refresh_status(&mut self, cx: &mut Context<Self>) {
        self.request(Request::GetStatus, cx, |this, result, cx| match result {
            Ok(status) => this.set_status(status, cx),
            // The next poll tries again; a message each second would hide the log.
            Err(error) => tracing::warn!(%error, "status not available"),
        });
    }

    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        let first = !self.ready;
        let changed = first
            || self.capture != status.capture
            || self.model.as_ref() != Some(&status.model)
            || self.queue != status.queue
            || self.session.as_ref() != Some(&status.session)
            || self.unread != status.unread
            || self.issues != status.config_issues
            || self.unused != status.config_unused
            || self.only_defaults != status.config_only_defaults
            || self.problems != status.problems
            || self.mcp != status.mcp_http
            || self.permissions != status.permissions;
        let other_session = self
            .session
            .as_ref()
            .is_none_or(|s| s.id != status.session.id);
        self.ready = true;
        self.capture = status.capture;
        self.model = Some(status.model);
        self.queue = status.queue;
        self.session = Some(status.session);
        self.unread = status.unread;
        self.issues = status.config_issues;
        self.unused = status.config_unused;
        self.only_defaults = status.config_only_defaults;
        self.problems = status.problems;
        self.mcp = status.mcp_http;
        self.permissions = status.permissions;
        self.settle(cx);
        if other_session {
            // The event about it can still come, or was lost.
            self.log.update(cx, |log, cx| log.edit(cx, ChatLog::clear));
            self.load_history(cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// Shows the newest messages of the session from memory at once, then reads the rest of it one time.
    fn load_history(&mut self, cx: &mut Context<Self>) {
        self.history += 1;
        let turn = self.history;
        self.log.update(cx, |log, _| log.expect_history());
        let query = TranscriptQuery {
            limit: Some(PAGE),
            ..Default::default()
        };
        self.request(
            Request::GetTranscript(query),
            cx,
            move |this, result: Result<TranscriptReply, _>, cx| {
                if this.history != turn {
                    return;
                }
                match result {
                    Ok(reply) => this.show_history(reply, cx),
                    // The next request gives the same messages and more.
                    Err(error) => tracing::warn!(%error, "newest messages not available"),
                }
                this.load_session(turn, HISTORY_TRIES, cx);
            },
        );
    }

    fn load_session(&mut self, turn: u64, tries: u32, cx: &mut Context<Self>) {
        self.request(
            Request::GetSessionMessages(SessionMessages::default()),
            cx,
            move |this, result: Result<TranscriptReply, _>, cx| {
                if this.history != turn {
                    return;
                }
                let error = match result {
                    Ok(reply) => {
                        this.show_history(reply, cx);
                        return this.log.update(cx, |log, _| log.history_is_complete());
                    }
                    Err(error) => error,
                };
                // Somebody exports or searches a long session.
                if error.code != ErrorCode::Busy || tries == 0 {
                    this.log.update(cx, |log, _| log.history_is_complete());
                    return this.show_error(&error, cx);
                }
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(HISTORY_RETRY).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.history == turn {
                            this.load_session(turn, tries - 1, cx);
                        }
                    });
                })
                .detach();
            },
        );
    }

    fn show_history(&mut self, reply: TranscriptReply, cx: &mut Context<Self>) {
        if self
            .session
            .as_ref()
            .is_none_or(|s| s.id != reply.session_id)
        {
            return;
        }
        let mut messages = reply.messages;
        messages.retain(|m| m.session_id == reply.session_id);
        self.log
            .update(cx, |log, cx| log.edit(cx, |log| log.load(messages)));
    }

    // ---- events ----

    fn apply(&mut self, batch: Vec<AppEvent>, cx: &mut Context<Self>) {
        let log = self.log.clone();
        log.update(cx, |log, cx| {
            log.edit(cx, |log| {
                batch.iter().flat_map(|event| log.apply(event)).collect()
            })
        });
        for event in batch {
            self.apply_one(event, cx);
        }
        self.settle(cx);
        cx.notify();
    }

    /// After every change that comes from the backend.
    fn settle(&mut self, cx: &mut Context<Self>) {
        if !self.is_behind() {
            self.dropped_before = self.queue.dropped;
        }
        self.tell_new_port(cx);
        self.forget_solved();
    }

    /// Agents that connect over HTTP have the old address. Told when the new one works.
    fn tell_new_port(&mut self, cx: &mut Context<Self>) {
        let Some(port) = self.new_port else {
            return;
        };
        let listening = self.mcp.state == McpHttpState::Listening
            && self.mcp.url.as_deref().and_then(port_of) == Some(port);
        if listening {
            self.new_port = None;
            let s = t(cx);
            let title = fill(s.port_changed, &[&port.to_string()]);
            // Something to do for the user, so it stays longer than "Copied".
            self.show_toast(
                false,
                title,
                Some(s.port_changed_help.into()),
                LONG_TOAST_S,
                cx,
            );
        }
    }

    /// Takes over a configuration and remembers what the user must know about the difference.
    fn set_config(&mut self, config: Arc<Config>, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.config, config);
        match (&old.input.device, &self.config.input.device) {
            (Some(id), None) => {
                self.removed_inputs = vec![id.clone()];
                // Its id can be a new one, after it was found again by its name.
                let open = self.capture.device.iter();
                let open = open.filter(|id| self.devices.inputs.iter().any(|d| d.id == **id));
                self.removed_inputs.extend(open.cloned());
            }
            (_, Some(_)) => self.removed_inputs.clear(),
            (None, None) => {}
        }
        if !self.config.mcp.enabled {
            self.new_port = None;
        } else if old.mcp.enabled && old.mcp.port != self.config.mcp.port {
            self.new_port = Some(self.config.mcp.port);
        }
        let look = Look::from_config(&self.config);
        if look != Look::get(cx) {
            theme::install(look, cx);
            cx.refresh_windows();
        }
        // The list knows which model is the active one.
        self.refresh_models(cx);
        cx.emit(UiEvent::ConfigChanged);
    }

    /// The list of all problems closes when one is solved and few are left, and does not open again
    /// by itself.
    fn forget_solved(&mut self) {
        let count = self.notices().len();
        if count == 0 || (count < self.known_notices && count <= MAX_BANDS) {
            self.all_notices = false;
        }
        self.known_notices = count;
    }

    fn apply_one(&mut self, event: AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::SpeechStarted { .. }
            | AppEvent::SpeechEnded { .. }
            | AppEvent::Transcribing { .. }
            | AppEvent::SegmentDropped { .. }
            | AppEvent::MessageUpdated(_)
            // The capture status and the marker in the log tell the same.
            | AppEvent::DeviceLost { .. }
            | AppEvent::DeviceRecovered { .. } => {}
            AppEvent::Message { message, .. } => {
                if message.latency_ms.is_some() {
                    self.latency_ms = message.latency_ms;
                }
                if let Some(session) = &mut self.session
                    && session.id == message.session_id
                {
                    session.message_count += 1;
                }
            }
            AppEvent::CaptureChanged(capture) => self.capture = capture,
            AppEvent::QueueChanged(queue) => self.queue = queue,
            AppEvent::ProblemsChanged(problems) => self.problems = problems,
            AppEvent::ModelChanged(info) => self.set_model(info),
            AppEvent::DownloadProgress {
                id,
                done_bytes,
                total_bytes,
            } => {
                let progress = (total_bytes > 0).then_some(done_bytes as f32 / total_bytes as f32);
                if let Some(info) = self.models.iter_mut().find(|m| m.id == id) {
                    info.state = ModelState::Downloading;
                    info.progress = progress;
                }
                if let Some(model) = self.model.as_mut().filter(|m| m.id == id) {
                    model.state = ModelState::Downloading;
                    model.progress = progress;
                }
            }
            AppEvent::ConfigChanged { config, .. } => self.set_config(config, cx),
            AppEvent::ConfigInvalid(issues) => self.issues = issues,
            AppEvent::ConfigFileState {
                unused,
                only_defaults,
            } => {
                self.unused = unused;
                self.only_defaults = only_defaults;
            }
            AppEvent::SessionChanged(session) => {
                if self.session.as_ref().is_some_and(|s| s.id != session.id) {
                    // An answer about the session before is no longer wanted.
                    self.history += 1;
                    self.log.update(cx, |log, cx| log.edit(cx, ChatLog::clear));
                }
                self.session = Some(session);
            }
            AppEvent::UnreadChanged(unread) => self.unread = unread,
            AppEvent::Alert(alert) => cx.emit(UiEvent::Alert(alert)),
            AppEvent::McpHttpChanged(mcp) => self.mcp = mcp,
            AppEvent::ShowWindow => cx.emit(UiEvent::ShowWindow),
            // A lasting problem has its band, which says the same for as long as it matters.
            AppEvent::Error(error) if self.problems.iter().any(|p| p.error == error) => {}
            AppEvent::Error(error) => self.show_error(&error, cx),
            AppEvent::Lagged { missed } => {
                tracing::warn!(missed, "the interface was too slow and reads the state again");
                self.log
                    .update(cx, |log, cx| log.edit(cx, ChatLog::drop_pending));
                let config = self.backend.config();
                self.set_config(config, cx);
                self.load_history(cx);
                self.refresh_status(cx);
            }
        }
    }

    fn set_model(&mut self, info: ModelInfo) {
        if let Some(model) = self.model.as_mut().filter(|m| m.id == info.id) {
            model.state = info.state;
            model.progress = info.progress;
            model.error = info.error.clone();
        }
        match self.models.iter_mut().find(|m| m.id == info.id) {
            Some(known) => *known = info,
            None => self.models.push(info),
        }
    }

    // ---- actions ----

    pub fn is_armed(&self, action: &Confirm) -> bool {
        self.armed
            .as_ref()
            .is_some_and(|(armed, ..)| armed == action)
    }

    /// First tap: arms the action for a few seconds and returns false. Second tap: true.
    pub fn confirm(&mut self, action: Confirm, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        if let Some((_, since, _)) = self.armed.as_ref().filter(|(armed, ..)| *armed == action) {
            if now.duration_since(*since) < CONFIRM_REST {
                return false;
            }
            self.armed = None;
            cx.notify();
            return true;
        }
        let disarm = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONFIRM_WINDOW).await;
            let _ = this.update(cx, |this, cx| {
                this.armed = None;
                cx.notify();
            });
        });
        self.armed = Some((action, now, disarm));
        cx.notify();
        false
    }

    /// Starts at once. Stopping needs a second tap.
    pub fn toggle_capture(&mut self, cx: &mut Context<Self>) {
        if self.capture.state.is_active() {
            if self.confirm(Confirm::StopCapture, cx) {
                self.send(Request::StopCapture, cx);
            }
        } else if !self.has_input() {
            self.open(Sheet::Settings(Tab::Input), cx);
        } else {
            self.send(Request::StartCapture, cx);
        }
    }

    pub fn toggle_muted(&mut self, cx: &mut Context<Self>) {
        let muted = !self.config.alerts.muted;
        self.request(
            Request::SetAlertsMuted(SetAlertsMuted { muted }),
            cx,
            move |this, result: Result<UpdateReply, _>, cx| match result {
                Ok(reply) => this.tell_muted(muted, &reply, cx),
                Err(error) => this.show_error(&error, cx),
            },
        );
    }

    /// What stays on while the alerts are muted, and whether the file knows about it.
    fn tell_muted(&mut self, muted: bool, reply: &UpdateReply, cx: &mut Context<Self>) {
        let s = t(cx);
        let not_saved = if self.issues.is_empty() {
            let mut warnings = reply.warnings.iter();
            let warning = warnings.find(|w| w.starts_with("alerts.muted"));
            warning.map(|w| SharedString::from(w.clone()))
        } else {
            Some(s.muted_not_saved.into())
        };
        if !muted {
            if let Some(detail) = not_saved {
                self.toast(s.unmuted, Some(detail), cx);
            }
            return;
        }
        let title = if self.config.alerts.visual {
            s.muted_title
        } else {
            s.muted_no_flash
        };
        let detail = not_saved.unwrap_or_else(|| s.muted_body.into());
        self.toast(title, Some(detail), cx);
    }

    /// Writes the settings in use to `config.toml`. The backend keeps the broken file as a copy.
    pub fn restore_config(&mut self, cx: &mut Context<Self>) {
        // It would replace the work of the user with a file of built-in defaults.
        if self.only_defaults || !self.confirm(Confirm::RestoreConfig, cx) {
            return;
        }
        self.request(
            Request::RestoreConfigFile,
            cx,
            |this, result: Result<UpdateReply, _>, cx| match result {
                Ok(reply) => {
                    let s = t(cx);
                    let copy = reply.backup.as_deref().map(|path| {
                        let name = path.file_name().unwrap_or(path.as_os_str());
                        fill(s.config_backup, &[&name.to_string_lossy()]).into()
                    });
                    this.toast(s.config_restored, copy, cx);
                }
                Err(error) => this.show_error(&error, cx),
            },
        );
    }

    /// `steps` of 10 percent.
    pub fn change_text_size(&mut self, steps: f64, cx: &mut Context<Self>) {
        let now = theme::clamp_scale(self.config.ui.font_scale);
        let next = theme::clamp_scale(((now * 10.).round() + steps) / 10.);
        if next != self.config.ui.font_scale {
            self.patch(json!({ "ui": { "font_scale": next } }), cx);
        }
    }

    pub fn toggle_overlay(&mut self, cx: &mut Context<Self>) {
        let on = !self.config.ui.compact_overlay;
        self.patch(json!({ "ui": { "compact_overlay": on } }), cx);
    }

    pub fn open(&mut self, sheet: Sheet, cx: &mut Context<Self>) {
        if matches!(sheet, Sheet::Settings(_)) && self.sheet.is_none() {
            self.refresh_devices(cx);
        }
        self.sheet = Some(sheet);
        cx.notify();
    }

    /// Something else is drawn where the log would be.
    pub fn log_is_covered(&self) -> bool {
        self.sheet.is_some() || (self.all_notices && !self.notices().is_empty())
    }

    /// A problem has a band in a low window, or there are more channels than fit in one row. Then
    /// everything beside the log takes less room.
    pub fn needs_room(&self, window: gpui::Size<gpui::Pixels>, cx: &gpui::App) -> bool {
        theme::is_low(window.height, cx)
            && (Strip::rows(self.config.channels.len(), window.width) > 1
                || !self.notices().is_empty())
    }

    pub fn show_all_notices(&mut self, all: bool, cx: &mut Context<Self>) {
        self.all_notices = all;
        cx.notify();
    }

    pub fn problem(&self, kind: ProblemKind) -> Option<&Problem> {
        self.problems.iter().find(|p| p.kind == kind)
    }

    /// Takes the notice about unused parts of the file off the screen, until they are other ones.
    pub fn hide_unused(&mut self, cx: &mut Context<Self>) {
        self.hidden_unused.clone_from(&self.unused);
        cx.notify();
    }

    /// Takes a problem off the screen until it goes away and comes back.
    pub fn hide_problem(&mut self, kind: ProblemKind, cx: &mut Context<Self>) {
        if let Some(since) = self.problem(kind).map(|p| p.since) {
            self.hidden.retain(|(hidden, _)| *hidden != kind);
            self.hidden.push((kind, since));
            cx.notify();
        }
    }

    /// The text is so late that the log does not show what happens now.
    pub fn is_behind(&self) -> bool {
        self.problem(ProblemKind::TranscriptionBehind).is_some()
            || self.queue.oldest_wait_ms > BEHIND_AFTER_MS
    }

    /// Speech is being lost because the transcription is behind.
    pub fn is_dropping(&self) -> bool {
        self.is_behind() && self.queue.dropped > self.dropped_before
    }

    /// The user wants to hear something, also when nothing can start.
    fn wants_capture(&self) -> bool {
        self.capture.state.is_active()
            || self.problem(ProblemKind::Capture).is_some()
            || self.problem(ProblemKind::NoInputDevice).is_some()
    }

    /// Whether a notice takes the place of the capture state in the floating window. The rule and the
    /// table are at [`Notice::weight`].
    pub fn replaces_state(&self, notice: Notice) -> bool {
        self.wants_capture()
            && match notice.weight() {
                Weight::Replaces => true,
                Weight::WithoutModel => self.model.as_ref().is_none_or(|m| m.loaded_id.is_none()),
                Weight::WhileDropping => self.is_dropping(),
                Weight::Mark => false,
            }
    }

    /// Chooses the input. A device that disappeared meanwhile needs another tap, because it would stop
    /// the audio of a running show.
    pub fn choose_input(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        let force = self.is_armed(&Confirm::ForceDevice(id.clone()));
        if force && !self.confirm(Confirm::ForceDevice(id.clone()), cx) {
            return;
        }
        let input = SetInput {
            device: Some(id.clone()),
            device_name: Some(name),
            force,
            ..Default::default()
        };
        self.request(
            Request::SetInput(input),
            cx,
            move |this, result: Result<UpdateReply, _>, cx| match result {
                Err(error) if error.code == ErrorCode::DeviceNotFound && !force => {
                    this.confirm(Confirm::ForceDevice(id), cx);
                }
                Err(error) => this.show_error(&error, cx),
                Ok(_) => {}
            },
        );
    }

    /// Closes the sheet, or goes back to the settings it was opened from.
    pub fn close_sheet(&mut self, cx: &mut Context<Self>) {
        self.sheet = match self.sheet {
            Some(Sheet::Channel(_, Some(tab))) => Some(Sheet::Settings(tab)),
            _ => None,
        };
        cx.notify();
    }

    pub fn set_filter(&mut self, filter: Option<ChannelIndex>, cx: &mut Context<Self>) {
        self.log
            .update(cx, |log, cx| log.edit(cx, |log| log.set_filter(filter)));
        cx.notify();
    }

    pub fn flag(&mut self, id: MessageId, flagged: bool, cx: &mut Context<Self>) {
        self.send(Request::FlagMessage(FlagMessage { id, flagged }), cx);
    }

    /// The user looks at the newest messages.
    pub fn seen(&mut self, cx: &mut Context<Self>) {
        if self.unread == 0 || self.clearing_unread {
            return;
        }
        self.clearing_unread = true;
        let reply = self.backend.request(Request::ClearUnread);
        cx.spawn(async move |this, cx| {
            let result = answer(reply, cx).await;
            let _ = this.update(cx, |this, _| {
                this.clearing_unread = false;
                match result {
                    Ok(_) => this.unread = 0,
                    Err(error) => tracing::warn!(%error, "unread count not cleared"),
                }
            });
        })
        .detach();
    }

    pub fn download(&mut self, model: String, cx: &mut Context<Self>) {
        self.model_request(Request::DownloadModel(ModelRef { model }), cx);
    }

    pub fn cancel_download(&mut self, model: String, cx: &mut Context<Self>) {
        self.model_request(Request::CancelDownload(ModelRef { model }), cx);
    }

    fn model_request(&mut self, request: Request, cx: &mut Context<Self>) {
        self.request(request, cx, |this, result, cx| {
            match result {
                Ok(info) => this.set_model(info),
                Err(error) => this.show_error(&error, cx),
            }
            cx.notify();
        });
    }

    pub fn test_alert(&mut self, keyword: bool, cx: &mut Context<Self>) {
        self.send(Request::TestAlert(TestAlert { keyword }), cx);
    }

    pub fn request_permission(&mut self, permission: PermissionKind, cx: &mut Context<Self>) {
        self.send(
            Request::RequestPermission(RequestPermission { permission }),
            cx,
        );
    }

    pub fn open_folder(&mut self, folder: Folder, cx: &mut Context<Self>) {
        self.send(Request::OpenFolder(OpenFolder { folder }), cx);
    }

    pub fn new_session(&mut self, title: Option<String>, cx: &mut Context<Self>) {
        self.request(
            Request::NewSession(NewSession { title }),
            cx,
            |this, result: Result<SessionMeta, _>, cx| match result {
                Ok(_) => this.toast(t(cx).session_started, None, cx),
                Err(error) => this.show_error(&error, cx),
            },
        );
    }

    pub fn export(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        let request = Request::ExportSession(ExportSession {
            session_id: None,
            format,
        });
        self.request(
            request,
            cx,
            |this, result: Result<ExportReply, _>, cx| match result {
                Ok(reply) => {
                    let name = reply.path.file_name().unwrap_or(reply.path.as_os_str());
                    let count = reply.message_count.to_string();
                    let title = fill(t(cx).exported, &[&count, &name.to_string_lossy()]);
                    let folder = reply.path.parent().map(|p| p.display().to_string());
                    this.toast(title, folder.map(Into::into), cx);
                }
                Err(error) => this.show_error(&error, cx),
            },
        );
    }

    pub fn copy_text(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast(t(cx).copied, None, cx);
    }

    /// The token is beside `config.toml`. It goes to the clipboard and is never drawn.
    pub fn copy_token(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.request(Request::GetConfig);
        cx.spawn(async move |this, cx| {
            let read = async {
                let reply = ConfigReply::try_from(answer(reply, cx).await?)?;
                let path = reply.mcp_token_file;
                cx.background_spawn(async move { std::fs::read_to_string(path) })
                    .await
                    .map_err(|error| ApiError::new(ErrorCode::NotFound, error.to_string()))
            };
            let result = read.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(token) if !token.trim().is_empty() => {
                    cx.write_to_clipboard(ClipboardItem::new_string(token.trim().to_owned()));
                    this.toast(t(cx).token_copied, None, cx);
                }
                Ok(_) => this.push_toast(true, t(cx).token_missing, None, cx),
                Err(error) => {
                    let detail = Some(error.message.into());
                    this.push_toast(true, t(cx).token_missing, detail, cx);
                }
            });
        })
        .detach();
    }

    /// Registers the bridge over the private socket, so the text contains no secret.
    pub fn copy_command(&mut self, cx: &mut Context<Self>) {
        let program = std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "opencomm".into());
        if is_temporary_place(&program, on_read_only_disk(&program)) {
            let s = t(cx);
            return self.push_toast(true, s.move_app_title, Some(s.move_app_body.into()), cx);
        }
        cx.write_to_clipboard(ClipboardItem::new_string(registration(&program)));
        self.toast(t(cx).command_copied, None, cx);
    }

    // ---- toasts ----

    pub fn toast(
        &mut self,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.push_toast(false, title, detail, cx);
    }

    pub fn show_error(&mut self, error: &ApiError, cx: &mut Context<Self>) {
        tracing::warn!(code = %error.code, %error, "shown to the user");
        let s = t(cx);
        let detail = i18n::explain(error, s);
        let title = i18n::error_title(error.code, s);
        self.push_toast(true, title, Some(detail.into()), cx);
    }

    pub fn push_toast(
        &mut self,
        error: bool,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let seconds = if error { LONG_TOAST_S } else { 4 };
        self.show_toast(error, title, detail, seconds, cx);
    }

    fn show_toast(
        &mut self,
        error: bool,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        seconds: u64,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_toast;
        self.next_toast += 1;
        let toast = Toast {
            id,
            error,
            title: title.into(),
            detail,
        };
        // The same problem again replaces the old message instead of filling the screen.
        self.toasts
            .retain(|t| (&t.title, &t.detail) != (&toast.title, &toast.detail));
        self.toasts.push(toast);
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(seconds))
                .await;
            let _ = this.update(cx, |this, cx| this.dismiss_toast(id, cx));
        })
        .detach();
        cx.notify();
    }

    pub fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        self.toasts.retain(|t| t.id != id);
        cx.notify();
    }

    // ---- questions ----

    /// False until the user has chosen a device. An audio file from the command line also counts.
    pub fn has_input(&self) -> bool {
        if self.config.input.device.is_some() {
            return true;
        }
        // The capture goes on naming a device that was taken out of the configuration.
        let gone = |id: &String| self.removed_inputs.contains(id);
        self.problem(ProblemKind::NoInputDevice).is_none()
            && self.capture.device.as_ref().is_some_and(|id| !gone(id))
    }

    /// Capture is on, but no channel is: nothing can become text.
    pub fn is_deaf(&self) -> bool {
        self.capture.state.is_active() && self.config.enabled_channels().next().is_none()
    }

    /// The configured model in the list of models.
    pub fn model_info(&self) -> Option<&ModelInfo> {
        let id = &self.model.as_ref()?.id;
        self.models.iter().find(|m| m.id == *id)
    }

    pub fn notices(&self) -> Vec<Notice> {
        if !self.ready {
            return Vec::new();
        }
        let mut notices = Vec::new();
        match self.permissions.microphone {
            PermissionState::Denied => notices.push(Notice::MicrophoneDenied),
            PermissionState::Restricted => notices.push(Notice::MicrophoneRestricted),
            _ => {}
        }
        let microphone = notices.is_empty();
        if !self.issues.is_empty() {
            notices.push(Notice::ConfigInvalid);
        }
        if !self.unused.is_empty() && self.unused != self.hidden_unused {
            notices.push(Notice::ConfigUnused);
        }
        let stuck = self.problem(ProblemKind::AudioDriver).is_some();
        let lost = self.capture.state == CaptureState::Reconnecting
            || self.problem(ProblemKind::InputDevice).is_some();
        if !self.has_input() {
            let wanted = self.capture.state.is_active()
                || self.problem(ProblemKind::NoInputDevice).is_some();
            notices.push(if wanted {
                Notice::NoInput
            } else {
                Notice::ChooseInput
            });
        } else {
            if lost && !stuck {
                notices.push(Notice::DeviceLost);
            }
            if self.is_deaf() {
                notices.push(Notice::NoChannelOn);
            } else if !lost && !stuck && self.config.enabled_channels().next().is_none() {
                notices.push(Notice::ChooseChannels);
            }
        }
        let model = match self.model.as_ref().map(|m| m.state) {
            Some(ModelState::NotDownloaded) => Some(Notice::ModelMissing),
            Some(ModelState::Downloading) => Some(Notice::ModelDownloading),
            Some(ModelState::Loading) => Some(Notice::ModelLoading),
            Some(ModelState::Failed) => Some(Notice::ModelFailed),
            Some(ModelState::Downloaded | ModelState::Ready) | None => None,
        };
        notices.extend(model);
        for problem in &self.problems {
            // The same thing is never shown twice.
            let told = match problem.kind {
                // The capture state has a notice, and so has everything that is not chosen yet.
                ProblemKind::InputDevice | ProblemKind::NoInputDevice | ProblemKind::NoChannels => {
                    true
                }
                ProblemKind::Capture => !microphone || lost || stuck || !self.has_input(),
                ProblemKind::Model => model.is_some(),
                ProblemKind::Download => model == Some(Notice::ModelFailed),
                _ => false,
            };
            if !told && !self.hidden.contains(&(problem.kind, problem.since)) {
                notices.push(Notice::Problem(problem.kind));
            }
        }
        notices.sort_by_key(|notice| notice.urgency());
        notices
    }
}

/// The port in the address of the MCP server, for example `http://127.0.0.1:4100/mcp`.
fn port_of(url: &str) -> Option<u16> {
    let (_, rest) = url.split_once("://")?;
    let host = rest.split('/').next()?;
    host.rsplit_once(':')?.1.parse().ok()
}

/// Waits a little longer than the controller waits for the audio system, so that its own explanation
/// arrives first.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(12);

/// A controller that hangs must give an error message and not a button without effect.
async fn answer(reply: PendingReply, cx: &AsyncApp) -> ApiResult {
    let timer = cx.background_executor().timer(ANSWER_TIMEOUT);
    reply.wait_or(timer).await
}

/// The entry that most MCP clients accept in their configuration. JSON, because it needs no shell and
/// carries every path unchanged.
fn registration(program: &str) -> String {
    let entry = json!({ "mcpServers": { "opencomm": { "command": program, "args": ["mcp"] } } });
    format!("{entry:#}")
}

/// macOS runs a downloaded app that nobody has moved from a random folder, and a disk image goes away.
/// A path into them stops working later.
fn is_temporary_place(program: &str, read_only: bool) -> bool {
    // An external disk with apps is under /Volumes too, but it can be written.
    program.contains("/AppTranslocation/") || (program.starts_with("/Volumes/") && read_only)
}

fn on_read_only_disk(program: &str) -> bool {
    let Ok(path) = std::ffi::CString::new(program) else {
        return false;
    };
    // SAFETY: `path` ends with a zero, and a zeroed statvfs is valid for the call to fill.
    unsafe {
        let mut disk: libc::statvfs = std::mem::zeroed();
        libc::statvfs(path.as_ptr(), &mut disk) == 0 && disk.f_flag & libc::ST_RDONLY != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registration_survives_odd_paths() {
        let path = r#"/Applications/Open "Comm's\ñ.app/opencomm"#;
        let entry: Value = serde_json::from_str(&registration(path)).unwrap();
        assert_eq!(entry["mcpServers"]["opencomm"]["command"], path);
        assert_eq!(entry["mcpServers"]["opencomm"]["args"], json!(["mcp"]));
    }

    #[test]
    fn a_path_that_will_not_last_is_known() {
        let translocated =
            "/private/var/folders/x/T/AppTranslocation/5F-1/d/OpenComm.app/Contents/MacOS/opencomm";
        assert!(is_temporary_place(translocated, false));
        let mounted = "/Volumes/OpenComm/OpenComm.app/Contents/MacOS/opencomm";
        assert!(is_temporary_place(mounted, true));
        assert!(!is_temporary_place(mounted, false), "an external disk");
        let installed = "/Applications/OpenComm.app/Contents/MacOS/opencomm";
        assert!(!is_temporary_place(installed, true));
        assert!(!on_read_only_disk("/tmp"));
        assert!(!on_read_only_disk("/no/such/file"));
    }
}
