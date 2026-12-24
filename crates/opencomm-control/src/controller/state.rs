//! What the controller thread owns, and what it does with each input.

use super::{
    ControllerError, ControllerParts, Inbox, InboxSender, Input, MAX_FILE_THREADS, REQUEST_TIMEOUT,
    Source, alerts::Throttle, closing,
};
use crate::replies;
use chrono::{DateTime, Utc};
use opencomm_core::{
    APP_NAME, APP_VERSION,
    api::{
        Ack, ApiError, ApiResult, ConfigSchemaReply, DeviceList, ErrorCode, Folder, ModelInfo,
        ModelList, PermissionKind, Request, Response, SessionList,
    },
    backend::{EventBus, ReplySender},
    config::{self, Config, ConfigChange, ConfigStore, ConfigStoreError, ReloadOutcome},
    events::{Alert, AlertLevel, AppEvent, CaptureEvent, DropReason, EngineEvent, ModelEvent},
    model::{ChannelIndex, Message, MessageId, MessageKind, NewMessage, SystemMarker, UtteranceId},
    paths::AppPaths,
    session::{SessionLog, SessionLogOptions, SessionReader},
    status::{
        CaptureState, CaptureStatus, ChannelStatus, McpHttpStatus, ModelState, ModelStatus,
        PermissionState, Permissions, Status,
    },
    text::{KeywordMatcher, guess_language},
    traits::{
        AlertTone, AppWindow, AudioError, CaptureRequest, EngineSettings, KeepAwake, ModelSpec,
        Notification, SettingsPane,
    },
};
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::sync::watch;

const NOTIFICATION_GROUP: &str = "messages";
/// Callers that may wait for one device list.
const MAX_DEVICE_WAITERS: usize = 16;
/// A computer that is constantly too slow gives one marker in this time, not one per second.
const OVERRUN_MARKER_GAP: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Overrun {
    lost_ms: u32,
    last_marker: Option<Instant>,
}

pub(super) struct Controller {
    parts: ControllerParts,
    inbox: InboxSender,
    bus: Arc<EventBus>,
    store: ConfigStore,
    log: SessionLog,
    /// Holds the log when the sessions folder cannot be used.
    _temporary_log: Option<TempDir>,
    config_tx: watch::Sender<Arc<Config>>,
    last_id_tx: watch::Sender<MessageId>,

    keywords: KeywordMatcher,
    throttle: Throttle,
    unread: u32,
    problems: Vec<(Source, ApiError)>,
    mcp_http: McpHttpStatus,
    /// Who waits for the list of devices, and since when.
    device_waiters: Vec<(Instant, ReplySender)>,
    /// A thread asks the audio system for its devices.
    listing_devices: bool,
    file_threads: Arc<AtomicUsize>,

    /// The user wants capture, whatever the device does.
    capture_wanted: bool,
    /// Capture starts when the user has answered the system question.
    waiting_for_permission: bool,
    /// The audio file starts when the model is loaded.
    start_with_model: bool,
    /// "Capture started" is in the log, "stopped" is not yet.
    capture_announced: bool,
    keep_awake: KeepAwake,
    overrun: Overrun,

    /// Model in memory.
    loaded_model: Option<String>,
    /// The model and the threads of the last load that did not fail.
    requested_model: Option<(String, u16)>,
    /// `Loading` and `Failed`, which only the engine knows.
    engine_models: BTreeMap<String, (ModelState, Option<String>)>,
}

fn open_log(
    paths: &AppPaths,
    config: &Config,
) -> Result<(SessionLog, Option<TempDir>, Option<ApiError>), ControllerError> {
    let options = SessionLogOptions {
        formats: config.logging.formats.clone(),
        ..Default::default()
    };
    let error = match SessionLog::open(paths, options.clone(), Utc::now()) {
        Ok(log) => return Ok((log, None, None)),
        Err(error) => ApiError::from(error),
    };
    tracing::error!("the session log cannot be used: {error}");
    let error = error.hint(
        "messages are lost when the app closes: free some disk space or repair the folder, then restart",
    );
    let fallback = tempfile::tempdir()?;
    let paths = AppPaths::under(fallback.path());
    paths.create()?;
    let log = SessionLog::open(&paths, options, Utc::now())
        .map_err(|e| ControllerError::NoLog(e.into()))?;
    Ok((log, Some(fallback), Some(error)))
}

fn ack(message: impl Into<String>) -> ApiResult {
    Ok(Response::Ack(Ack::new(message)))
}

impl Controller {
    pub fn new(
        parts: ControllerParts,
        inbox: InboxSender,
        bus: Arc<EventBus>,
    ) -> Result<Self, ControllerError> {
        if let Err(e) = parts.paths.create() {
            tracing::error!("cannot create the folders: {e}");
        }
        let store = ConfigStore::open(&parts.paths);
        let (log, temporary_log, error) = open_log(&parts.paths, store.active())?;
        let config = store.active().clone();
        Ok(Self {
            keywords: KeywordMatcher::new(&config.alerts.keywords),
            config_tx: watch::Sender::new(config),
            last_id_tx: watch::Sender::new(log.last_id()),
            parts,
            inbox,
            bus,
            store,
            log,
            _temporary_log: temporary_log,
            throttle: Throttle::default(),
            unread: 0,
            problems: error.map(|e| (Source::Log, e)).into_iter().collect(),
            mcp_http: McpHttpStatus::default(),
            device_waiters: Vec::new(),
            listing_devices: false,
            file_threads: Arc::default(),
            start_with_model: false,
            capture_wanted: false,
            waiting_for_permission: false,
            capture_announced: false,
            keep_awake: KeepAwake::Off,
            overrun: Overrun::default(),
            loaded_model: None,
            requested_model: None,
            engine_models: BTreeMap::new(),
        })
    }

