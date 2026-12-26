//! A complete app with invented audio, engine, models and operating system, for the tests and for
//! `examples/fake_app.rs`.

#![allow(dead_code, reason = "each test uses another part")]

use chrono::Utc;
use opencomm_control::{
    AgentServer, ConfigWatcher, ControllerHandle, ControllerParts, controller, inbox,
};
use opencomm_core::{
    api::{
        ApiError, ApiResult, DeviceList, InputDevice, ModelInfo, OutputDevice, Request, Response,
    },
    backend::AppBackend,
    events::{
        AlertLevel, CaptureEvent, DropReason, EngineEvent, EventSink, ModelEvent,
        TranscribedUtterance,
    },
    levels::{Level, Meters},
    model::{ChannelIndex, UtteranceId},
    paths::AppPaths,
    status::{
        CaptureState, CaptureStatus, DeviceFailure, ModelState, PermissionState, QueueStatus,
        Status,
    },
    traits::{
        AlertTone, AppWindow, AudioDevices, AudioError, CaptureControl, CaptureRequest,
        EngineControl, EngineSettings, EngineSnapshot, KeepAwake, ModelCatalog, ModelError,
        ModelSpec, Notification, Platform, PlatformError, SettingsPane, ToneCallback, Transcript,
    },
};
use std::{
    fs::File,
    io,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

pub const DANTE: &str = "coreaudio:DVS-0001";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn channel(number: u16) -> ChannelIndex {
    ChannelIndex::new(number).expect("a valid channel number")
}

// ---------- audio ----------

pub struct FakeDevices;

impl AudioDevices for FakeDevices {
    fn list(&self) -> Result<DeviceList, AudioError> {
        let output = |id: &str, name: &str, is_internal_speaker: bool| OutputDevice {
            id: id.into(),
            name: name.into(),
            is_default: !is_internal_speaker,
            is_internal_speaker,
        };
        Ok(DeviceList {
            inputs: vec![
                InputDevice {
                    id: DANTE.into(),
                    name: "Dante Virtual Soundcard".into(),
                    channels: 64,
                    sample_rate_hz: 48_000,
                    is_default: false,
                },
                InputDevice {
                    id: "coreaudio:BuiltInMic".into(),
                    name: "MacBook Pro Microphone".into(),
                    channels: 1,
                    sample_rate_hz: 48_000,
                    is_default: true,
                },
            ],
            outputs: vec![
                output("coreaudio:FOH", "FOH Interface", false),
                output("coreaudio:Speaker", "MacBook Pro Speakers", true),
            ],
        })
    }
}

/// Inputs with an id like "box-1" have the name [`STAGE_BOX`], others are called like their id. The
/// tests plug them in and out.
#[derive(Default)]
pub struct StageBoxes(Mutex<Vec<&'static str>>);

pub const STAGE_BOX: &str = "Stage box";

impl StageBoxes {
    pub fn plug(&self, ids: &[&'static str]) {
        *lock(&self.0) = ids.to_vec();
    }
}

impl AudioDevices for StageBoxes {
    fn list(&self) -> Result<DeviceList, AudioError> {
        let input = |id: &&str| InputDevice {
            id: (*id).into(),
            name: if id.starts_with("box") { STAGE_BOX } else { id }.into(),
            channels: 8,
            sample_rate_hz: 48_000,
            is_default: false,
        };
        Ok(DeviceList {
            inputs: lock(&self.0).iter().map(input).collect(),
            outputs: vec![],
        })
    }
}

/// An audio driver that never answers.
pub struct HungDevices;

impl AudioDevices for HungDevices {
    fn list(&self) -> Result<DeviceList, AudioError> {
        loop {
            std::thread::park();
        }
    }
}

pub struct FakeCapture {
    /// `stop` never becomes `Stopped`, as with an audio driver that hangs.
    pub hangs: AtomicBool,
    events: EventSink<CaptureEvent>,
    meters: Arc<Meters>,
    status: Mutex<CaptureStatus>,
    devices: Arc<dyn AudioDevices>,
    request: Mutex<Option<CaptureRequest>>,
    pub calls: Mutex<Vec<String>>,
}

impl FakeCapture {
    fn set(&self, status: CaptureStatus) {
        *lock(&self.status) = status.clone();
        (self.events)(CaptureEvent::State(status));
    }

    /// Opens the wanted device again, as after a change in the list of devices. Remembers a shared name
    /// and the id that it opened, as [`CaptureControl::start`] promises.
    pub fn look(&self) {
        let Some(mut request) = lock(&self.request).clone() else {
            return;
        };
        let list = self.devices.list().unwrap_or_default();
        let name = request.device_name.as_ref().unwrap_or(&request.device);
        request.device_name_shared |= list.shares_name(name);
        let found = list.find_input_device(
            &request.device,
            request.device_name.as_deref(),
            request.device_name_shared,
        );
        let since = Some(Utc::now());
        let device_name_shared = request.device_name_shared;
        let status = match found {
            Ok(found) => {
                request.device.clone_from(&found.id);
                self.meters.begin(found.channels);
                for c in &request.channels {
                    let level = Level {
                        peak_dbfs: -30.0,
                        rms_dbfs: -40.0,
                        hold_dbfs: -20.0,
                    };
                    self.meters.set_level(*c, level);
                }
                CaptureStatus {
                    state: CaptureState::Running,
                    device: Some(found.id.clone()),
                    device_name: Some(found.name.clone()),
                    device_name_shared,
                    sample_rate_hz: Some(found.sample_rate_hz),
                    device_channels: Some(found.channels),
                    since,
                    ..Default::default()
                }
            }
            Err(e) => CaptureStatus {
                state: CaptureState::Reconnecting,
                device: Some(request.device.clone()),
                device_name: request.device_name.clone(),
                device_name_shared,
                since,
                reason: Some(e.message),
                ..Default::default()
            },
        };
        *lock(&self.request) = Some(request);
        self.set(status);
    }

    /// The audio thread ends although nobody asked for it.
    pub fn give_up(&self) {
        self.set(CaptureStatus::default());
    }

    /// Capture is stopped, and its status has the last device.
    pub fn keep_name(&self, id: &str, name: &str, shared: bool) {
        self.set(CaptureStatus {
            device: Some(id.into()),
            device_name: Some(name.into()),
            device_name_shared: shared,
            ..Default::default()
        });
    }

    /// The audio driver does not answer any more.
    pub fn get_stuck(&self) {
        let status = self.status();
        self.set(CaptureStatus {
            state: CaptureState::Reconnecting,
            driver_stuck: true,
            ..status
        });
    }

    /// The device gives no audio, and the audio thread goes on trying.
    pub fn fail(&self, failure: DeviceFailure, reason: &str) {
        let status = self.status();
        self.set(CaptureStatus {
            state: CaptureState::Reconnecting,
            failure: Some(failure),
            reason: Some(reason.into()),
            ..status
        });
    }

    pub fn send(&self, event: CaptureEvent) {
        (self.events)(event);
    }

    pub fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.calls))
    }
}

