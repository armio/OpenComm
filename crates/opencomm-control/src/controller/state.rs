//! What the controller thread owns, and what it does with each input.

use super::{
    Asked, ControllerParts, Inbox, InboxSender, Input, MAX_FILE_THREADS, REQUEST_TIMEOUT, Source,
    alerts::Throttle,
    closing,
    losses::{self, Losses},
};
use crate::{
    choice,
    protocol::{self, Origin},
    replies,
};
use chrono::{DateTime, Utc};
use opencomm_core::{
    APP_NAME, APP_VERSION,
    api::{
        Ack, ApiError, ApiResult, ConfigSchemaReply, DeviceList, ErrorCode, Folder, ModelInfo,
        ModelList, PermissionKind, Request, Response, SessionList, UpdateConfig,
    },
    backend::{EventBus, ReplySender},
    config::{
        self, Config, ConfigChange, ConfigIssue, ConfigStore, ConfigStoreError, ReloadOutcome,
    },
    events::{Alert, AlertLevel, AppEvent, CaptureEvent, DropReason, EngineEvent, ModelEvent},
    model::{
        ChannelIndex, LossCause, Message, MessageId, MessageKind, NewMessage, SystemMarker,
        UtteranceId,
    },
    paths::AppPaths,
    session::{SessionLog, SessionLogOptions, SessionReader},
    status::{
        BehindDetector, CaptureState, CaptureStatus, ChannelStatus, DeviceFailure, McpHttpStatus,
        ModelBackend, ModelState, ModelStatus, PermissionState, Permissions, Problem, QueueStatus,
        Status,
    },
    text::{KeywordMatcher, guess_language},
    traits::{
        AlertTone, AppWindow, AudioError, CaptureRequest, EngineSettings, KeepAwake, ModelSpec,
        Notification, SettingsPane,
    },
};
use std::{
    collections::{BTreeMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

const NOTIFICATION_GROUP: &str = "messages";
/// Callers that may wait for one device list.
const MAX_DEVICE_WAITERS: usize = 16;
const QUEUE_CHECK: Duration = Duration::from_millis(500);
const LOG_RETRY: Duration = Duration::from_secs(5);
/// Between two notes on disk that the app is running, so that a start after a crash knows the gap.
const ALIVE: Duration = Duration::from_secs(10);
/// Before the capture is started again after it ended by itself. Doubles up to the maximum.
const FIRST_RESTART_DELAY: Duration = Duration::from_secs(1);
const MAX_RESTART_DELAY: Duration = Duration::from_secs(30);
/// A capture that ran this long was healthy, so the next restart comes quickly again.
const HEALTHY_AFTER: Duration = Duration::from_secs(60);
/// Without the graphics processor of a Mac, transcription is several times slower. Elsewhere the
/// processor is the normal place.
const EXPECTS_GPU: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

/// A change that waits for the list of devices, or for an earlier one that does.
struct Waiting {
    since: Instant,
    asked: Asked,
    reply: ReplySender,
}

/// The time without audio after the capture ended although nobody stopped it.
struct Outage {
    since: DateTime<Utc>,
    /// The audio thread reported a lost device since then, so it also reports the end.
    device_lost: bool,
}

struct Restart {
    at: Option<Instant>,
    delay: Duration,
    running_since: Option<Instant>,
}

/// Speech that the engine could not transcribe any more when the app was closed.
struct Unfinished {
    since: DateTime<Utc>,
    count: u32,
    total_ms: u32,
}

pub(super) struct Controller {
    parts: ControllerParts,
    inbox: InboxSender,
    bus: Arc<EventBus>,
    store: ConfigStore,
    log: SessionLog,
    /// Messages are only in memory since this time. The marker that ends it is not written yet.
    log_trouble: Option<DateTime<Utc>>,
    log_retry: Option<Instant>,
    /// The next note that the app is running.
    alive_at: Instant,
    config_tx: watch::Sender<Arc<Config>>,
    last_id_tx: watch::Sender<MessageId>,

    keywords: KeywordMatcher,
    throttle: Throttle,
    unread: u32,
    /// At most one of each kind.
    problems: Vec<Problem>,
    mcp_http: McpHttpStatus,
    /// Who waits for the list of devices, and since when.
    device_waiters: Vec<(Instant, ReplySender)>,
    /// A thread asks the audio system for its devices.
    listing_devices: bool,
    /// In the order in which they came.
    changes: VecDeque<Waiting>,
    file_threads: Arc<AtomicUsize>,

    /// The user wants capture, whatever the device does. Only a stop request ends it.
    capture_wanted: bool,
    /// Capture starts when the user has answered the system question.
    waiting_for_permission: bool,
    /// Ask for notifications after the microphone question, never both at once.
    ask_notifications: bool,
    /// The audio file starts when the model is loaded.
    start_with_model: bool,
    /// "Capture started" is in the log, "stopped" is not yet.
    capture_announced: bool,
    keep_awake: KeepAwake,
    losses: Losses,
    outage: Option<Outage>,
    /// "No channel is on" is in the log since then. Neither "a channel is on" nor "stopped" is yet.
    no_channel_since: Option<DateTime<Utc>>,
    restart: Restart,
    /// What the last `ConfigFileState` said.
    file_state: (Vec<ConfigIssue>, bool),
    /// Set while the app closes.
    unfinished: Option<BTreeMap<ChannelIndex, Unfinished>>,

    /// The last one that was published, and when.
    queue: QueueStatus,
    queue_published: Option<Instant>,
    queue_check: Option<Instant>,
    behind: BehindDetector,

    /// Model in memory.
    loaded_model: Option<String>,
    /// The model and the threads of the last load that did not fail.
    requested_model: Option<(String, u16)>,
    /// `Loading` and `Failed`, which only the engine knows.
    engine_models: BTreeMap<String, (ModelState, Option<String>)>,
}

fn open_log(paths: &AppPaths, config: &Config) -> SessionLog {
    let options = SessionLogOptions {
        formats: config.logging.formats.clone(),
        ..Default::default()
    };
    let now = Utc::now();
    SessionLog::open(paths, options.clone(), now).unwrap_or_else(|error| {
        tracing::error!("the session log cannot be used: {error}");
        SessionLog::open_in_memory(paths, options, now, &error)
    })
}

/// "Not connected" only when that is known: otherwise somebody checks cables in vain.
fn device_error(name: &str, failure: DeviceFailure, reason: &str) -> ApiError {
    let what = match failure {
        DeviceFailure::NotConnected => {
            return ApiError::new(
                ErrorCode::DeviceNotFound,
                format!("{name} is not connected; nothing is heard until it is"),
            )
            .hint("connect it, or choose another one from list_audio_devices");
        }
        // The reason says it already, and more may follow it.
        DeviceFailure::Ambiguous => {
            return ApiError::new(ErrorCode::DeviceAmbiguous, reason.trim_end_matches('.'))
                .hint("ask the user, then choose one by its id from list_audio_devices");
        }
        DeviceFailure::InUse => "is used by another program",
        DeviceFailure::CannotOpen => "does not open",
        DeviceFailure::NoAudio | DeviceFailure::DriverStuck => "sends no audio",
    };
    let reason = match reason {
        "" => String::new(),
        reason => format!(": {reason}"),
    };
    ApiError::new(ErrorCode::Audio, format!("{name} {what}{reason}")).hint(
        "the app tries again by itself. If this goes on, connect the device again, or choose one by its id from list_audio_devices",
    )
}

fn ack(message: impl Into<String>) -> ApiResult {
    Ok(Response::Ack(Ack::new(message)))
}

impl Controller {
    pub fn new(parts: ControllerParts, inbox: InboxSender, bus: Arc<EventBus>) -> Self {
        if let Err(e) = parts.paths.create() {
            tracing::error!("cannot create the folders: {e}");
        }
        let store = ConfigStore::open(&parts.paths);
        let log = open_log(&parts.paths, store.active());
        let config = store.active().clone();
        Self {
            file_state: (store.unused().to_vec(), store.only_defaults()),
            keywords: KeywordMatcher::new(&config.alerts.keywords),
            config_tx: watch::Sender::new(config),
            last_id_tx: watch::Sender::new(log.last_id()),
            parts,
            inbox,
            bus,
            store,
            log,
            log_trouble: None,
            log_retry: None,
            alive_at: Instant::now(),
            throttle: Throttle::default(),
            unread: 0,
            problems: Vec::new(),
            mcp_http: McpHttpStatus::default(),
            device_waiters: Vec::new(),
            listing_devices: false,
            changes: VecDeque::new(),
            file_threads: Arc::default(),
            start_with_model: false,
            capture_wanted: false,
            waiting_for_permission: false,
            ask_notifications: false,
            capture_announced: false,
            keep_awake: KeepAwake::Off,
            losses: Losses::default(),
            outage: None,
            no_channel_since: None,
            restart: Restart {
                at: None,
                delay: FIRST_RESTART_DELAY,
                running_since: None,
            },
            unfinished: None,
            queue: QueueStatus::default(),
            queue_published: None,
            queue_check: None,
            behind: BehindDetector::default(),
            loaded_model: None,
            requested_model: None,
            engine_models: BTreeMap::new(),
        }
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
        self.check_log();
        if let Some(since) = self.log.interrupted_since() {
            self.add_interruption(since);
        }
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

    /// The app crashed in this session, and nothing was heard until now.
    fn add_interruption(&mut self, since: DateTime<Utc>) {
        let now = Utc::now();
        let gap = u32::try_from((now - since).num_milliseconds().max(0)).unwrap_or(u32::MAX);
        let length = match gap / 1000 {
            seconds @ 0..120 => format!("{seconds} s"),
            seconds => format!("{} min", seconds / 60),
        };
        let text = format!("OpenComm was not running for {length}. Nothing was heard in that time");
        self.add_marker(SystemMarker::AppNotRunning, now, gap, None, &text);
    }

    fn deadline(&self) -> Option<Instant> {
        // The oldest is the first.
        let devices = self.device_waiters.first();
        let devices = devices.map(|(since, _)| *since + REQUEST_TIMEOUT);
        let changes = self.changes.front();
        let changes = changes.map(|change| change.since + choice::LIST_TIMEOUT);
        [
            self.throttle.deadline(),
            self.losses.deadline(),
            devices,
            changes,
            self.queue_check,
            self.log_retry,
            self.restart.at,
            Some(self.alive_at),
        ]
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
        self.continue_changes(None, now);
        while let Some(loss) = self.losses.due(now) {
            self.add_lost_audio(loss);
        }
        if self.queue_check.is_some_and(|at| now >= at) {
            self.check_queue(now);
        }
        if self.log_retry.is_some_and(|at| now >= at) {
            // The error stays in `trouble`.
            let _ = self.log.retry();
            self.log_retry = Some(now + LOG_RETRY);
            self.check_log();
            self.check_text_files();
        }
        if self.restart.at.is_some_and(|at| now >= at) {
            self.restart_capture();
        }
        if now >= self.alive_at {
            self.log.still_running(Utc::now());
            self.alive_at = now + ALIVE;
        }
    }

    /// Whether the transcription keeps up. Runs while audio comes in or speech waits.
    fn check_queue(&mut self, now: Instant) {
        let queue = self.parts.engine.snapshot().queue;
        let due = |at: Instant| now.saturating_duration_since(at) >= 2 * QUEUE_CHECK;
        if queue != self.queue && self.queue_published.is_none_or(due) {
            self.queue = queue;
            self.queue_published = Some(now);
            self.publish(AppEvent::QueueChanged(queue));
        }
        let behind = self.behind.update(queue.oldest_wait_ms, now);
        let known = |p: &Problem| p.kind == Source::TranscriptionBehind;
        if !behind {
            self.solved(Source::TranscriptionBehind);
        } else if !self.problems.iter().any(known) {
            // Without a number: the delay changes all the time, and this text stays.
            let error = ApiError::new(
                ErrorCode::Transcription,
                "the transcription is late; queue.oldest_wait_ms in the status has the delay",
            )
            .hint("this computer is too slow for the model or busy with something else: choose a faster model from list_models");
            self.report(Source::TranscriptionBehind, error);
        }
        let waits = queue != self.queue || queue.depth > 0 || queue.oldest_wait_ms > 0;
        let goes_on = behind || waits || self.parts.capture.status().state.is_active();
        self.queue_check = goes_on.then(|| now + QUEUE_CHECK);
    }

    fn watch_queue(&mut self) {
        self.queue_check
            .get_or_insert_with(|| Instant::now() + QUEUE_CHECK);
    }

    fn finish(&mut self, inbox: &Inbox, timeout: Duration) {
        inbox.close();
        self.capture_wanted = false;
        self.waiting_for_permission = false;
        self.unfinished = Some(BTreeMap::new());
        for change in self.changes.drain(..) {
            change.reply.send(Err(closing()));
        }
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
        self.add_remaining_losses();
        for (channel, speech) in self.unfinished.take().unwrap_or_default() {
            let cause = LossCause::Shutdown;
            let text = match speech.count {
                1 => losses::text(cause).to_owned(),
                count => format!("{} ({count} utterances)", losses::text(cause)),
            };
            let (marker, cause) = (SystemMarker::AudioMissed, Some(cause));
            let (since, total) = (speech.since, speech.total_ms);
            self.add_loss(marker, cause, since, total, Some(channel), &text);
        }
        // Also when an audio driver hangs and does not report the stop in time.
        self.capture_ended();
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
            .any(|p| p.kind == source && p.error == error)
        {
            return;
        }
        tracing::warn!("{source:?}: {}: {error}", error.code);
        let known = self.problems.iter().position(|p| p.kind == source);
        let since = known.map_or_else(Utc::now, |at| self.problems.remove(at).since);
        self.problems.push(Problem {
            kind: source,
            since,
            error: error.clone(),
        });
        self.publish(AppEvent::ProblemsChanged(self.problems.clone()));
        self.publish(AppEvent::Error(error));
    }

    fn problem(&self, source: Source) -> Option<&Problem> {
        self.problems.iter().find(|p| p.kind == source)
    }

    fn solved(&mut self, source: Source) {
        let before = self.problems.len();
        self.problems.retain(|p| p.kind != source);
        if self.problems.len() != before {
            self.publish(AppEvent::ProblemsChanged(self.problems.clone()));
        }
    }

    // ---------- inputs ----------

    fn handle(&mut self, input: Input) {
        match input {
            Input::Request(asked, reply) => self.request(asked, reply),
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

    fn request(&mut self, asked: Asked, reply: ReplySender) {
        let needs_devices = choice::needs_devices(&asked.request, self.config());
        // These must not overtake each other: a new device, then "start".
        let in_order = matches!(
            asked.request,
            Request::UpdateConfig(_) | Request::SetInput(_) | Request::StartCapture
        );
        if !needs_devices && !(in_order && !self.changes.is_empty()) {
            return self.run_request(asked, reply, None);
        }
        if self.changes.len() >= MAX_DEVICE_WAITERS {
            reply.send(Err(ApiError::new(
                ErrorCode::Busy,
                "the audio system does not answer",
            )));
            return;
        }
        self.changes.push_back(Waiting {
            since: Instant::now(),
            asked,
            reply,
        });
        if needs_devices {
            self.ask_for_devices();
        }
    }

    /// `devices` is the answer of the audio system, `None` while there is none.
    fn continue_changes(&mut self, devices: Option<&Result<DeviceList, AudioError>>, now: Instant) {
        while let Some(first) = self.changes.front() {
            let late = now.saturating_duration_since(first.since) >= choice::LIST_TIMEOUT;
            let needs_devices = choice::needs_devices(&first.asked.request, self.config());
            if needs_devices && devices.is_none() && !late {
                return;
            }
            let Some(change) = self.changes.pop_front() else {
                return;
            };
            let list = devices.and_then(|result| result.as_ref().ok());
            self.guarded(|c| c.run_request(change.asked, change.reply, list));
        }
    }

    fn run_request(&mut self, asked: Asked, reply: ReplySender, devices: Option<&DeviceList>) {
        if asked.is_too_late() {
            reply.send(Err(ApiError::new(
                ErrorCode::Timeout,
                "the app was busy for too long, so this request was given up and nothing was changed",
            )
            .hint("try it again")));
            return;
        }
        let Asked {
            request,
            from_agent,
            ..
        } = asked;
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
            Request::GetSessionMessages(query) => {
                if self.log.reader().needs_disk(query.limit) {
                    return self.on_file_thread(reply, move |reader| {
                        Ok(Response::Transcript(reader.newest(query.limit)?))
                    });
                }
                self.log
                    .reader()
                    .newest(query.limit)
                    .map(Response::Transcript)
                    .map_err(ApiError::from)
            }
            Request::ExportSession(export) => {
                return self.on_file_thread(reply, move |reader| {
                    let session = export.session_id.as_ref();
                    Ok(Response::Export(reader.export(session, export.format)?))
                });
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
                let job = self.log.prepare_query(&query, resolve);
                if job.needs_disk() {
                    return self
                        .on_file_thread(reply, move |_| Ok(Response::Transcript(job.run())));
                }
                Ok(Response::Transcript(job.run()))
            }
            request @ (Request::UpdateConfig(_) | Request::SetInput(_)) => {
                self.edit(request, from_agent, devices)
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
            request @ (Request::SetAlertsMuted(_) | Request::RestoreConfigFile) => {
                self.edit(request, false, None)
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
                    // The user is here now. Later, in the show, the question would be in the way.
                    self.ask_for_notifications();
                }
                Ok(self.status())
            }
            Request::StopCapture => {
                self.stop_capture();
                Ok(self.status())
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
                self.parts.platform.cancel_attention();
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
            | Request::GetTranscript(_)
            | Request::UpdateConfig(_)
            | Request::SetInput(_)
            | Request::ListAudioDevices
            | Request::TestAlert(_)
            | Request::ListSessions
            | Request::GetSessionMessages(_)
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
                "too many old session files are read at the same time",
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

    /// Every request that writes `config.toml`.
    fn edit(
        &mut self,
        mut request: Request,
        from_agent: bool,
        devices: Option<&DeviceList>,
    ) -> ApiResult {
        let had_issues = !self.store.issues().is_empty();
        // A file takes the place of the device.
        let running = self.capture_wanted && self.parts.file_input.is_none();
        // When nobody can check the new device and nothing is heard, there is nothing to protect: a
        // driver that hangs must not stop the user from choosing another device.
        let heard = || self.parts.capture.status().state == CaptureState::Running;
        let running = running && (devices.is_some() || heard());
        let warnings = choice::check(&mut request, self.store.active(), devices, running)?;
        let change = match &request {
            Request::UpdateConfig(update) => {
                if from_agent {
                    let trial = UpdateConfig {
                        dry_run: true,
                        ..update.clone()
                    };
                    protocol::agent_settings(Origin::Mcp, &self.store.update(&trial)?)?;
                }
                self.store.update(update)?
            }
            Request::SetInput(input) => self.store.set_input(input)?,
            Request::SetAlertsMuted(mute) => self.store.set_muted(mute.muted)?,
            Request::RestoreConfigFile => self.store.restore_file()?,
            _ => return Err(ApiError::new(ErrorCode::Internal, "not a change")),
        };
        if had_issues && self.store.issues().is_empty() {
            self.publish(AppEvent::ConfigInvalid(Vec::new()));
        }
        let mut reply = replies::update(&change);
        reply.warnings.extend(warnings);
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
            self.apply(change, false);
        }
        self.publish_file_state();
        Ok(Response::Update(reply))
    }

    fn reload(&mut self) {
        let had_issues = !self.store.issues().is_empty();
        match self.store.reload() {
            ReloadOutcome::Unchanged => {}
            ReloadOutcome::IssuesCleared => self.publish(AppEvent::ConfigInvalid(Vec::new())),
            ReloadOutcome::Changed(change) => {
                tracing::info!("config.toml changed: {}", change.changed.join(", "));
                if let Some(backup) = &change.backup {
                    tracing::info!("the version before: {}", backup.display());
                }
                if had_issues {
                    self.publish(AppEvent::ConfigInvalid(Vec::new()));
                }
                self.apply(change, false);
            }
            ReloadOutcome::Invalid(issues) => {
                let list: Vec<_> = issues.iter().map(ToString::to_string).collect();
                tracing::warn!("config.toml is invalid: {}", list.join("; "));
                self.publish(AppEvent::ConfigInvalid(issues));
            }
        }
        self.publish_file_state();
        // Its real name decides whether two inputs are called like this one.
        if self.store.wants_inputs() {
            self.ask_for_devices();
        }
    }

    fn publish_file_state(&mut self) {
        let state = (self.store.unused().to_vec(), self.store.only_defaults());
        if self.file_state != state {
            self.file_state = state.clone();
            let (unused, only_defaults) = state;
            self.publish(AppEvent::ConfigFileState {
                unused,
                only_defaults,
            });
        }
    }

    /// Hands a new configuration to everyone who works with it. `same_device` when the capture found
    /// its device under another id: then nothing has to be opened again.
    fn apply(&mut self, change: ConfigChange, same_device: bool) {
        let (old, new) = (&change.old, &change.new);
        self.config_tx.send_replace(new.clone());

        if old.alerts.keywords != new.alerts.keywords {
            self.keywords = KeywordMatcher::new(&new.alerts.keywords);
        }
        if new.alerts.muted || !new.alerts.notification {
            self.throttle.forget_waiting();
        }
        if new.alerts.muted && !old.alerts.muted {
            self.parts.platform.cancel_attention();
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
                // The user still wants to hear something: the next device starts at once.
                (Some(_), None) => self.stop_stream(),
                (None, None) => {}
                (Some(old), Some(new)) if same_device || old.device == new.device => {
                    if old.device_name_shared != new.device_name_shared {
                        // The device stays open. A capture that is not active gets it with its start.
                        if !self.waiting_for_permission
                            && self.parts.capture.status().state.is_active()
                        {
                            self.parts.capture.start(new);
                        }
                    } else if old.channels != new.channels {
                        self.parts.capture.set_channels(new.channels);
                    }
                }
                // The microphone permission may still be open.
                (None, Some(_)) => {
                    if let Err(error) = self.start_capture() {
                        self.report(Source::Capture, error);
                    }
                }
                (_, Some(new)) if !self.waiting_for_permission => self.start_stream(new),
                _ => {}
            }
        }
        if (&old.transcription.model, old.transcription.threads)
            != (&new.transcription.model, new.transcription.threads)
        {
            self.load_configured_model();
        }
        self.check_input();
        let device_changed = old.input.device != new.input.device;
        self.publish(AppEvent::ConfigChanged {
            config: new.clone(),
            revision: change.revision,
            changed: change.changed,
            effects: change.effects,
        });
        // An active capture tells it itself.
        if device_changed && !self.parts.capture.status().state.is_active() {
            self.publish(AppEvent::CaptureChanged(self.capture_status()));
        }
    }

    // ---------- capture ----------

    fn capture_request(&self, config: &Config) -> Option<CaptureRequest> {
        match &self.parts.file_input {
            Some(name) => Some(CaptureRequest {
                device: name.clone(),
                device_name: None,
                device_name_shared: false,
                channels: config.enabled_channels().map(|c| c.index).collect(),
            }),
            None => CaptureRequest::from_config(config),
        }
    }

    /// Reports what is missing in the configuration while the user wants to hear something. Call it
    /// after every change of the configuration and of `capture_wanted`.
    fn check_input(&mut self) {
        let config = self.config();
        let no_device =
            self.capture_wanted && self.parts.file_input.is_none() && config.input.device.is_none();
        let no_channels = self.capture_wanted && config.enabled_channels().next().is_none();
        let known = |c: &Self| {
            [Source::NoInputDevice, Source::NoChannels].map(|kind| c.problem(kind).is_some())
        };
        let before = known(self);
        if no_device {
            let error = ApiError::new(
                ErrorCode::NoInputDevice,
                "no input device is set; nothing is heard until one is chosen",
            )
            .hint("call list_audio_devices, ask the user, then call set_input");
            self.report(Source::NoInputDevice, error);
        } else {
            self.solved(Source::NoInputDevice);
        }
        if no_channels {
            let error = ApiError::new(
                ErrorCode::InvalidConfig,
                "no channel is enabled; nothing is transcribed until one is",
            )
            .hint("add or enable a channel with set_input");
            self.report(Source::NoChannels, error);
        } else {
            self.solved(Source::NoChannels);
        }
        // The reason in it changed.
        if known(self) != before {
            self.publish(AppEvent::CaptureChanged(self.capture_status()));
        }
        self.mark_channels(no_channels, no_device);
    }

    /// For whoever only reads the log, such as an agent that waits for messages: one marker when nothing
    /// is transcribed any more and one when a channel is on again. The end of the capture ends it too, see
    /// [`capture_ended`](Self::capture_ended). Without a device there is nothing to listen to.
    fn mark_channels(&mut self, no_channels: bool, no_device: bool) {
        let now = Utc::now();
        if no_channels {
            if self.no_channel_since.is_none() && !no_device {
                self.no_channel_since = Some(now);
                let text = "No channel is on. Nothing is transcribed";
                self.add_marker(SystemMarker::NoChannelOn, now, 0, None, text);
            }
        } else if self.capture_wanted
            && let Some(since) = self.no_channel_since.take()
        {
            let length = (now - since).num_milliseconds().max(0);
            let length = u32::try_from(length).unwrap_or(u32::MAX);
            let text = "A channel is on again";
            self.add_marker(SystemMarker::ChannelOn, now, length, None, text);
        }
    }

    /// One marker, however the capture ended, when the log says that it started or that no channel is
    /// on. The device may never have opened.
    fn capture_ended(&mut self) {
        let announced = std::mem::take(&mut self.capture_announced);
        if self.no_channel_since.take().is_some() || announced {
            let marker = SystemMarker::CaptureStopped;
            self.add_marker(marker, Utc::now(), 0, None, "Capture stopped");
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
                self.check_input();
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
        self.start_stream(request);
        self.check_input();
        Ok(())
    }

    fn start_stream(&mut self, request: CaptureRequest) {
        // It belonged to the device before.
        self.solved(Source::InputDevice);
        self.restart.at = None;
        self.parts.engine.start();
        self.parts.capture.start(request);
    }

    /// Without another word of the user the next device does not start: see `capture_wanted`.
    fn stop_stream(&mut self) {
        if std::mem::take(&mut self.waiting_for_permission) {
            self.publish(AppEvent::CaptureChanged(self.capture_status()));
            self.capture_ended();
            return;
        }
        // It ended by itself before, so no "stopped" follows.
        if !self.parts.capture.status().state.is_active() {
            self.capture_ended();
        }
        self.restart.at = None;
        self.restart.delay = FIRST_RESTART_DELAY;
        self.outage = None;
        self.solved(Source::Capture);
        self.solved(Source::InputDevice);
        // In this order the last words still reach the engine.
        self.parts.capture.stop();
        self.parts.engine.stop();
    }

    /// The capture ended although the user wants it, for example because of a bug in a driver.
    fn capture_gave_up(&mut self, status: &CaptureStatus) {
        let now = Instant::now();
        let healthy = |since: Instant| now.saturating_duration_since(since) >= HEALTHY_AFTER;
        if self.restart.running_since.take().is_some_and(healthy) {
            self.restart.delay = FIRST_RESTART_DELAY;
        }
        self.restart.at = Some(now + self.restart.delay);
        self.restart.delay = (2 * self.restart.delay).min(MAX_RESTART_DELAY);

        let reason = status.reason.as_deref().unwrap_or("unknown reason");
        let error = ApiError::new(
            ErrorCode::Audio,
            format!("the audio capture ended by itself: {reason}"),
        )
        .hint("it is started again automatically. If this goes on, restart OpenComm");
        self.report(Source::Capture, error);
        if self.outage.is_some() {
            return;
        }
        let since = Utc::now();
        self.outage = Some(Outage {
            since,
            device_lost: false,
        });
        let config = self.config();
        let input = &config.input;
        let name = status.device_name.as_ref().or(input.device_name.as_ref());
        let device_name = name.or(input.device.as_ref()).cloned().unwrap_or_default();
        self.publish(AppEvent::DeviceLost {
            device_name: device_name.clone(),
            at: since,
        });
        let text = format!("The capture of {device_name} ended by itself. Starting it again");
        self.add_marker(SystemMarker::DeviceLost, since, 0, None, &text);
        self.alert_device_lost(text);
    }

    fn restart_capture(&mut self) {
        self.restart.at = None;
        if !self.capture_wanted || self.parts.capture.status().state.is_active() {
            return;
        }
        if let Some(request) = self.capture_request(self.config()) {
            self.parts.engine.start();
            self.parts.capture.start(request);
        }
    }

    /// The audio thread found the device, perhaps under a new id. Saves what it opened.
    fn device_opened(&mut self, status: &CaptureStatus) {
        self.restart.running_since.get_or_insert_with(Instant::now);
        self.solved(Source::Capture);
        self.solved(Source::InputDevice);
        if let Some(outage) = self.outage.take_if(|outage| !outage.device_lost) {
            self.add_recovered(outage.since, 0, status.device_name.clone());
        }
        // A late report of the device before must not undo a new choice.
        if self.parts.file_input.is_some() || self.parts.capture.status().device != status.device {
            return;
        }
        let (Some(id), Some(name)) = (&status.device, &status.device_name) else {
            return;
        };
        let result = self
            .store
            .remember_device(id, name, status.device_name_shared);
        self.input_remembered(result);
    }

    /// The capture saw two inputs with the name of the device. It may run or wait for the device.
    fn shared_name_seen(&mut self, status: &CaptureStatus) {
        let Some(id) = &status.device else { return };
        let name = status.device_name.as_ref().unwrap_or(id);
        let input = &self.config().input;
        // A late report of the device before says nothing about a new choice.
        let is_chosen = [&input.device, &input.device_name]
            .into_iter()
            .flatten()
            .any(|known| known == id || known == name);
        if self.parts.file_input.is_some() || !is_chosen {
            return;
        }
        let result = self.store.remember_device(id, name, true);
        self.input_remembered(result);
    }

    /// For every list of devices that arrives.
    fn saw_inputs(&mut self, list: &DeviceList) {
        let result = self.store.saw_inputs(list);
        self.input_remembered(result);
    }

    /// The app saved by itself what it found out about the input device.
    fn input_remembered(&mut self, result: Result<Option<ConfigChange>, ConfigStoreError>) {
        match result {
            Ok(Some(change)) if change.applied => self.apply(change, true),
            Ok(_) => {}
            Err(e) => tracing::warn!("the input device cannot be saved: {e}"),
        }
    }

    fn add_recovered(&mut self, since: DateTime<Utc>, missed_ms: u64, name: Option<String>) {
        let now = Utc::now();
        let gone = u64::try_from((now - since).num_milliseconds()).unwrap_or(0);
        let (missed_ms, device_name) = (missed_ms.max(gone), name.unwrap_or_default());
        let text = format!("{device_name} sends audio again");
        self.publish(AppEvent::DeviceRecovered {
            device_name,
            missed_ms,
        });
        let missed = u32::try_from(missed_ms).unwrap_or(u32::MAX);
        self.add_marker(SystemMarker::DeviceRecovered, now, missed, None, &text);
    }

    fn add_lost_audio(&mut self, loss: losses::Loss) {
        let (marker, text) = (SystemMarker::AudioMissed, losses::text(loss.cause));
        self.add_loss(marker, Some(loss.cause), loss.at, loss.lost_ms, None, text);
    }

    fn add_remaining_losses(&mut self) {
        for loss in self.losses.rest() {
            self.add_lost_audio(loss);
        }
    }

    /// Once, and only when the user starts something.
    fn ask_for_notifications(&mut self) {
        let platform = &self.parts.platform;
        if !self.config().alerts.notification
            || platform.notification_permission() != PermissionState::NotDetermined
        {
            return;
        }
        self.ask_notifications = self.waiting_for_permission;
        if !self.waiting_for_permission {
            platform.request_notification_permission();
        }
    }

    fn microphone_answered(&mut self, state: PermissionState) {
        if !std::mem::take(&mut self.waiting_for_permission) {
            return;
        }
        let ask_notifications = std::mem::take(&mut self.ask_notifications);
        self.capture_wanted = false;
        let result = if state.allows_use() {
            if ask_notifications {
                self.ask_for_notifications();
            }
            self.start_capture()
        } else {
            Err(AudioError::PermissionDenied.into())
        };
        if let Err(error) = result {
            self.report(Source::Capture, error);
            self.publish(AppEvent::CaptureChanged(self.capture_status()));
            self.check_input();
            self.capture_ended();
        }
    }

    fn stop_capture(&mut self) {
        self.start_with_model = false;
        self.ask_notifications = false;
        self.capture_wanted = false;
        self.check_input();
        self.stop_stream();
    }

    fn capture_status(&self) -> CaptureStatus {
        self.complete_capture(self.parts.capture.status())
    }

    /// Adds what the audio thread does not know.
    fn complete_capture(&self, mut status: CaptureStatus) -> CaptureStatus {
        if self.waiting_for_permission {
            status.state = CaptureState::Starting;
            status.reason = Some("waiting for the microphone permission".into());
        } else if self.restart.at.is_some() && !status.state.is_active() {
            // It starts again by itself in a moment.
            status.state = CaptureState::Reconnecting;
        }
        if let Some(file) = &self.parts.file_input {
            // Before the first start the capture does not know it.
            status.device.get_or_insert_with(|| file.clone());
        } else {
            let input = &self.config().input;
            // The capture goes on naming the device that it had.
            let is_old =
                self.waiting_for_permission || !status.state.is_active() || status.device.is_none();
            if is_old {
                if status.device != input.device {
                    status.device.clone_from(&input.device);
                    status.device_name = None;
                }
                status.device_name_shared = input.device_name_shared;
            }
            if status.device == input.device && status.device_name.is_none() {
                status.device_name.clone_from(&input.device_name);
            }
        }
        if self.capture_wanted {
            status.reason = status
                .reason
                .take()
                .or_else(|| self.silence_reason(&status));
        }
        status
    }

    /// Why nothing is heard although the user wants it, when the audio thread gave no reason.
    fn silence_reason(&self, status: &CaptureStatus) -> Option<String> {
        let first = |kinds: &[Source]| {
            let mut found = kinds.iter().filter_map(|kind| self.problem(*kind));
            found.next().map(|problem| problem.error.message.clone())
        };
        let missing = first(&[Source::NoInputDevice, Source::NoChannels]);
        if missing.is_some() || status.state == CaptureState::Running {
            return missing;
        }
        first(&[Source::Capture, Source::InputDevice, Source::AudioDriver]).or_else(|| {
            let text = if status.slow {
                "the device is being opened, which takes longer than usual"
            } else {
                "the device is being opened"
            };
            Some(text.into())
        })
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
            CaptureEvent::State(status) => self.capture_changed(status),
            CaptureEvent::DeviceLost {
                device_name,
                failure,
                reason,
            } => {
                let error = device_error(&device_name, failure, &reason);
                let text = match failure {
                    DeviceFailure::NotConnected if self.capture_announced => {
                        format!("{device_name} was disconnected. Waiting for it")
                    }
                    DeviceFailure::NotConnected => {
                        format!("{device_name} is not connected. Waiting for it")
                    }
                    _ => format!("{}. Trying again", error.message),
                };
                if self.capture_wanted {
                    self.report(Source::InputDevice, error);
                }
                // The marker and the alert were there when the capture ended by itself.
                if let Some(outage) = &mut self.outage {
                    outage.device_lost = true;
                    return;
                }
                self.publish(AppEvent::DeviceLost {
                    device_name,
                    at: now,
                });
                self.add_marker(SystemMarker::DeviceLost, now, 0, None, &text);
                self.alert_device_lost(text);
            }
            CaptureEvent::DeviceRecovered {
                device_name,
                missed_ms,
            } => {
                let outage = self.outage.take().map_or(now, |outage| outage.since);
                self.add_recovered(outage, missed_ms, Some(device_name));
            }
            CaptureEvent::FormatChanged {
                sample_rate_hz,
                channels,
            } => {
                let text = format!("The device now has {channels} inputs at {sample_rate_hz} Hz");
                self.add_marker(SystemMarker::DeviceFormatChanged, now, 0, None, &text);
            }
            // The marker follows in `tick`.
            CaptureEvent::AudioLost { cause, lost_ms, at } => self.losses.add(cause, lost_ms, at),
        }
    }

    fn capture_changed(&mut self, status: CaptureStatus) {
        let now = Utc::now();
        let state = status.state;
        // The status of now, because a stop and a start may have followed each other quickly.
        let gave_up = state == CaptureState::Stopped
            && self.capture_wanted
            && !self.waiting_for_permission
            && self.parts.file_input.is_none()
            && self.config().input.device.is_some()
            && !self.parts.capture.status().state.is_active();
        if gave_up {
            self.capture_gave_up(&status);
        }
        self.set_keep_awake(if state.is_active() || gave_up {
            KeepAwake::SystemAndDisplay
        } else {
            KeepAwake::Off
        });
        if status.driver_stuck {
            let error = ApiError::new(ErrorCode::Audio, "the audio driver does not answer")
                .hint("disconnect the device and connect it again, or restart the computer");
            self.report(Source::AudioDriver, error);
        } else {
            self.solved(Source::AudioDriver);
        }
        self.update_device_problem(&status);
        if status.device_name_shared {
            self.shared_name_seen(&status);
        }
        let shown = self.complete_capture(status.clone());
        self.publish(AppEvent::CaptureChanged(shown));
        self.watch_queue();
        match state {
            CaptureState::Running => {
                if !std::mem::replace(&mut self.capture_announced, true) {
                    let name = status.device_name.as_ref().or(status.device.as_ref());
                    let name = name.map_or("", String::as_str);
                    let text = format!("Capture started on {name}");
                    self.add_marker(SystemMarker::CaptureStarted, now, 0, None, &text);
                }
                self.device_opened(&status);
            }
            CaptureState::Stopped => {
                self.restart.running_since = None;
                // `finish` writes them after the last words.
                if self.unfinished.is_some() {
                    return;
                }
                self.add_remaining_losses();
                // A file ends by itself, and without a device there is nothing to wait for.
                let ended = !self.capture_wanted
                    || self.parts.file_input.is_some()
                    || self.config().input.device.is_none();
                if ended {
                    self.capture_ended();
                }
            }
            CaptureState::Starting | CaptureState::Reconnecting => {}
        }
    }

    /// `DeviceLost` comes once for each outage, but its cause can change: a device that is connected
    /// again may not open. No new alert for that.
    fn update_device_problem(&mut self, status: &CaptureStatus) {
        let (Some(failure), Some(reason), Some(name)) = (
            status.failure,
            status.reason.as_deref(),
            status.device_name.as_ref().or(status.device.as_ref()),
        ) else {
            return;
        };
        let error = device_error(name, failure, reason);
        let mut problems = self.problems.iter_mut();
        let known = problems.find(|p| p.kind == Source::InputDevice);
        if let Some(problem) = known
            && problem.error != error
        {
            tracing::warn!("{:?}: {}: {error}", problem.kind, error.code);
            problem.error = error;
            self.publish(AppEvent::ProblemsChanged(self.problems.clone()));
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
        self.ask_for_devices();
    }

    fn ask_for_devices(&mut self) {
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
        self.continue_changes(Some(&result), Instant::now());
        // After the changes, so that a new choice is compared with the list it was checked with.
        if let Ok(list) = &result {
            self.saw_inputs(list);
        }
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
            } => {
                self.watch_queue();
                self.publish(AppEvent::SpeechStarted {
                    utterance,
                    channel,
                    started_at,
                });
            }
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
            // The text can be empty: somebody spoke, and the model understood nothing.
            EngineEvent::Transcribed(speech) => {
                let text = speech.transcript.text;
                let new = NewMessage {
                    time: speech.started_at,
                    kind: MessageKind::Speech,
                    marker: None,
                    loss: None,
                    channel: Some(speech.channel),
                    sender: self.sender(speech.channel),
                    language: guess_language(&text),
                    // Also in an unclear text: a missed call is worse than a doubtful alert.
                    keywords: self.keywords.find(&text),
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
        let Some(cause) = reason.loss_cause() else {
            return;
        };
        if cause == LossCause::Shutdown
            && let Some(unfinished) = &mut self.unfinished
        {
            let speech = unfinished.entry(channel).or_insert(Unfinished {
                since: started_at,
                count: 0,
                total_ms: 0,
            });
            speech.since = speech.since.min(started_at);
            speech.count += 1;
            speech.total_ms = speech.total_ms.saturating_add(duration_ms);
            return;
        }
        let marker = if cause == LossCause::EngineError {
            SystemMarker::TranscriptionFailed
        } else {
            SystemMarker::AudioMissed
        };
        let (cause, text) = (Some(cause), losses::text(cause));
        self.add_loss(marker, cause, started_at, duration_ms, Some(channel), text);
        // A failed load already gave a better explanation.
        if reason == DropReason::NoModel && !self.problems.iter().any(|p| p.kind == Source::Model) {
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
        self.add_loss(marker, None, time, duration_ms, channel, text);
    }

    fn add_loss(
        &mut self,
        marker: SystemMarker,
        cause: Option<LossCause>,
        time: DateTime<Utc>,
        duration_ms: u32,
        channel: Option<ChannelIndex>,
        text: &str,
    ) {
        let mut new = NewMessage::system(marker, time, text);
        new.loss = cause;
        new.duration_ms = duration_ms;
        if let Some(channel) = channel {
            new.channel = Some(channel);
            new.sender = self.sender(channel);
        }
        self.add_message(new, None);
    }

    /// Saves the message, then shows it.
    fn add_message(&mut self, new: NewMessage, utterance: Option<UtteranceId>) -> Arc<Message> {
        let restored = new.marker == Some(SystemMarker::LogRestored);
        let appended = self.log.append(new);
        let message = Arc::new(appended.message);
        self.last_id_tx.send_replace(message.id);
        self.publish(AppEvent::Message {
            message: message.clone(),
            utterance,
        });
        if let Err(e) = &appended.saved {
            tracing::debug!("message {} is only in memory: {e}", message.id);
        }
        // The marker itself must not lead to the next one.
        let told = self.check_log();
        self.check_text_files();
        if !told && appended.recreated && !restored {
            let text = format!(
                "The log file had been moved or deleted. A new one was made in {}",
                self.parts.paths.sessions.display()
            );
            let text = match appended.not_restored {
                0 => text,
                missing => format!("{text}, without {missing} older messages"),
            };
            self.add_marker(SystemMarker::LogRestored, Utc::now(), 0, None, &text);
        }
        message
    }

    /// Reports whether messages are saved. Returns true when it added the marker that they are
    /// saved again.
    fn check_log(&mut self) -> bool {
        if let Some(trouble) = self.log.trouble() {
            self.log_trouble.get_or_insert(trouble.since);
            self.log_retry
                .get_or_insert_with(|| Instant::now() + LOG_RETRY);
            let sessions = self.parts.paths.sessions.display();
            let error = trouble.error.hint(format!(
                "messages are only in memory and are lost when the app closes. Free some disk space or repair the folder {sessions}; the app tries again every {} s",
                LOG_RETRY.as_secs()
            ));
            self.report(Source::Log, error);
            return false;
        }
        self.log_retry = None;
        let Some(since) = self.log_trouble.take() else {
            return false;
        };
        self.solved(Source::Log);
        let now = Utc::now();
        let length = u32::try_from((now - since).num_milliseconds()).unwrap_or(0);
        let text = format!(
            "Messages are saved again in {}",
            self.parts.paths.sessions.display()
        );
        self.add_marker(SystemMarker::LogRestored, now, length, None, &text);
        true
    }

    /// After `check_log`. The messages are safe, so this trouble never adds a marker.
    fn check_text_files(&mut self) {
        let Some(trouble) = self.log.text_trouble() else {
            self.solved(Source::TextFiles);
            return;
        };
        let error = trouble.error.clone().hint(format!(
            "the session itself is saved; only this text file is not. The app tries again every {} s and then writes the file anew, without a gap",
            LOG_RETRY.as_secs()
        ));
        self.log_retry
            .get_or_insert_with(|| Instant::now() + LOG_RETRY);
        self.report(Source::TextFiles, error);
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
                AlertLevel::Normal => (format!("channel-{channel}"), None),
                AlertLevel::Keyword => {
                    let mut words: Vec<_> = message
                        .keywords
                        .iter()
                        .map(|k| k.keyword.as_str())
                        .collect();
                    words.dedup();
                    let doubt = if message.unclear { " (unclear)" } else { "" };
                    let subtitle = format!("{}{doubt}", words.join(", "));
                    (format!("channel-{channel}-keyword"), Some(subtitle))
                }
            };
            let notification = Notification {
                tag,
                group: NOTIFICATION_GROUP.into(),
                title: message.sender.clone(),
                subtitle,
                body: message.readable_text().to_owned(),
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
                match self.parts.platform.notification_permission() {
                    state if state.allows_use() => "notification",
                    PermissionState::NotDetermined => {
                        "no notification (macOS has not asked for the permission yet: allow it in the alert settings, or start capture)"
                    }
                    _ => "no notification (not allowed in System Settings)",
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
            (PermissionState::NotDetermined, PermissionKind::Notifications)
                if self.waiting_for_permission =>
            {
                self.ask_notifications = true;
                return ack("the system asks the user after the microphone question");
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
                self.check_backend(&id, error);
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
                    self.solved(Source::ModelOnProcessor);
                }
            }
        }
        self.publish_model(&id);
    }

    /// `error` is why the engine did not use the graphics processor.
    fn check_backend(&mut self, id: &str, error: Option<String>) {
        let on_processor =
            self.parts.engine.snapshot().backend == Some(ModelBackend::Processor) && EXPECTS_GPU;
        if error.is_none() && !on_processor {
            return self.solved(Source::ModelOnProcessor);
        }
        let reason = error.map(|e| format!(": {e}")).unwrap_or_default();
        let error = ApiError::new(
            ErrorCode::Transcription,
            format!("model {id:?} runs on the processor, which is slow{reason}"),
        )
        .hint("restart OpenComm when no show is running, or choose a smaller model");
        self.report(Source::ModelOnProcessor, error);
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
        let backend = self.parts.engine.snapshot().backend;
        match self.model_info(&id) {
            Ok(info) => ModelStatus {
                id,
                state: info.state,
                progress: info
                    .progress
                    .filter(|_| info.state == ModelState::Downloading),
                error: info.error,
                loaded_id,
                backend,
            },
            Err(e) => ModelStatus {
                id,
                state: ModelState::Failed,
                progress: None,
                error: Some(e.message),
                loaded_id,
                backend,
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
            config_only_defaults: self.store.only_defaults(),
            config_unused: self.store.unused().to_vec(),
            mcp_http: self.mcp_http.clone(),
            permissions: Permissions {
                microphone: self.parts.platform.microphone_permission(),
                notifications: self.parts.platform.notification_permission(),
            },
            last_error: self.problems.last().map(|p| p.error.clone()),
            problems: self.problems.clone(),
        }))
    }
}
