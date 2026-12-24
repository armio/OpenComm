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
use gpui::{
    AppContext as _, AsyncApp, ClipboardItem, Context, Entity, EventEmitter, SharedString, Task,
};
use opencomm_core::{
    api::{
        ApiError, ApiResult, ChannelPatch, ConfigReply, DeviceList, ErrorCode, ExportFormat,
        ExportReply, ExportSession, FlagMessage, Folder, ModelInfo, ModelList, ModelRef,
        NewSession, OpenFolder, PermissionKind, Request, RequestPermission, Response,
        SetAlertsMuted, SetInput, TestAlert, TranscriptQuery, TranscriptReply, UpdateConfig,
    },
    backend::{AppBackend, PendingReply},
    config::{ChannelConfig, Config, ConfigIssue},
    events::{Alert, AppEvent},
    model::{ChannelIndex, MessageId, SessionMeta},
    status::{
        CaptureState, CaptureStatus, McpHttpStatus, ModelState, ModelStatus, PermissionState,
        Permissions, QueueStatus, Status,
    },
    traits::Platform,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// The first tap of a confirmed action counts for this long.
pub const CONFIRM_WINDOW: Duration = Duration::from_secs(4);
/// A second tap sooner than this is a bouncing finger, not a decision.
pub const CONFIRM_REST: Duration = Duration::from_millis(300);
const POLL: Duration = Duration::from_secs(1);
const MAX_BATCH: usize = 256;
/// Messages read back when the window opens, in pages of the largest size the API allows.
const HISTORY: u64 = 5_000;
const PAGE: u32 = opencomm_core::api::MAX_TRANSCRIPT_LIMIT;

/// Actions that need two deliberate taps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    StopCapture,
    SwitchDevice(String),
    UseOutput(String),
    RemoveChannel(ChannelIndex),
    RemoveKeyword(String),
    RemoveWord(String),
    NewSession,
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

/// What the main window asks the user to solve, most urgent first.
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
}

pub struct AppState {
    pub backend: Arc<dyn AppBackend>,
    pub platform: Arc<dyn Platform>,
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
    pub mcp: McpHttpStatus,
    pub permissions: Permissions,
    pub latency_ms: Option<u32>,
    pub sheet: Option<Sheet>,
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
            ready: false,
            capture: CaptureStatus::default(),
            model: None,
            models: Vec::new(),
            devices: DeviceList::default(),
            queue: QueueStatus::default(),
            session: None,
            unread: 0,
            issues: Vec::new(),
            mcp: McpHttpStatus::default(),
            permissions: Permissions::default(),
            latency_ms: None,
            sheet: None,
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
    fn patch_list(&mut self, patch: Value, cx: &mut Context<Self>) {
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
        self.mcp = status.mcp_http;
        self.permissions = status.permissions;
        if other_session {
            self.load_history(status.last_message_id.saturating_sub(HISTORY), cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// Reads stored messages of the current session, page by page.
    fn load_history(&mut self, since: MessageId, cx: &mut Context<Self>) {
        let query = TranscriptQuery {
            since_id: Some(since),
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
                    this.load_history(reply.next_since_id, cx);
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
        cx.notify();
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
            AppEvent::Error(error) => self.show_error(&error, cx),
            AppEvent::Lagged { missed } => {
                tracing::warn!(missed, "the interface was too slow and reads the state again");
                let last = self.log.update(cx, |log, cx| {
                    log.edit(cx, ChatLog::drop_pending);
                    log.last_id()
                });
                self.config = self.backend.config();
                theme::install(Look::from_config(&self.config), cx);
                self.load_history(last, cx);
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
        self.send(Request::SetAlertsMuted(SetAlertsMuted { muted }), cx);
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

    /// Registers the bridge over the private socket, so the command contains no secret.
    pub fn copy_command(&mut self, cx: &mut Context<Self>) {
        let program = std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "opencomm".into());
        cx.write_to_clipboard(ClipboardItem::new_string(registration_command(&program)));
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
        let detail = match error.issues.first() {
            Some(issue) => issue.to_string(),
            None => error.message.clone(),
        };
        let title = i18n::error_title(error.code, t(cx));
        self.push_toast(true, title, Some(detail.into()), cx);
    }

    fn push_toast(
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
        if !self.issues.is_empty() {
            notices.push(Notice::ConfigInvalid);
        }
        if !self.has_input() {
            notices.push(Notice::ChooseInput);
        } else if self.capture.state == CaptureState::Reconnecting {
            notices.push(Notice::DeviceLost);
        } else if self.config.enabled_channels().next().is_none() {
            notices.push(Notice::ChooseChannels);
        }
        match self.model.as_ref().map(|m| m.state) {
            Some(ModelState::NotDownloaded) => notices.push(Notice::ModelMissing),
            Some(ModelState::Downloading) => notices.push(Notice::ModelDownloading),
            Some(ModelState::Loading) => notices.push(Notice::ModelLoading),
            Some(ModelState::Failed) => notices.push(Notice::ModelFailed),
            Some(ModelState::Downloaded | ModelState::Ready) | None => {}
        }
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

fn registration_command(program: &str) -> String {
    let quoted = program.replace('\'', r"'\''");
    format!("claude mcp add --scope user opencomm -- '{quoted}' mcp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registration_command_survives_odd_paths() {
        assert_eq!(
            registration_command("/Applications/Open Comm's.app/opencomm"),
            r"claude mcp add --scope user opencomm -- '/Applications/Open Comm'\''s.app/opencomm' mcp"
        );
    }
}