impl CaptureControl for FakeCapture {
    fn start(&self, request: CaptureRequest) {
        let by_id = if request.device_name_shared {
            " by its id only"
        } else {
            ""
        };
        lock(&self.calls).push(format!("start {}{by_id}", request.device));
        *lock(&self.request) = Some(request);
        self.look();
    }

    fn stop(&self) {
        lock(&self.calls).push("stop".into());
        // Nothing is reported when the capture had ended before.
        if self.hangs.load(SeqCst) || !self.status().state.is_active() {
            return;
        }
        self.meters.end();
        self.set(CaptureStatus::default());
    }

    fn set_channels(&self, channels: Vec<ChannelIndex>) {
        let numbers: Vec<_> = channels.iter().map(|c| c.number()).collect();
        lock(&self.calls).push(format!("channels {numbers:?}"));
    }

    fn status(&self) -> CaptureStatus {
        lock(&self.status).clone()
    }
}

// ---------- engine ----------

pub struct FakeEngine {
    events: EventSink<EngineEvent>,
    next: AtomicU64,
    loaded: Mutex<Option<String>>,
    pub calls: Mutex<Vec<String>>,
    pub queue: Mutex<QueueStatus>,
    /// Speech that waits: `shutdown` reports it as not transcribed.
    pub waiting: Mutex<Vec<(ChannelIndex, u32)>>,
}

