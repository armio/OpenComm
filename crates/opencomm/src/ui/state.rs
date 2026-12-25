//! What the interface knows about the app. It lives longer than any window.
//!
//! One task drains the backend events in batches; every request runs in the background and answers
//! into this entity. Settings are never kept here: the interface sends a patch and shows what
//! `ConfigChanged` brings.

use super::{
    i18n::{self, fill, t},
    log::ChatLog,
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
        SetAlertsMuted, SetInput, TestAlert, TranscriptQuery, TranscriptReply, UpdateConfig,
        UpdateReply,
    },
    backend::{AppBackend, PendingReply},
    config::{ChannelConfig, Config, ConfigIssue},
    events::{Alert, AppEvent},
    model::{ChannelIndex, MessageId, SessionMeta},
    paths::AppPaths,
    status::{
        BEHIND_AFTER_MS, CaptureState, CaptureStatus, McpHttpStatus, ModelState, ModelStatus,
        PermissionState, Permissions, Problem, ProblemKind, QueueStatus, Status,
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
/// Speech can begin a little before the session that it is saved in.
const BEFORE_SESSION_MS: i64 = 5 * 60 * 1000;
/// Stored messages are read in pages of the largest size the API allows.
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
    ChooseInput,
    DeviceLost,
    ChooseChannels,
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
            Self::Problem(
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
        }
    }

    /// The app works without solving it, so the user may take it off the screen.
    pub fn can_hide(self) -> bool {
        matches!(
            self,
            Self::Problem(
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
            problems: Vec::new(),
            hidden: Vec::new(),
            all_notices: false,
            known_notices: 0,
            mcp: McpHttpStatus::default(),
            permissions: Permissions::default(),
            latency_ms: None,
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
        self.problems = status.problems;
        self.mcp = status.mcp_http;
        self.permissions = status.permissions;
        self.forget_solved();
        if other_session {
            // From its start and by time: ids can jump, so an id minus a count means nothing.
            let start = self.session.as_ref().map(|s| s.started_at);
            let start = start.map(|start| start.timestamp_millis() - BEFORE_SESSION_MS);
            self.load_history(0, start, cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// Reads stored messages of the current session, page by page.
    fn load_history(&mut self, since: MessageId, since_ms: Option<i64>, cx: &mut Context<Self>) {
        let query = TranscriptQuery {
            since_id: Some(since),
            since_ms,
            limit: Some(PAGE),
            ..Default::default()
        };
        self.request(
            Request::GetTranscript(query),
            cx,
            move |this, result: Result<TranscriptReply, _>, cx| {
                let reply = match result {
                    Ok(reply) => reply,
                    Err(error) => return this.show_error(&error, cx),
                };
                let mut messages = reply.messages;
                messages.retain(|m| m.session_id == reply.session_id);
                this.log
                    .update(cx, |log, cx| log.edit(cx, |log| log.load(messages)));
                if reply.has_more && reply.next_since_id > since {
                    this.load_history(reply.next_since_id, since_ms, cx);
                }
            },
        );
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
        self.forget_solved();
        cx.notify();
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
            AppEvent::ConfigChanged { config, .. } => {
                let look = Look::from_config(&config);
                self.config = config;
                if look != Look::get(cx) {
                    theme::install(look, cx);
                    cx.refresh_windows();
                }
                // The list knows which model is the active one.
                self.refresh_models(cx);
                cx.emit(UiEvent::ConfigChanged);
            }
            AppEvent::ConfigInvalid(issues) => self.issues = issues,
            AppEvent::SessionChanged(session) => {
                if self.session.as_ref().is_some_and(|s| s.id != session.id) {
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
                let last = self.log.update(cx, |log, cx| {
                    log.edit(cx, ChatLog::drop_pending);
                    log.last_id()
                });
                self.config = self.backend.config();
                theme::install(Look::from_config(&self.config), cx);
                self.load_history(last, None, cx);
                self.refresh_status(cx);
                self.refresh_models(cx);
                cx.emit(UiEvent::ConfigChanged);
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
        if !self.confirm(Confirm::RestoreConfig, cx) {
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

    pub fn show_all_notices(&mut self, all: bool, cx: &mut Context<Self>) {
        self.all_notices = all;
        cx.notify();
    }

    pub fn problem(&self, kind: ProblemKind) -> Option<&Problem> {
        self.problems.iter().find(|p| p.kind == kind)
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
        let seconds = if error { 10 } else { 4 };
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
        self.config.input.device.is_some() || self.capture.device.is_some()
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
        let stuck = self.problem(ProblemKind::AudioDriver).is_some();
        let lost = self.capture.state == CaptureState::Reconnecting
            || self.problem(ProblemKind::InputDevice).is_some();
        if !self.has_input() {
            notices.push(Notice::ChooseInput);
        } else if lost && !stuck {
            notices.push(Notice::DeviceLost);
        } else if self.config.enabled_channels().next().is_none() {
            notices.push(Notice::ChooseChannels);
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