    pub fn watch_config(&self) -> watch::Receiver<Arc<Config>> {
        self.config_tx.subscribe()
    }

    pub fn watch_last_id(&self) -> watch::Receiver<MessageId> {
        self.last_id_tx.subscribe()
    }

    pub fn run(&mut self, inbox: &Inbox) {
        self.guarded(Self::begin);
        loop {
            let timeout = self
                .deadline()
                .map(|t| t.saturating_duration_since(Instant::now()));
            match inbox.recv(timeout) {
                Ok(Some(Input::Shutdown { timeout, done })) => {
                    self.guarded(|c| c.finish(inbox, timeout));
                    let _ = done.try_send(());
                    return;
                }
                Ok(Some(input)) => self.guarded(|c| c.handle(input)),
                Ok(None) => {}
                Err(_) => return,
            }
            self.guarded(Self::tick);
        }
    }

    /// A bug in one step must not end the show. The caller of a request that fails this way gets an
    /// `internal` error, because its reply sender is dropped.
    fn guarded(&mut self, step: impl FnOnce(&mut Self)) {
        if catch_unwind(AssertUnwindSafe(|| step(self))).is_err() {
            tracing::error!("a step of the controller failed; the app goes on");
        }
    }

    fn begin(&mut self) {
        let config = self.config().clone();
        self.parts.engine.apply(EngineSettings::from(&*config));
        self.load_configured_model();
        if self.parts.file_input.is_some() {
            self.start_with_model = true;
        } else if config.input.auto_start
            && let Err(error) = self.start_capture()
        {
            self.report(Source::Capture, error);
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let overrun = (self.overrun.lost_ms > 0)
            .then(|| self.overrun.last_marker.map(|t| t + OVERRUN_MARKER_GAP))
            .flatten();
        // The oldest is the first.
        let devices = self.device_waiters.first();
        let devices = devices.map(|(since, _)| *since + REQUEST_TIMEOUT);
        [self.throttle.deadline(), overrun, devices]
            .into_iter()
            .flatten()
            .min()
    }

    fn tick(&mut self) {
        let now = Instant::now();
        while let Some(notification) = self.throttle.due(now) {
            self.parts.platform.notify(notification);
        }
        self.give_up_on_devices(now);
        let due = |t: Instant| now.saturating_duration_since(t) >= OVERRUN_MARKER_GAP;
        if self.overrun.lost_ms > 0 && self.overrun.last_marker.is_none_or(due) {
            let lost = std::mem::take(&mut self.overrun.lost_ms);
            self.overrun.last_marker = Some(now);
            self.add_marker(
                SystemMarker::AudioMissed,
                Utc::now(),
                lost,
                None,
                "Audio was missed: the computer was too busy",
            );
        }
    }

    fn finish(&mut self, inbox: &Inbox, timeout: Duration) {
        inbox.close();
        self.capture_wanted = false;
        self.waiting_for_permission = false;
        self.parts.capture.stop();
        self.parts.engine.stop();
        // Leaves time for the rest of this function.
        self.parts.engine.shutdown(timeout.mul_f32(0.8));
        // The last messages and markers.
        while let Some(input) = inbox.try_recv() {
            match input {
                Input::Request(_, reply) => reply.send(Err(closing())),
                Input::Shutdown { done, .. } => {
                    let _ = done.try_send(());
                }
                input => self.handle(input),
            }
        }
        // An audio driver that hangs does not report the stop in time.
        if std::mem::take(&mut self.capture_announced) {
            let marker = SystemMarker::CaptureStopped;
            self.add_marker(marker, Utc::now(), 0, None, "Capture stopped");
        }
        if let Err(e) = self.log.close(Utc::now()) {
            tracing::error!("cannot close the session: {e}");
        }
        self.set_keep_awake(KeepAwake::Off);
        self.parts.platform.set_badge(0);
    }

    fn config(&self) -> &Arc<Config> {
        self.store.active()
    }

    fn publish(&self, event: AppEvent) {
        self.bus.publish(event);
    }

    // ---------- problems ----------

    /// Shows a problem once, however often it happens.
    fn report(&mut self, source: Source, error: ApiError) {
        if self
            .problems
            .iter()
            .any(|(s, e)| *s == source && *e == error)
        {
            return;
        }
        tracing::warn!("{source:?}: {}: {error}", error.code);
        self.solved(source);
        self.problems.push((source, error.clone()));
        self.publish(AppEvent::Error(error));
    }

    fn solved(&mut self, source: Source) {
        self.problems.retain(|(s, _)| *s != source);
    }

    // ---------- inputs ----------

    fn handle(&mut self, input: Input) {
        match input {
            Input::Request(request, reply) => self.request(request, reply),
            Input::Capture(event) => self.capture_event(event),
            Input::Engine(event) => self.engine_event(event),
            Input::Model(event) => self.model_event(event),
            Input::Devices(result) => self.devices_listed(result),
            Input::McpHttp(status) => {
                if self.mcp_http != status {
                    self.mcp_http = status.clone();
                    self.publish(AppEvent::McpHttpChanged(status));
                }
            }
            Input::MicrophonePermission(state) => self.microphone_answered(state),
            Input::Problem(source, Some(error)) => self.report(source, error),
            Input::Problem(source, None) => self.solved(source),
            // Handled by the loop.
            Input::Shutdown { .. } => {}
        }
    }

    fn request(&mut self, request: Request, reply: ReplySender) {
        // These are answered later.
        let result = match request {
            Request::ListAudioDevices => return self.list_devices(reply),
            Request::TestAlert(test) => {
                let level = if test.keyword {
                    AlertLevel::Keyword
                } else {
                    AlertLevel::Normal
                };
                return self.test_alert(level, reply);
            }
            Request::ListSessions => {
                return self.on_file_thread(reply, |reader| {
                    Ok(Response::Sessions(SessionList {
                        sessions: reader.sessions()?,
                    }))
                });
            }
            Request::ExportSession(export) => {
                return self.on_file_thread(reply, move |reader| {
                    let session = export.session_id.as_ref();
                    Ok(Response::Export(reader.export(session, export.format)?))
                });
            }
            request => self.answer(request),
        };
        reply.send(result);
    }

    fn answer(&mut self, request: Request) -> ApiResult {
        match request {
            Request::GetStatus => Ok(self.status()),
            Request::GetConfig => Ok(replies::config(&self.store)),
            Request::GetConfigSchema => Ok(Response::ConfigSchema(ConfigSchemaReply {
                schema: config::json_schema(),
            })),
            Request::UpdateConfig(update) => self.edit(|store| store.update(&update)),
            Request::SetInput(input) => self.edit(|store| store.set_input(&input)),
            Request::SetAlertsMuted(mute) => {
                self.edit(|store| store.update(&replies::mute_patch(mute.muted)))
            }
            Request::ReloadConfig => {
                self.reload();
                Ok(replies::config(&self.store))
            }
            Request::StartCapture => {
                // Wanted, but stopped: the audio thread gave up. The user must be able to try again.
                let active =
                    self.waiting_for_permission || self.parts.capture.status().state.is_active();
                if !self.capture_wanted || !active {
                    self.start_capture()?;
                }
                Ok(self.status())
            }
            Request::StopCapture => {
                self.stop_capture();
                Ok(self.status())
            }
            Request::GetTranscript(query) => {
                let config = self.config();
                let resolve = |name: &str| {
                    let name = name.to_lowercase();
                    let mut channels = config.channels.iter();
                    channels
                        .find(|c| c.name.to_lowercase() == name)
                        .map(|c| c.index)
                };
                Ok(Response::Transcript(self.log.query(&query, resolve)?))
            }
            Request::NewSession(new) => {
                let title = new
                    .title
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty());
                if title.as_ref().is_some_and(|t| t.chars().count() > 100) {
                    return Err(ApiError::new(
                        ErrorCode::BadRequest,
                        "the title must have at most 100 characters",
                    ));
                }
                let session = self.log.start_session(title, Utc::now())?.clone();
                self.publish(AppEvent::SessionChanged(session.clone()));
                Ok(Response::Session(session))
            }
            Request::FlagMessage(flag) => {
                let message = self.log.set_flagged(flag.id, flag.flagged)?;
                self.publish(AppEvent::MessageUpdated(Arc::new(message.clone())));
                Ok(Response::Message(Box::new(message)))
            }
            Request::ClearUnread => {
                self.throttle.forget_waiting();
                self.set_unread(0);
                ack("no unread messages")
            }
            Request::ListModels => {
                let models = self.parts.models.list();
                Ok(Response::Models(ModelList {
                    models: models.into_iter().map(|m| self.complete(m)).collect(),
                }))
            }
            Request::DownloadModel(model) => {
                self.parts.models.start_download(&model.model)?;
                self.solved(Source::Download);
                let info = self.model_info(&model.model)?;
                self.publish(AppEvent::ModelChanged(info.clone()));
                Ok(Response::Model(info))
            }
            Request::CancelDownload(model) => {
                self.parts.models.cancel_download(&model.model)?;
                Ok(Response::Model(self.model_info(&model.model)?))
            }
            Request::LaunchApp => {
                self.parts.platform.raise_window(AppWindow::Main);
                self.publish(AppEvent::ShowWindow);
                ack("OpenComm is running")
            }
            Request::OpenFolder(open) => {
                let paths = &self.parts.paths;
                let folder = match open.folder {
                    Folder::Sessions => &paths.sessions,
                    Folder::Models => &paths.models,
                    Folder::Config => &paths.config_dir,
                    Folder::Logs => &paths.logs,
                };
                self.parts.platform.open_folder(folder);
                ack(folder.display().to_string())
            }
            Request::RequestPermission(request) => self.request_permission(request.permission),
            Request::WaitForMessages(_)
            | Request::ListAudioDevices
            | Request::TestAlert(_)
            | Request::ListSessions
            | Request::ExportSession(_) => Err(ApiError::new(
                ErrorCode::Internal,
                "this request is not answered here",
            )),
        }
    }