impl FakeEngine {
    /// Someone speaks: all events of one utterance.
    pub fn say(&self, channel: ChannelIndex, text: &str) {
        self.say_with_audio(channel, text, None);
    }

    pub fn say_with_audio(&self, channel: ChannelIndex, text: &str, audio: Option<Arc<[f32]>>) {
        self.transcribe(channel, text, audio, false, 300);
    }

    pub fn say_unclear(&self, channel: ChannelIndex, text: &str) {
        self.transcribe(channel, text, None, true, 300);
    }

    pub fn say_after(&self, channel: ChannelIndex, text: &str, latency_ms: u32) {
        self.transcribe(channel, text, None, false, latency_ms);
    }

    fn transcribe(
        &self,
        channel: ChannelIndex,
        text: &str,
        audio: Option<Arc<[f32]>>,
        unclear: bool,
        latency_ms: u32,
    ) {
        let utterance = UtteranceId(self.next.fetch_add(1, SeqCst));
        let started_at = Utc::now();
        (self.events)(EngineEvent::SpeechStarted {
            utterance,
            channel,
            started_at,
        });
        (self.events)(EngineEvent::SpeechEnded {
            utterance,
            channel,
            duration_ms: 1200,
        });
        (self.events)(EngineEvent::Transcribing { utterance, channel });
        (self.events)(EngineEvent::Transcribed(TranscribedUtterance {
            utterance,
            channel,
            started_at,
            duration_ms: 1200,
            latency_ms,
            transcript: Transcript {
                text: text.into(),
                unclear,
                ..Default::default()
            },
            continued: false,
            audio,
        }));
    }

    pub fn drop_speech(&self, channel: ChannelIndex, reason: DropReason) {
        self.drop_for(channel, reason, 900);
    }

    fn drop_for(&self, channel: ChannelIndex, reason: DropReason, duration_ms: u32) {
        let utterance = UtteranceId(self.next.fetch_add(1, SeqCst));
        let started_at = Utc::now();
        (self.events)(EngineEvent::SpeechStarted {
            utterance,
            channel,
            started_at,
        });
        (self.events)(EngineEvent::Dropped {
            utterance,
            channel,
            started_at,
            duration_ms,
            reason,
            detail: None,
        });
    }

    pub fn send(&self, event: EngineEvent) {
        (self.events)(event);
    }

    pub fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut lock(&self.calls))
    }
}

impl EngineControl for FakeEngine {
    fn apply(&self, settings: EngineSettings) {
        let numbers: Vec<_> = settings.channels.iter().map(|c| c.index.number()).collect();
        lock(&self.calls).push(format!("apply {numbers:?}"));
    }
    fn start(&self) {
        lock(&self.calls).push("start".into());
    }
    fn stop(&self) {
        lock(&self.calls).push("stop".into());
    }
    fn load_model(&self, spec: ModelSpec) {
        lock(&self.calls).push(format!("load {}", spec.id));
        let event = |state| EngineEvent::Model {
            id: spec.id.clone(),
            state,
            error: None,
        };
        (self.events)(event(ModelState::Loading));
        *lock(&self.loaded) = Some(spec.id.clone());
        (self.events)(event(ModelState::Ready));
    }
    fn snapshot(&self) -> EngineSnapshot {
        EngineSnapshot {
            loaded_model: lock(&self.loaded).clone(),
            queue: *lock(&self.queue),
            ..Default::default()
        }
    }
    fn shutdown(&self, _timeout: Duration) {
        lock(&self.calls).push("shutdown".into());
        for (channel, duration_ms) in std::mem::take(&mut *lock(&self.waiting)) {
            self.drop_for(channel, DropReason::Shutdown, duration_ms);
        }
    }
}

// ---------- models ----------

pub struct FakeCatalog {
    events: EventSink<ModelEvent>,
    downloaded: Arc<Mutex<Vec<String>>>,
}

const MODELS: [&str; 2] = [opencomm_core::DEFAULT_MODEL_ID, "small-model"];

impl ModelCatalog for FakeCatalog {
    fn list(&self) -> Vec<ModelInfo> {
        let downloaded = lock(&self.downloaded);
        let info = |id: &str| ModelInfo {
            id: id.into(),
            name: id.into(),
            size_bytes: 500_000_000,
            memory_mb: 900,
            license: "Apache-2.0".into(),
            attribution: String::new(),
            notes: "Invented".into(),
            state: if downloaded.iter().any(|d| d == id) {
                ModelState::Downloaded
            } else {
                ModelState::NotDownloaded
            },
            progress: None,
            error: None,
            active: false,
            is_default: id == opencomm_core::DEFAULT_MODEL_ID,
            recommended: false,
            uses_vocabulary: id == MODELS[1],
        };
        MODELS.iter().map(|id| info(id)).collect()
    }

    fn start_download(&self, id: &str) -> Result<(), ModelError> {
        self.ready_path(id)?;
        let (events, downloaded, id) =
            (self.events.clone(), self.downloaded.clone(), id.to_owned());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            events(ModelEvent::Progress {
                id: id.clone(),
                done_bytes: 1,
                total_bytes: 2,
            });
            lock(&downloaded).push(id.clone());
            events(ModelEvent::Downloaded { id });
        });
        Ok(())
    }

    fn cancel_download(&self, id: &str) -> Result<(), ModelError> {
        self.ready_path(id).map(|_| ())
    }

    fn ready_path(&self, id: &str) -> Result<Option<PathBuf>, ModelError> {
        if !MODELS.contains(&id) {
            return Err(ModelError::Unknown(id.into()));
        }
        let ready = lock(&self.downloaded).iter().any(|d| d == id);
        Ok(ready.then(|| PathBuf::from(format!("/models/{id}.gguf"))))
    }
}

// ---------- operating system ----------

#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Notify(Notification),
    Attention(AlertLevel),
    Badge(u32),
    KeepAwake(KeepAwake),
    Raise(AppWindow),
    OnTop(AppWindow, bool),
    Settings(SettingsPane),
    Tone(AlertTone),
    OpenFolder(PathBuf),
    AskMicrophone,
    AskNotifications,
    CancelAttention,
}

pub struct FakePlatform {
    pub calls: Mutex<Vec<Call>>,
    pub microphone: Mutex<PermissionState>,
    pub notifications: Mutex<PermissionState>,
    /// What the user answers to the system question.
    pub microphone_answer: Mutex<PermissionState>,
    pub tone_error: Mutex<Option<PlatformError>>,
}

impl Default for FakePlatform {
    fn default() -> Self {
        Self {
            calls: Mutex::default(),
            microphone: Mutex::new(PermissionState::Granted),
            notifications: Mutex::new(PermissionState::Granted),
            microphone_answer: Mutex::new(PermissionState::Granted),
            tone_error: Mutex::default(),
        }
    }
}

impl FakePlatform {
    pub fn take_calls(&self) -> Vec<Call> {
        std::mem::take(&mut lock(&self.calls))
    }
    fn record(&self, call: Call) {
        lock(&self.calls).push(call);
    }
}