    /// Work that reads whole session files. New messages must not wait for it.
    fn on_file_thread(
        &self,
        reply: ReplySender,
        work: impl FnOnce(&SessionReader) -> ApiResult + Send + 'static,
    ) {
        if self.file_threads.fetch_add(1, SeqCst) >= MAX_FILE_THREADS {
            self.file_threads.fetch_sub(1, SeqCst);
            reply.send(Err(ApiError::new(
                ErrorCode::Busy,
                "too many exports run at the same time",
            )
            .hint("wait a moment and try again")));
            return;
        }
        let (reader, threads) = (self.log.reader(), self.file_threads.clone());
        // Without a thread the reply is dropped, which gives the caller an error.
        let spawned = std::thread::Builder::new()
            .name("session-files".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| work(&reader)));
                threads.fetch_sub(1, SeqCst);
                reply.send(result.unwrap_or_else(|_| {
                    Err(ApiError::new(
                        ErrorCode::Internal,
                        "reading the session failed",
                    ))
                }));
            });
        if let Err(e) = spawned {
            self.file_threads.fetch_sub(1, SeqCst);
            tracing::error!("cannot start a thread: {e}");
        }
    }

    // ---------- configuration ----------

    fn edit(
        &mut self,
        edit: impl FnOnce(&mut ConfigStore) -> Result<ConfigChange, ConfigStoreError>,
    ) -> ApiResult {
        let had_issues = !self.store.issues().is_empty();
        let change = edit(&mut self.store)?;
        if had_issues && self.store.issues().is_empty() {
            self.publish(AppEvent::ConfigInvalid(Vec::new()));
        }
        let mut reply = replies::update(&change);
        if change.old.transcription.model != change.new.transcription.model {
            let model = &change.new.transcription.model;
            match self.parts.models.ready_path(model) {
                Ok(Some(_)) => {}
                Ok(None) => reply.warnings.push(format!(
                    "model {model:?} is not downloaded: call download_model; the previous model stays in use until then"
                )),
                Err(e) => reply.warnings.push(format!("{e}: see list_models")),
            }
        }
        let (old, new) = (&change.old.transcription, &change.new.transcription);
        if !new.vocabulary.is_empty()
            && (&old.vocabulary, &old.model) != (&new.vocabulary, &new.model)
            && self
                .model_info(&new.model)
                .is_ok_and(|m| !m.uses_vocabulary)
        {
            reply.warnings.push(format!(
                "model {:?} ignores transcription.vocabulary: see uses_vocabulary in list_models",
                new.model
            ));
        }
        if change.applied {
            self.apply(change);
        }
        Ok(Response::Update(reply))
    }

    fn reload(&mut self) {
        let had_issues = !self.store.issues().is_empty();
        match self.store.reload() {
            ReloadOutcome::Unchanged => {}
            ReloadOutcome::IssuesCleared => self.publish(AppEvent::ConfigInvalid(Vec::new())),
            ReloadOutcome::Changed(change) => {
                tracing::info!("config.toml changed: {}", change.changed.join(", "));
                if had_issues {
                    self.publish(AppEvent::ConfigInvalid(Vec::new()));
                }
                self.apply(change);
            }
            ReloadOutcome::Invalid(issues) => {
                let list: Vec<_> = issues.iter().map(ToString::to_string).collect();
                tracing::warn!("config.toml is invalid: {}", list.join("; "));
                self.publish(AppEvent::ConfigInvalid(issues));
            }
        }
    }

    /// Hands a new configuration to everyone who works with it.
    fn apply(&mut self, change: ConfigChange) {
        let (old, new) = (&change.old, &change.new);
        self.config_tx.send_replace(new.clone());

        if old.alerts.keywords != new.alerts.keywords {
            self.keywords = KeywordMatcher::new(&new.alerts.keywords);
        }
        if new.alerts.muted || !new.alerts.notification {
            self.throttle.forget_waiting();
        }
        if old.alerts.sound != new.alerts.sound {
            self.solved(Source::Sound);
        }
        if old.alerts.dock != new.alerts.dock {
            let badge = if new.alerts.dock { self.unread } else { 0 };
            self.parts.platform.set_badge(badge);
        }
        if old.logging.formats != new.logging.formats {
            self.log.set_formats(new.logging.formats.clone());
        }
        if old.ui.always_on_top != new.ui.always_on_top {
            let on = new.ui.always_on_top;
            self.parts.platform.set_always_on_top(AppWindow::Main, on);
        }

        // The engine must know a new channel before its first audio arrives.
        let settings = EngineSettings::from(&**new);
        if EngineSettings::from(&**old) != settings {
            self.parts.engine.apply(settings);
        }
        if self.capture_wanted {
            let request = self.capture_request(new);
            match (self.capture_request(old), request) {
                (_, None) => self.stop_capture(),
                (Some(old), Some(new)) if old.device == new.device => {
                    if old.channels != new.channels {
                        self.parts.capture.set_channels(new.channels);
                    }
                }
                (_, Some(new)) if !self.waiting_for_permission => self.parts.capture.start(new),
                _ => {}
            }
        }
        if (&old.transcription.model, old.transcription.threads)
            != (&new.transcription.model, new.transcription.threads)
        {
            self.load_configured_model();
        }
        self.publish(AppEvent::ConfigChanged {
            config: new.clone(),
            revision: change.revision,
            changed: change.changed,
            effects: change.effects,
        });
    }

    // ---------- capture ----------

    fn capture_request(&self, config: &Config) -> Option<CaptureRequest> {
        match &self.parts.file_input {
            Some(name) => Some(CaptureRequest {
                device: name.clone(),
                channels: config.enabled_channels().map(|c| c.index).collect(),
            }),
            None => CaptureRequest::from_config(config),
        }
    }

    fn start_capture(&mut self) -> Result<(), ApiError> {
        self.start_with_model = false;
        let request = self.capture_request(self.config()).ok_or_else(|| {
            ApiError::new(ErrorCode::NoInputDevice, "no input device is configured")
                .hint("call list_audio_devices, then set_input")
        })?;
        // Without the permission macOS delivers silence, not an error.
        let permission = match &self.parts.file_input {
            Some(_) => PermissionState::NotApplicable,
            None => self.parts.platform.microphone_permission(),
        };
        match permission {
            PermissionState::NotDetermined => {
                self.capture_wanted = true;
                self.waiting_for_permission = true;
                self.publish(AppEvent::CaptureChanged(self.capture_status()));
                let inbox = self.inbox.clone();
                self.parts
                    .platform
                    .request_microphone_permission(Box::new(move |state| {
                        inbox.event(Input::MicrophonePermission(state));
                    }));
                return Ok(());
            }
            state if !state.allows_use() => return Err(AudioError::PermissionDenied.into()),
            _ => {}
        }
        self.solved(Source::Capture);
        self.capture_wanted = true;
        self.parts.engine.start();
        self.parts.capture.start(request);
        Ok(())
    }

    fn microphone_answered(&mut self, state: PermissionState) {
        if !std::mem::take(&mut self.waiting_for_permission) {
            return;
        }
        self.capture_wanted = false;
        let result = if state.allows_use() {
            self.start_capture()
        } else {
            Err(AudioError::PermissionDenied.into())
        };
        if let Err(error) = result {
            self.report(Source::Capture, error);
            self.publish(AppEvent::CaptureChanged(self.capture_status()));
        }
    }

    fn stop_capture(&mut self) {
        self.start_with_model = false;
        if std::mem::take(&mut self.waiting_for_permission) {
            self.capture_wanted = false;
            self.publish(AppEvent::CaptureChanged(self.capture_status()));
            return;
        }
        self.capture_wanted = false;
        self.solved(Source::Capture);
        // In this order the last words still reach the engine.
        self.parts.capture.stop();
        self.parts.engine.stop();
    }

    fn capture_status(&self) -> CaptureStatus {
        let mut status = self.parts.capture.status();
        if self.waiting_for_permission {
            status.state = CaptureState::Starting;
            status.device = self.config().input.device.clone();
            status.reason = Some("waiting for the microphone permission".into());
        }
        // Before the first start the capture does not know it.
        if status.device.is_none() {
            status.device.clone_from(&self.parts.file_input);
        }
        status
    }

    fn set_keep_awake(&mut self, mode: KeepAwake) {
        if self.keep_awake != mode {
            self.keep_awake = mode;
            self.parts.platform.set_keep_awake(mode);
        }
    }

    fn capture_event(&mut self, event: CaptureEvent) {
        let now = Utc::now();
        match event {
            CaptureEvent::State(status) => {
                self.set_keep_awake(if status.state.is_active() {
                    KeepAwake::SystemAndDisplay
                } else {
                    KeepAwake::Off
                });
                let state = status.state;
                let name = status.device_name.clone().or_else(|| status.device.clone());
                let name = name.unwrap_or_default();
                self.publish(AppEvent::CaptureChanged(status));
                if state == CaptureState::Running && !self.capture_announced {
                    self.capture_announced = true;
                    let text = format!("Capture started on {name}");
                    self.add_marker(SystemMarker::CaptureStarted, now, 0, None, &text);
                } else if state == CaptureState::Stopped
                    && self.capture_announced
                    // A file ends by itself.
                    && (!self.capture_wanted || self.parts.file_input.is_some())
                {
                    self.capture_announced = false;
                    let marker = SystemMarker::CaptureStopped;
                    self.add_marker(marker, now, 0, None, "Capture stopped");
                }
            }
            CaptureEvent::DeviceLost { device_name } => {
                self.publish(AppEvent::DeviceLost {
                    device_name: device_name.clone(),
                    at: now,
                });
                let text = format!("{device_name} was disconnected. Waiting for it");
                self.add_marker(SystemMarker::DeviceLost, now, 0, None, &text);
                self.alert_device_lost(text);
            }
            CaptureEvent::DeviceRecovered {
                device_name,
                missed_ms,
            } => {
                let text = format!("{device_name} is connected again");
                let missed = u32::try_from(missed_ms).unwrap_or(u32::MAX);
                self.publish(AppEvent::DeviceRecovered {
                    device_name,
                    missed_ms,
                });
                self.add_marker(SystemMarker::DeviceRecovered, now, missed, None, &text);
            }
            CaptureEvent::FormatChanged {
                sample_rate_hz,
                channels,
            } => {
                let text = format!("The device now has {channels} inputs at {sample_rate_hz} Hz");
                self.add_marker(SystemMarker::DeviceFormatChanged, now, 0, None, &text);
            }
            // The marker follows in `tick`.
            CaptureEvent::Overrun { lost_ms } => {
                self.overrun.lost_ms = self.overrun.lost_ms.saturating_add(lost_ms);
            }
        }
    }

    fn list_devices(&mut self, reply: ReplySender) {
        if self.device_waiters.len() >= MAX_DEVICE_WAITERS {
            reply.send(Err(ApiError::new(
                ErrorCode::Busy,
                "the audio system does not answer",
            )));
            return;
        }
        self.device_waiters.push((Instant::now(), reply));
        if std::mem::replace(&mut self.listing_devices, true) {
            return;
        }
        // It can take a second, or forever when an audio driver hangs.
        let (devices, inbox) = (self.parts.devices.clone(), self.inbox.clone());
        let spawned = std::thread::Builder::new()
            .name("list-devices".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| devices.list()))
                    .unwrap_or_else(|_| Err(AudioError::Unavailable("internal error".into())));
                inbox.event(Input::Devices(result));
            });
        if let Err(e) = spawned {
            self.devices_listed(Err(AudioError::Unavailable(e.to_string())));
        }
    }

    fn devices_listed(&mut self, result: Result<DeviceList, AudioError>) {
        self.listing_devices = false;
        let result = result.map(Response::Devices).map_err(ApiError::from);
        for (_, reply) in self.device_waiters.drain(..) {
            reply.send(result.clone());
        }
    }

    /// An audio driver can hang for ever. Its callers must not.
    fn give_up_on_devices(&mut self, now: Instant) {
        let late = |since: Instant| now.saturating_duration_since(since) >= REQUEST_TIMEOUT;
        for (_, reply) in self
            .device_waiters
            .extract_if(.., |(since, _)| late(*since))
        {
            reply.send(Err(ApiError::new(
                ErrorCode::Timeout,
                "the audio system does not answer",
            )
            .hint(
                "an audio driver may hang: reconnect the device, or restart the computer",
            )));
        }
    }

    // ---------- speech ----------

    fn engine_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::SpeechStarted {
                utterance,
                channel,
                started_at,
            } => self.publish(AppEvent::SpeechStarted {
                utterance,
                channel,
                started_at,
            }),
            EngineEvent::SpeechEnded {
                utterance,
                channel,
                duration_ms,
            } => self.publish(AppEvent::SpeechEnded {
                utterance,
                channel,
                duration_ms,
            }),
            EngineEvent::Transcribing { utterance, channel } => {
                self.publish(AppEvent::Transcribing { utterance, channel });
            }
            EngineEvent::Transcribed(speech) => {
                let text = speech.transcript.text;
                let new = NewMessage {
                    time: speech.started_at,
                    kind: MessageKind::Speech,
                    marker: None,
                    channel: Some(speech.channel),
                    sender: self.sender(speech.channel),
                    language: guess_language(&text),
                    keywords: if speech.transcript.unclear {
                        Vec::new()
                    } else {
                        self.keywords.find(&text)
                    },
                    text,
                    duration_ms: speech.duration_ms,
                    latency_ms: Some(speech.latency_ms),
                    continued: speech.continued,
                    unclear: speech.transcript.unclear,
                };
                let message = self.add_message(new, Some(speech.utterance));
                self.alert_message(&message);
                self.set_unread(self.unread.saturating_add(1));
                if let Some(audio) = speech.audio
                    && self.config().logging.save_audio_clips
                {
                    match self.log.save_clip(&message, &audio) {
                        Ok(_) => self.solved(Source::Clips),
                        Err(e) => self.report(Source::Clips, e.into()),
                    }
                }
            }
            EngineEvent::Dropped {
                utterance,
                channel,
                started_at,
                duration_ms,
                reason,
                detail,
            } => {
                tracing::debug!(
                    "channel {channel}: {duration_ms} ms dropped, {reason:?}: {detail:?}"
                );
                self.publish(AppEvent::SegmentDropped {
                    utterance,
                    channel,
                    reason,
                });
                self.report_loss(channel, started_at, duration_ms, reason);
            }
            EngineEvent::Model { id, state, error } => self.engine_model(id, state, error),
        }
    }

    fn report_loss(
        &mut self,
        channel: ChannelIndex,
        started_at: DateTime<Utc>,
        duration_ms: u32,
        reason: DropReason,
    ) {
        if !reason.is_loss() {
            return;
        }
        let (marker, text) = match reason {
            DropReason::EngineError => (
                SystemMarker::TranscriptionFailed,
                "Speech was heard, but the transcription failed",
            ),
            DropReason::NoModel => (
                SystemMarker::AudioMissed,
                "Speech was missed: no speech model is loaded",
            ),
            _ => (
                SystemMarker::AudioMissed,
                "Speech was missed: the transcription is too slow",
            ),
        };
        self.add_marker(marker, started_at, duration_ms, Some(channel), text);
        // A failed load already gave a better explanation.
        if reason == DropReason::NoModel && !self.problems.iter().any(|(s, _)| *s == Source::Model)
        {
            let model = &self.config().transcription.model;
            let error = ApiError::new(
                ErrorCode::ModelNotDownloaded,
                format!("speech is not transcribed, because model {model:?} is not loaded"),
            )
            .hint("call list_models; if it is not downloaded, call download_model");
            self.report(Source::Model, error);
        }
    }

    fn sender(&self, channel: ChannelIndex) -> String {
        match self.config().channel(channel) {
            Some(c) => c.name.clone(),
            None => format!("Channel {channel}"),
        }
    }

    fn add_marker(
        &mut self,
        marker: SystemMarker,
        time: DateTime<Utc>,
        duration_ms: u32,
        channel: Option<ChannelIndex>,
        text: &str,
    ) {
        let mut new = NewMessage::system(marker, time, text);
        new.duration_ms = duration_ms;
        if let Some(channel) = channel {
            new.channel = Some(channel);
            new.sender = self.sender(channel);
        }
        self.add_message(new, None);
    }

    /// Saves the message, then shows it.
    fn add_message(&mut self, new: NewMessage, utterance: Option<UtteranceId>) -> Arc<Message> {
        let appended = self.log.append(new);
        let message = Arc::new(appended.message);
        self.last_id_tx.send_replace(message.id);
        self.publish(AppEvent::Message {
            message: message.clone(),
            utterance,
        });
        match appended.saved {
            // The log in a temporary folder works, but the problem stays.
            Ok(()) if self._temporary_log.is_none() => self.solved(Source::Log),
            Ok(()) => {}
            Err(e) => self.report(Source::Log, e.into()),
        }
        message
    }

    // ---------- alerts ----------

    fn set_unread(&mut self, unread: u32) {
        if self.unread == unread {
            return;
        }
        self.unread = unread;
        if self.config().alerts.dock {
            self.parts.platform.set_badge(unread);
        }
        self.publish(AppEvent::UnreadChanged(unread));
    }

    fn alert_message(&mut self, message: &Message) {
        let config = self.config().clone();
        let Some(channel) = message.channel else {
            return;
        };
        if config.channel(channel).is_some_and(|c| !c.alerts) {
            return;
        }
        let level = if message.keywords.is_empty() {
            AlertLevel::Normal
        } else {
            AlertLevel::Keyword
        };
        if config.alerts.visual {
            self.publish(AppEvent::Alert(Alert {
                level,
                channel: Some(channel),
                message_id: Some(message.id),
            }));
        }
        if config.alerts.muted {
            return;
        }
        if config.alerts.notification {
            // A mention has its own tag, so the next normal message does not replace it.
            let (tag, subtitle) = match level {
                AlertLevel::Normal => {
                    let unclear = message.unclear.then(|| "unclear".to_owned());
                    (format!("channel-{channel}"), unclear)
                }
                AlertLevel::Keyword => {
                    let mut words: Vec<_> = message
                        .keywords
                        .iter()
                        .map(|k| k.keyword.as_str())
                        .collect();
                    words.dedup();
                    (format!("channel-{channel}-keyword"), Some(words.join(", ")))
                }
            };
            let notification = Notification {
                tag,
                group: NOTIFICATION_GROUP.into(),
                title: message.sender.clone(),
                subtitle,
                body: message.text.clone(),
            };
            match level {
                AlertLevel::Normal => self.throttle.queue(channel, notification),
                AlertLevel::Keyword => self.parts.platform.notify(notification),
            }
        }
        if self.throttle.allow_noise(level, Instant::now()) {
            if config.alerts.dock {
                self.parts.platform.request_attention(level);
            }
            if config.alerts.sound.enabled {
                let inbox = self.inbox.clone();
                let done = move |result: Result<(), _>| {
                    inbox.event(Input::Problem(
                        Source::Sound,
                        result.err().map(ApiError::from),
                    ));
                };
                self.play_tone(&config, level, Box::new(done));
            }
        }
        if level == AlertLevel::Keyword && config.alerts.visual {
            self.parts.platform.raise_window(AppWindow::Main);
        }
    }

    fn play_tone(
        &self,
        config: &Config,
        level: AlertLevel,
        done: opencomm_core::traits::ToneCallback,
    ) {
        let tone = AlertTone {
            level,
            device: config.alerts.sound.device.clone(),
            volume: config.alerts.sound.volume as f32,
        };
        self.parts.platform.play_alert_tone(tone, Some(done));
    }

    /// Nothing is transcribed until the device is back, so this is worth a banner.
    fn alert_device_lost(&mut self, text: String) {
        let alerts = &self.config().alerts;
        if alerts.muted {
            return;
        }
        if alerts.notification {
            self.parts.platform.notify(Notification {
                tag: "device".into(),
                group: NOTIFICATION_GROUP.into(),
                title: APP_NAME.into(),
                subtitle: None,
                body: text,
            });
        }
        if alerts.dock {
            self.parts.platform.request_attention(AlertLevel::Normal);
        }
    }

    fn test_alert(&mut self, level: AlertLevel, reply: ReplySender) {
        let config = self.config().clone();
        let mut done = Vec::new();
        if config.alerts.visual {
            self.publish(AppEvent::Alert(Alert {
                level,
                channel: None,
                message_id: None,
            }));
            done.push("flash");
        }
        if config.alerts.notification {
            self.parts.platform.notify(Notification {
                tag: "test".into(),
                group: NOTIFICATION_GROUP.into(),
                title: APP_NAME.into(),
                subtitle: None,
                body: "Test / Prueba".into(),
            });
            done.push(
                if self.parts.platform.notification_permission().allows_use() {
                    "notification"
                } else {
                    "notification (not allowed in System Settings)"
                },
            );
        }
        if config.alerts.dock {
            self.parts.platform.request_attention(level);
            done.push("Dock");
        }
        if config.alerts.sound.enabled {
            done.push("sound");
        }
        let summary = if done.is_empty() {
            "every kind of alert is switched off in the configuration".to_owned()
        } else {
            format!("alert raised: {}", done.join(", "))
        };
        if config.alerts.sound.enabled {
            let answer = move |result: Result<(), opencomm_core::traits::PlatformError>| {
                reply.send(match result {
                    Ok(()) => ack(summary),
                    Err(e) => Err(e.into()),
                });
            };
            self.play_tone(&config, level, Box::new(answer));
        } else {
            reply.send(ack(summary));
        }
    }

    fn request_permission(&mut self, kind: PermissionKind) -> ApiResult {
        let platform = &self.parts.platform;
        let (state, pane) = match kind {
            PermissionKind::Microphone => {
                (platform.microphone_permission(), SettingsPane::Microphone)
            }
            PermissionKind::Notifications => (
                platform.notification_permission(),
                SettingsPane::Notifications,
            ),
        };
        match (state, kind) {
            (PermissionState::NotApplicable, _) => {
                return ack("no permission is needed on this system");
            }
            (PermissionState::NotDetermined, PermissionKind::Microphone) => {
                let inbox = self.inbox.clone();
                platform.request_microphone_permission(Box::new(move |state| {
                    inbox.event(Input::MicrophonePermission(state));
                }));
                return ack("the system asks the user now");
            }
            (PermissionState::NotDetermined, PermissionKind::Notifications) => {
                platform.request_notification_permission();
                return ack("the system asks the user now");
            }
            _ => platform.open_settings(pane),
        }
        ack("System Settings was opened")
    }

    // ---------- models ----------

    fn load_configured_model(&mut self) {
        let config = self.config().clone();
        let (id, threads) = (&config.transcription.model, config.transcription.threads);
        match self.parts.models.ready_path(id) {
            Ok(Some(path)) => {
                let wanted = (id.clone(), threads);
                if self.requested_model.as_ref() != Some(&wanted) {
                    self.requested_model = Some(wanted);
                    self.engine_models
                        .insert(id.clone(), (ModelState::Loading, None));
                    self.parts.engine.load_model(ModelSpec {
                        id: id.clone(),
                        path,
                        threads,
                    });
                }
                self.solved(Source::Model);
            }
            Ok(None) => self.solved(Source::Model),
            Err(e) => self.report(Source::Model, e.into()),
        }
        self.publish_model(id);
    }

    fn engine_model(&mut self, id: String, state: ModelState, error: Option<String>) {
        match state {
            ModelState::Ready => {
                self.engine_models.remove(&id);
                self.loaded_model = Some(id.clone());
                self.solved(Source::Model);
                if self.start_with_model
                    && let Err(error) = self.start_capture()
                {
                    self.report(Source::Capture, error);
                }
            }
            ModelState::Failed => {
                let reason = error.clone().unwrap_or_else(|| "unknown error".into());
                self.engine_models.insert(id.clone(), (state, error));
                if self.requested_model.as_ref().is_some_and(|(r, _)| *r == id) {
                    self.requested_model = None;
                }
                let error = ApiError::new(
                    ErrorCode::Transcription,
                    format!("model {id:?} cannot be loaded: {reason}"),
                )
                .hint("download it again, or choose another one from list_models");
                self.report(Source::Model, error);
            }
            ModelState::Loading => {
                self.engine_models.insert(id.clone(), (state, None));
            }
            _ => {
                self.engine_models.remove(&id);
                if self.loaded_model.as_ref() == Some(&id) {
                    self.loaded_model = None;
                }
            }
        }
        self.publish_model(&id);
    }

    fn model_event(&mut self, event: ModelEvent) {
        match event {
            ModelEvent::Progress {
                id,
                done_bytes,
                total_bytes,
            } => self.publish(AppEvent::DownloadProgress {
                id,
                done_bytes,
                total_bytes,
            }),
            ModelEvent::Downloaded { id } => {
                self.solved(Source::Download);
                if self.config().transcription.model == id {
                    if self.engine_models.get(&id).map(|m| m.0) == Some(ModelState::Failed) {
                        self.engine_models.remove(&id);
                    }
                    self.load_configured_model();
                } else {
                    self.publish_model(&id);
                }
            }
            ModelEvent::Cancelled { id } => self.publish_model(&id),
            ModelEvent::Failed { id, error } => {
                self.report(Source::Download, error);
                self.publish_model(&id);
            }
        }
    }

    fn publish_model(&self, id: &str) {
        if let Ok(info) = self.model_info(id) {
            self.publish(AppEvent::ModelChanged(info));
        }
    }

    fn model_info(&self, id: &str) -> Result<ModelInfo, ApiError> {
        let models = self.parts.models.list();
        let found = models.into_iter().find(|m| m.id == id);
        found.map(|m| self.complete(m)).ok_or_else(|| {
            ApiError::new(ErrorCode::UnknownModel, format!("unknown model {id:?}"))
                .hint("use an id from list_models")
        })
    }

    /// Adds what the catalog does not know: what is configured and what is in memory.
    fn complete(&self, mut info: ModelInfo) -> ModelInfo {
        info.active = info.id == self.config().transcription.model;
        if let Some((state, error)) = self.engine_models.get(&info.id) {
            // While a damaged file is downloaded again, the download is the news.
            if info.state != ModelState::Downloading {
                info.state = *state;
                info.error = error.clone();
            }
        } else if self.loaded_model.as_ref() == Some(&info.id) {
            info.state = ModelState::Ready;
            info.error = None;
        }
        info
    }

    // ---------- status ----------

    fn model_status(&self) -> ModelStatus {
        let id = self.config().transcription.model.clone();
        let loaded_id = self.loaded_model.clone();
        match self.model_info(&id) {
            Ok(info) => ModelStatus {
                id,
                state: info.state,
                progress: info
                    .progress
                    .filter(|_| info.state == ModelState::Downloading),
                error: info.error,
                loaded_id,
            },
            Err(e) => ModelStatus {
                id,
                state: ModelState::Failed,
                progress: None,
                error: Some(e.message),
                loaded_id,
            },
        }
    }

    fn status(&self) -> Response {
        let config = self.config();
        let capture = self.capture_status();
        let channels = config.channels.iter().map(|c| ChannelStatus {
            index: c.index,
            name: c.name.clone(),
            enabled: c.enabled,
            available: capture
                .device_channels
                .is_none_or(|n| c.index.number() <= n),
            peak_dbfs: self.parts.meters.level(c.index).map(|l| l.hold_dbfs),
            speaking: self.parts.meters.is_speaking(c.index),
        });
        Response::Status(Box::new(Status {
            app_version: APP_VERSION.into(),
            channels: channels.collect(),
            capture,
            model: self.model_status(),
            queue: self.parts.engine.snapshot().queue,
            session: self.log.current().clone(),
            last_message_id: self.log.last_id(),
            unread: self.unread,
            alerts_muted: config.alerts.muted,
            config_revision: config.revision(),
            config_issues: self.store.issues().to_vec(),
            mcp_http: self.mcp_http.clone(),
            permissions: Permissions {
                microphone: self.parts.platform.microphone_permission(),
                notifications: self.parts.platform.notification_permission(),
            },
            last_error: self.problems.last().map(|(_, e)| e.clone()),
        }))
    }
}