impl Platform for FakePlatform {
    fn notify(&self, notification: Notification) {
        self.record(Call::Notify(notification));
    }
    fn request_attention(&self, level: AlertLevel) {
        self.record(Call::Attention(level));
    }
    fn cancel_attention(&self) {
        self.record(Call::CancelAttention);
    }
    fn set_badge(&self, unread: u32) {
        self.record(Call::Badge(unread));
    }
    fn set_keep_awake(&self, mode: KeepAwake) {
        self.record(Call::KeepAwake(mode));
    }
    fn raise_window(&self, window: AppWindow) {
        self.record(Call::Raise(window));
    }
    fn set_always_on_top(&self, window: AppWindow, on: bool) {
        self.record(Call::OnTop(window, on));
    }
    fn microphone_permission(&self) -> PermissionState {
        *lock(&self.microphone)
    }
    fn request_microphone_permission(&self, done: Box<dyn FnOnce(PermissionState) + Send>) {
        self.record(Call::AskMicrophone);
        let answer = *lock(&self.microphone_answer);
        *lock(&self.microphone) = answer;
        done(answer);
    }
    fn notification_permission(&self) -> PermissionState {
        *lock(&self.notifications)
    }
    fn request_notification_permission(&self) {
        self.record(Call::AskNotifications);
        *lock(&self.notifications) = PermissionState::Granted;
    }
    fn open_settings(&self, pane: SettingsPane) {
        self.record(Call::Settings(pane));
    }
    fn play_alert_tone(&self, tone: AlertTone, done: Option<ToneCallback>) {
        self.record(Call::Tone(tone));
        if let Some(done) = done {
            done(lock(&self.tone_error).clone().map_or(Ok(()), Err));
        }
    }
    fn open_folder(&self, path: &Path) {
        self.record(Call::OpenFolder(path.to_path_buf()));
    }
}

// ---------- the app ----------

/// What `opencomm_platform::single_instance` does, as far as these tests need it.
pub fn bind_socket(paths: &AppPaths) -> io::Result<(File, Option<UnixListener>)> {
    paths.create()?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.lock_file())?;
    lock.try_lock()
        .map_err(|_| io::Error::other("the app already runs"))?;
    let Ok(socket) = paths.socket_file() else {
        return Ok((lock, None));
    };
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    Ok((lock, Some(listener)))
}

pub struct App {
    pub handle: ControllerHandle,
    pub capture: Arc<FakeCapture>,
    pub engine: Arc<FakeEngine>,
    pub platform: Arc<FakePlatform>,
    pub paths: AppPaths,
    pub server: Option<AgentServer>,
    pub watcher: Option<ConfigWatcher>,
    lock: Option<File>,
}

impl App {
    /// The controller alone.
    pub fn controller(home: &Path) -> Self {
        Self::controller_with(home, FakePlatform::default(), &MODELS[..1])
    }

    pub fn controller_with(home: &Path, platform: FakePlatform, downloaded: &[&str]) -> Self {
        Self::build(home, platform, downloaded, Arc::new(FakeDevices), None)
    }

    /// Like `opencomm --input-file`. The microphone permission is still open.
    pub fn with_input_file(home: &Path, file: &str) -> Self {
        let platform = FakePlatform {
            microphone: Mutex::new(PermissionState::NotDetermined),
            ..FakePlatform::default()
        };
        let file = Some(file.to_owned());
        Self::build(home, platform, &[], Arc::new(FakeDevices), file)
    }

    /// The capture finds the same inputs as the lists.
    pub fn with_boxes(home: &Path, boxes: &Arc<StageBoxes>) -> Self {
        let platform = FakePlatform::default();
        Self::build_with(home, platform, &[], boxes.clone(), boxes.clone(), None)
    }

    pub fn build(
        home: &Path,
        platform: FakePlatform,
        downloaded: &[&str],
        devices: Arc<dyn AudioDevices>,
        file_input: Option<String>,
    ) -> Self {
        let heard = Arc::new(FakeDevices);
        Self::build_with(home, platform, downloaded, devices, heard, file_input)
    }

    fn build_with(
        home: &Path,
        platform: FakePlatform,
        downloaded: &[&str],
        devices: Arc<dyn AudioDevices>,
        heard: Arc<dyn AudioDevices>,
        file_input: Option<String>,
    ) -> Self {
        let paths = AppPaths::under(home);
        let (sender, inbox) = inbox();
        let meters = Arc::new(Meters::new());
        let capture = Arc::new(FakeCapture {
            hangs: AtomicBool::new(false),
            events: sender.capture_events(),
            meters: meters.clone(),
            status: Mutex::default(),
            devices: heard,
            request: Mutex::default(),
            calls: Mutex::default(),
        });
        let engine = Arc::new(FakeEngine {
            events: sender.engine_events(),
            next: AtomicU64::new(1),
            loaded: Mutex::default(),
            calls: Mutex::default(),
            queue: Mutex::default(),
            waiting: Mutex::default(),
        });
        let downloaded = downloaded.iter().map(ToString::to_string).collect();
        let models = Arc::new(FakeCatalog {
            events: sender.model_events(),
            downloaded: Arc::new(Mutex::new(downloaded)),
        });
        let platform = Arc::new(platform);
        let parts = ControllerParts {
            paths: paths.clone(),
            meters,
            capture: capture.clone(),
            devices,
            engine: engine.clone(),
            models,
            platform: platform.clone(),
            file_input,
        };
        let handle = controller::spawn(inbox, parts).expect("the controller starts");
        Self {
            handle,
            capture,
            engine,
            platform,
            paths,
            server: None,
            watcher: None,
            lock: None,
        }
    }

    /// With the socket, HTTP and the config watcher.
    pub fn full(home: &Path) -> io::Result<Self> {
        let (lock, listener) = bind_socket(&AppPaths::under(home))?;
        let mut app = Self::controller(home);
        app.lock = Some(lock);
        app.server = Some(AgentServer::spawn(
            app.handle.clone(),
            &app.paths,
            listener,
            None,
        )?);
        app.watcher = Some(ConfigWatcher::spawn(app.handle.clone(), &app.paths)?);
        Ok(app)
    }

    pub fn ask(&self, request: Request) -> ApiResult {
        self.handle.request(request).wait_blocking()
    }

    pub fn get<T: TryFrom<Response, Error = ApiError>>(&self, request: Request) -> T {
        let response = self.ask(request.clone());
        let response = response.unwrap_or_else(|e| panic!("{request:?}: {e:?}"));
        T::try_from(response).expect("the right kind of answer")
    }

    pub fn status(&self) -> Status {
        self.get(Request::GetStatus)
    }

    pub fn patch(&self, patch: serde_json::Value) -> ApiResult {
        let patch = patch.as_object().cloned().unwrap_or_default();
        self.ask(Request::UpdateConfig(opencomm_core::api::UpdateConfig {
            patch,
            ..Default::default()
        }))
    }

    /// Device and two channels.
    pub fn set_up(&self) {
        let input = serde_json::json!({
            "device": DANTE,
            "channels": [{ "index": 1, "name": "Stage Manager" }, { "index": 2, "name": "Director" }],
        });
        let input = serde_json::from_value(input).expect("valid parameters");
        self.ask(Request::SetInput(input))
            .expect("the input is set");
    }

    pub fn stop(mut self) {
        self.watcher = None;
        if let Some(server) = self.server.take() {
            server.shutdown(Duration::from_secs(5));
        }
        self.handle.shutdown(Duration::from_secs(5));
    }
}

/// For the options of a socket: macOS refuses them when the other side has closed the connection. What
/// was sent before can still be read.
pub fn or_closed(option: io::Result<()>) {
    match option {
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
        result => result.expect("the option is set"),
    }
}

/// Waits for something that happens on another thread.
pub fn until(what: &str, mut condition: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !condition() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "this did not happen: {what}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    start.elapsed()
}
