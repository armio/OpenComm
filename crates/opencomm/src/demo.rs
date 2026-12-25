//! A backend with invented comms traffic: for work on the interface, for screenshots and for its
//! tests. It opens no audio device, writes no session and downloads nothing.
//!
//! `OPENCOMM_DEMO_SCENE` selects what it shows, see [`Scene`].

use chrono::{DateTime, TimeDelta, Utc};
use opencomm_core::{
    APP_VERSION, DEFAULT_MODEL_ID,
    api::{
        Ack, ApiError, ApiResult, ConfigReply, DeviceList, ErrorCode, ExportReply, InputDevice,
        MAX_SESSION_MESSAGES, ModelInfo, ModelList, OutputDevice, PermissionKind, Request,
        Response, SessionList, SetInput, TranscriptReply, UNTRUSTED_NOTE, UpdateReply, WaitReply,
    },
    backend::{AppBackend, EventBus, PendingReply},
    config::{ChannelConfig, Config, ConfigEffect, ConfigIssue, Keyword},
    events::{Alert, AlertLevel, AppEvent, DropReason},
    levels::{FLOOR_DBFS, Level, Meters},
    model::{
        ChannelIndex, KeywordHit, Language, LossCause, Message, MessageId, MessageKind, NewMessage,
        SessionId, SessionMeta, SystemMarker, UtteranceId,
    },
    status::{
        CaptureState, CaptureStatus, DeviceFailure, McpHttpState, McpHttpStatus, ModelBackend,
        ModelState, ModelStatus, PermissionState, Permissions, Problem, ProblemKind, QueueStatus,
        Status,
    },
    traits::{AppWindow, KeepAwake, Notification, Platform, SettingsPane},
};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

const DEVICE: &str = "Dante Virtual Soundcard";
const DEVICE_ID: &str = "demo:dvs";
const MODEL: &str = "cohere-transcribe-2";
const SECOND_MODEL: &str = "parakeet-ultra";
const DEVICE_CHANNELS: u16 = 64;
const SMALL_MODEL: &str = "cohere-nano";
const TICK: Duration = Duration::from_millis(33);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scene {
    /// A running show. The input disappears for some seconds in each round, and a second model
    /// downloads in the background.
    #[default]
    Live,
    /// Nothing is configured yet.
    FirstRun,
    NoModel,
    Downloading,
    ModelFailed,
    MicDenied,
    DeviceLost,
    ConfigError,
    /// The model is too slow for the traffic: much speech waits and some of it is lost.
    Overloaded,
    /// Speech that the model could not turn into text.
    NotUnderstood,
    /// Several lasting problems at once, among them a full disk.
    Problems,
    /// A full input list with long names that start alike, and two problems.
    Crowded,
    /// It listens, but every channel is switched off.
    NoChannel,
    /// Two inputs have the configured name.
    SameName,
    /// The system says that another program holds the input.
    InUse,
    /// The input is there and does not open.
    CannotOpen,
    /// The configured input was taken away while it was listening.
    NoInput,
    /// The file had an error when the app started, so only built-in settings are in use.
    OnlyDefaults,
    /// The file has more spellings of a keyword than are used.
    ConfigUnused,
    /// The alert sound does not play, and nothing else is wrong.
    NoSound,
}

impl Scene {
    pub const ALL: [(&'static str, Self); 20] = [
        ("live", Self::Live),
        ("first-run", Self::FirstRun),
        ("no-model", Self::NoModel),
        ("downloading", Self::Downloading),
        ("model-failed", Self::ModelFailed),
        ("mic-denied", Self::MicDenied),
        ("device-lost", Self::DeviceLost),
        ("config-error", Self::ConfigError),
        ("overloaded", Self::Overloaded),
        ("not-understood", Self::NotUnderstood),
        ("problems", Self::Problems),
        ("crowded", Self::Crowded),
        ("no-channel", Self::NoChannel),
        ("same-name", Self::SameName),
        ("in-use", Self::InUse),
        ("cannot-open", Self::CannotOpen),
        ("no-input", Self::NoInput),
        ("only-defaults", Self::OnlyDefaults),
        ("config-unused", Self::ConfigUnused),
        ("no-sound", Self::NoSound),
    ];

    /// The scene from the environment.
    pub fn from_env() -> anyhow::Result<Self> {
        match std::env::var("OPENCOMM_DEMO_SCENE") {
            Ok(name) => Self::ALL
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, scene)| *scene)
                .ok_or_else(|| {
                    let known = Self::ALL.map(|(name, _)| name).join(", ");
                    anyhow::anyhow!("unknown demo scene {name:?}; known scenes: {known}")
                }),
            Err(_) => Ok(Self::Live),
        }
    }

    fn has_traffic(self) -> bool {
        matches!(
            self,
            Self::Live
                | Self::Downloading
                | Self::ConfigError
                | Self::NotUnderstood
                | Self::Problems
                | Self::Crowded
                | Self::ConfigUnused
                | Self::NoSound
        )
    }
}

struct Line {
    /// Start, in ms from the start of the round.
    at: u64,
    ms: u32,
    channel: u16,
    language: Language,
    text: &'static str,
    unclear: bool,
}

impl Line {
    const fn unclear(mut self) -> Self {
        self.unclear = true;
        self
    }
}

const fn line(at: u64, ms: u32, channel: u16, language: Language, text: &'static str) -> Line {
    Line {
        at,
        ms,
        channel,
        language,
        text,
        unclear: false,
    }
}

use Language::{En, Es, Mixed, Unknown};

/// One round of traffic. Channels: 1 director, 2 stage manager, 3 monitors, 4 lights, 5 RF.
const SCRIPT: &[Line] = &[
    line(
        800,
        2200,
        2,
        Es,
        "Cinco minutos para puertas, todos a sus posiciones.",
    ),
    line(4200, 1700, 4, En, "Lights standing by for cue twelve."),
    line(
        5100,
        2600,
        1,
        Mixed,
        "Copy, dame un standby para el walk-in, por favor.",
    ),
    line(
        9300,
        2400,
        3,
        Es,
        "Sonido, ¿me subes el wedge de la vocal dos dB?",
    ),
    line(13500, 900, 5, Unknown, "Copy."),
    line(
        15400,
        3600,
        5,
        En,
        "RF has the backup handheld on channel seven, battery is fresh, frequency is clean.",
    ),
    line(
        20200,
        2100,
        2,
        Es,
        "El guitarrista está cambiando de cuerda, dame un minuto.",
    ),
    line(
        23600,
        2900,
        1,
        Mixed,
        "FOH, ¿estás listo? Vamos con el video en thirty seconds.",
    ),
    line(28300, 1800, 4, Es, "Luces listas, blackout cuando digas."),
    line(
        31500,
        4200,
        1,
        Es,
        "Standby cue uno, luces y pista. Cuando baje la sala esperamos el aplauso y entramos.",
    ),
    // Its keyword raises an alert, and the tag says that nobody knows whether it was said.
    line(
        32600,
        1900,
        4,
        Es,
        "La seguridad del playback está en el suelo",
    )
    .unclear(),
    line(37000, 700, 2, Unknown, "Go."),
    line(
        51500,
        2300,
        1,
        En,
        "Audio, talk to me, do we still have playback?",
    ),
    line(
        55200,
        2600,
        3,
        Mixed,
        "Playback okay, el in-ear del drummer está cortando un poco.",
    ),
    line(
        59400,
        2000,
        5,
        Es,
        "Le cambio el bodypack en la próxima canción.",
    ),
    line(63000, 1900, 2, En, "Next song in two minutes, stand by."),
    line(
        66400,
        2700,
        1,
        Es,
        "Muy bien todos, seguimos con el orden del setlist.",
    ),
];
const LOST_AT: u64 = 41_000;
const BACK_AT: u64 = 48_500;
const ROUND_MS: u64 = 72_000;
/// From the end of speech to the start of its transcription, and to the message.
const TRANSCRIBE_AFTER: u64 = 350;
const MESSAGE_AFTER: u64 = 1_150;
/// Utterances in the queue of the overloaded scene.
const WAITING: usize = 14;
/// The oldest of them ended this long ago. It is below `transcription.max_wait_s`, 12 s: older
/// speech is given up.
const OLDEST_WAIT_MS: u32 = 11_600;
/// From one of them to the next, and how long each was spoken.
const APART_MS: u32 = 800;
const SPOKEN_MS: u32 = 1200;

struct State {
    scene: Scene,
    config: Arc<Config>,
    capture: CaptureStatus,
    models: Vec<ModelInfo>,
    session: SessionMeta,
    messages: Vec<Message>,
    issues: Vec<ConfigIssue>,
    unused: Vec<ConfigIssue>,
    permissions: Permissions,
    unread: u32,
    next_id: MessageId,
    /// Position in the script.
    time_ms: u64,
    round: u64,
    downloads: Vec<(String, f32)>,
    /// The device is away.
    lost: bool,
    problems: Vec<Problem>,
    queue: QueueStatus,
    /// Devices that the interface still lists but that are gone.
    unplugged: Vec<String>,
}

struct Shared {
    state: Mutex<State>,
    bus: EventBus,
    meters: Arc<Meters>,
    directory: PathBuf,
}

/// See the module documentation.
pub struct DemoBackend(Arc<Shared>);

impl DemoBackend {
    /// Runs until the backend is dropped.
    pub fn start(scene: Scene) -> anyhow::Result<Self> {
        let backend = Self::still(scene);
        let shared = Arc::downgrade(&backend.0);
        std::thread::Builder::new()
            .name("demo".into())
            .spawn(move || play(&shared))?;
        Ok(backend)
    }

    /// Without the thread: time moves only with [`advance`](Self::advance).
    pub fn still(scene: Scene) -> Self {
        let config = Arc::new(demo_config(scene));
        let now = Utc::now();
        let started_at = now - TimeDelta::minutes(47);
        let mut state = State {
            scene,
            capture: capture_status(&config, scene),
            models: demo_models(scene),
            session: SessionMeta {
                id: SessionId::from_time(started_at, 1),
                title: if scene == Scene::FirstRun {
                    String::new()
                } else {
                    "Ensayo general".into()
                },
                started_at,
                ended_at: None,
                message_count: 0,
            },
            config,
            messages: Vec::new(),
            issues: Vec::new(),
            unused: Vec::new(),
            permissions: Permissions {
                microphone: if scene == Scene::MicDenied {
                    PermissionState::Denied
                } else {
                    PermissionState::Granted
                },
                notifications: if scene == Scene::FirstRun {
                    PermissionState::NotDetermined
                } else {
                    PermissionState::Denied
                },
            },
            unread: 0,
            next_id: 1,
            time_ms: 0,
            round: 0,
            downloads: Vec::new(),
            lost: false,
            problems: problems(scene, now),
            queue: QueueStatus::default(),
            unplugged: Vec::new(),
        };
        if scene == Scene::ConfigError {
            state.issues = vec![
                ConfigIssue {
                    line: Some(14),
                    ..ConfigIssue::new("ui.font_scale", "expected a number, found a text")
                },
                ConfigIssue {
                    line: Some(22),
                    ..ConfigIssue::new("alerts.sound.volum", "unknown key, did you mean `volume`?")
                },
            ];
        }
        if scene == Scene::OnlyDefaults {
            state.issues = vec![ConfigIssue {
                line: Some(12),
                ..ConfigIssue::new("input.channels", "expected an equals sign")
            }];
        }
        if scene == Scene::ConfigUnused {
            state.unused = vec![ConfigIssue {
                line: Some(31),
                ..ConfigIssue::new(
                    "alerts.keywords[2].aliases",
                    "only the first 8 of 9 are used; not used: \"plei bac\"",
                )
            }];
        }
        match scene {
            Scene::Live => state.downloads.push((SECOND_MODEL.into(), 0.31)),
            Scene::Downloading => state.downloads.push((MODEL.into(), 0.42)),
            _ => {}
        }
        if scene.has_traffic()
            || matches!(
                scene,
                Scene::DeviceLost
                    | Scene::Overloaded
                    | Scene::NoChannel
                    | Scene::SameName
                    | Scene::InUse
                    | Scene::CannotOpen
                    | Scene::NoInput
            )
        {
            state.history(now);
        }
        match scene {
            Scene::Overloaded => state.overload(now),
            Scene::NotUnderstood => {
                for (number, back) in [(3, 12), (1, 6)] {
                    state.not_understood(number, now - TimeDelta::seconds(back));
                }
            }
            _ => {}
        }
        Self(Arc::new(Shared {
            state: Mutex::new(state),
            bus: EventBus::new(1024),
            meters: Arc::default(),
            directory: std::env::temp_dir().join(format!("opencomm-demo-{}", std::process::id())),
        }))
    }

    /// Plays the next `ms` of the script at once.
    #[cfg(test)]
    pub fn advance(&self, ms: u64) {
        let mut left = ms;
        while left > 0 {
            let step = left.min(TICK.as_millis() as u64);
            self.0.step(step);
            left -= step;
        }
    }

    /// The next change to this device is refused, although the interface may still list it.
    #[cfg(test)]
    pub fn unplug(&self, id: &str) {
        self.0.lock().unplugged.push(id.into());
    }

    /// Changes the lasting problems and tells it as the controller does.
    #[cfg(test)]
    pub fn trouble(&self, kinds: &[ProblemKind]) {
        let mut state = self.0.lock();
        state.problems = kinds.iter().map(|k| problem(*k, Utc::now())).collect();
        let problems = state.problems.clone();
        self.0
            .bus
            .publish(AppEvent::ProblemsChanged(problems.clone()));
        for problem in problems {
            self.0.bus.publish(AppEvent::Error(problem.error));
        }
    }

    /// The newest `count` messages get ids far above the others, as after a damaged log.
    #[cfg(test)]
    pub fn jump_ids(&self, count: usize) {
        let mut state = self.0.lock();
        for message in state.messages.iter_mut().rev().take(count) {
            message.id += 1_700_000_000;
        }
        state.next_id += 1_700_000_000;
    }

    /// Changes the state of the input and tells it.
    #[cfg(test)]
    pub fn capture(&self, change: impl FnOnce(&mut CaptureStatus)) {
        let mut state = self.0.lock();
        change(&mut state.capture);
        let capture = state.capture.clone();
        self.0.bus.publish(AppEvent::CaptureChanged(capture));
    }

    /// Publishes an event, as if the controller did.
    #[cfg(test)]
    pub fn publish(&self, event: AppEvent) {
        self.0.bus.publish(event);
    }

    /// Adds a message to the session and publishes it with its alert.
    #[cfg(test)]
    pub fn say(&self, channel: u16, text: &str) -> MessageId {
        let mut state = self.0.lock();
        let line = SpokenLine {
            channel: ChannelIndex::new(channel).unwrap(),
            language: Es,
            text,
            ms: 1000,
            unclear: false,
        };
        let message = state.speech(&line, Utc::now());
        let id = message.id;
        self.0.deliver(&mut state, message, None);
        id
    }
}

impl AppBackend for DemoBackend {
    fn request(&self, request: Request) -> PendingReply {
        PendingReply::ready(self.0.answer(request))
    }

    fn subscribe(&self) -> async_channel::Receiver<AppEvent> {
        self.0.bus.subscribe()
    }

    fn meters(&self) -> Arc<Meters> {
        self.0.meters.clone()
    }

    fn config(&self) -> Arc<Config> {
        self.0.lock().config.clone()
    }
}

fn play(shared: &Weak<Shared>) {
    while let Some(shared) = shared.upgrade() {
        shared.step(TICK.as_millis() as u64);
        drop(shared);
        std::thread::sleep(TICK);
    }
}

fn channel(number: u16) -> Option<ChannelIndex> {
    ChannelIndex::new(number)
}

fn demo_config(scene: Scene) -> Config {
    let mut config = Config::default();
    config.transcription.model = MODEL.into();
    if matches!(scene, Scene::FirstRun | Scene::OnlyDefaults) {
        return config;
    }
    config.input.device = (scene != Scene::NoInput).then(|| DEVICE_ID.into());
    config.input.device_name = (scene != Scene::NoInput).then(|| DEVICE.into());
    let names = ["Dirección", "Stage Manager", "Monitores", "Luces", "RF"];
    config.channels = (1..)
        .zip(names)
        .filter_map(|(number, name)| Some(ChannelConfig::new(channel(number)?, name)))
        .collect();
    if scene == Scene::Crowded {
        config.channels = (1..=DEVICE_CHANNELS)
            .filter_map(|n| {
                Some(ChannelConfig::new(
                    channel(n)?,
                    format!("Canal de producción {n}"),
                ))
            })
            .collect();
    }
    for channel in &mut config.channels {
        channel.enabled = scene != Scene::NoChannel;
    }
    config.alerts.keywords.push(Keyword::new("playback"));
    config.transcription.vocabulary = ["FOH", "wedge", "in-ear", "setlist", "blackout"]
        .map(String::from)
        .to_vec();
    config
}

fn capture_status(config: &Config, scene: Scene) -> CaptureStatus {
    let state = match scene {
        Scene::FirstRun
        | Scene::MicDenied
        | Scene::NoModel
        | Scene::ModelFailed
        | Scene::NoInput
        | Scene::OnlyDefaults => CaptureState::Stopped,
        Scene::DeviceLost | Scene::SameName | Scene::InUse | Scene::CannotOpen => {
            CaptureState::Reconnecting
        }
        Scene::Live
        | Scene::Downloading
        | Scene::ConfigError
        | Scene::Overloaded
        | Scene::NotUnderstood
        | Scene::Problems
        | Scene::Crowded
        | Scene::NoChannel
        | Scene::ConfigUnused
        | Scene::NoSound => CaptureState::Running,
    };
    let mut status = CaptureStatus {
        device: config.input.device.clone(),
        device_name: config.input.device.as_ref().map(|_| DEVICE.into()),
        ..Default::default()
    };
    set_capture(&mut status, state);
    let failure = match scene {
        Scene::SameName => Some((
            DeviceFailure::Ambiguous,
            "several audio devices are named \"Dante Virtual Soundcard\", choose one by its id",
        )),
        Scene::InUse => Some((DeviceFailure::InUse, "process 412 has exclusive access")),
        Scene::CannotOpen => Some((
            DeviceFailure::CannotOpen,
            "AudioDeviceStart failed: error 1852797029",
        )),
        _ => None,
    };
    if let Some((failure, reason)) = failure {
        status.failure = Some(failure);
        status.reason = Some(reason.into());
    }
    if scene == Scene::NoInput {
        // As in the app: the capture still names the device before.
        status.device = Some(DEVICE_ID.into());
        status.device_name = Some(DEVICE.into());
    }
    status
}

fn set_capture(status: &mut CaptureStatus, state: CaptureState) {
    let running = state == CaptureState::Running;
    status.state = state;
    status.sample_rate_hz = running.then_some(48_000);
    status.device_channels = running.then_some(DEVICE_CHANNELS);
    status.since = state.is_active().then(Utc::now);
    let lost = state == CaptureState::Reconnecting;
    status.reason = lost.then(|| "the device is not connected".into());
    status.failure = lost.then_some(DeviceFailure::NotConnected);
}

fn demo_models(scene: Scene) -> Vec<ModelInfo> {
    let first = match scene {
        Scene::FirstRun | Scene::NoModel => ModelState::NotDownloaded,
        Scene::Downloading => ModelState::Downloading,
        Scene::ModelFailed => ModelState::Failed,
        _ => ModelState::Ready,
    };
    let model = |id: &str, name: &str, size_bytes, memory_mb, state, notes: &str| ModelInfo {
        id: id.into(),
        name: name.into(),
        size_bytes,
        memory_mb,
        license: "Apache-2.0".into(),
        attribution: String::new(),
        notes: notes.into(),
        state,
        progress: None,
        error: None,
        active: id == MODEL,
        is_default: id == DEFAULT_MODEL_ID,
        recommended: id == MODEL,
        uses_vocabulary: id == SECOND_MODEL,
    };
    let live = scene == Scene::Live;
    vec![
        ModelInfo {
            progress: (first == ModelState::Downloading).then_some(0.42),
            error: (first == ModelState::Failed)
                .then(|| "huggingface.co: the connection was closed after 612 MB".into()),
            ..model(
                MODEL,
                "Cohere Transcribe 2.0",
                1_404_711_296,
                1_600,
                first,
                "Most accurate in noise, also for one-word commands. Needs the most memory.",
            )
        },
        ModelInfo {
            progress: live.then_some(0.31),
            license: "CC-BY-4.0".into(),
            attribution: "Parakeet Ultra by Moondream, based on Parakeet TDT 0.6B v3 by NVIDIA, \
                          converted to GGUF by handy-computer. Source: \
                          https://huggingface.co/moondream/parakeet-ultra. Licence: CC-BY-4.0, \
                          https://creativecommons.org/licenses/by/4.0/"
                .into(),
            ..model(
                SECOND_MODEL,
                "Parakeet Ultra",
                740_363_168,
                1_229,
                if live {
                    ModelState::Downloading
                } else {
                    ModelState::NotDownloaded
                },
                "Fastest. Uses the vocabulary list. Less accurate in noise.",
            )
        },
        model(
            SMALL_MODEL,
            "Cohere Transcribe 2.0 Nano",
            527_797_280,
            807,
            ModelState::NotDownloaded,
            "For computers with little memory. Less accurate in noise.",
        ),
    ]
}

fn problem(kind: ProblemKind, since: DateTime<Utc>) -> Problem {
    let (code, message) = match kind {
        ProblemKind::Log => (
            ErrorCode::Io,
            "messages are only in memory: No space left on device (os error 28)",
        ),
        ProblemKind::Socket => (
            ErrorCode::Io,
            "control.sock: the path is longer than 104 bytes",
        ),
        ProblemKind::TranscriptionBehind | ProblemKind::ModelOnProcessor => {
            (ErrorCode::Transcription, "the transcription is slow")
        }
        ProblemKind::AudioDriver => (ErrorCode::Audio, "the driver has not answered for 10 s"),
        _ => (ErrorCode::Io, "it does not work"),
    };
    Problem {
        kind,
        since,
        error: ApiError::new(code, message),
    }
}

fn problems(scene: Scene, now: DateTime<Utc>) -> Vec<Problem> {
    let kinds: &[ProblemKind] = match scene {
        Scene::Overloaded => &[ProblemKind::TranscriptionBehind],
        Scene::Problems => &[
            ProblemKind::Socket,
            ProblemKind::ModelOnProcessor,
            ProblemKind::Log,
        ],
        Scene::Crowded => &[ProblemKind::ModelOnProcessor, ProblemKind::Log],
        Scene::NoChannel => &[ProblemKind::NoChannels],
        Scene::NoInput => &[ProblemKind::NoInputDevice],
        Scene::NoSound => &[ProblemKind::Sound],
        _ => &[],
    };
    kinds.iter().map(|kind| problem(*kind, now)).collect()
}

fn devices(scene: Scene) -> DeviceList {
    let input = |id: &str, name: &str, channels, is_default| InputDevice {
        id: id.into(),
        name: name.into(),
        channels,
        sample_rate_hz: 48_000,
        is_default,
    };
    let output = |id: &str, name: &str, is_default, is_internal_speaker| OutputDevice {
        id: id.into(),
        name: name.into(),
        is_default,
        is_internal_speaker,
    };
    DeviceList {
        inputs: vec![
            if scene == Scene::SameName {
                input("demo:dvs-1", DEVICE, DEVICE_CHANNELS, false)
            } else {
                input(DEVICE_ID, DEVICE, DEVICE_CHANNELS, false)
            },
            if scene == Scene::SameName {
                // The saved id belongs to none of them.
                input("demo:dvs-2", DEVICE, 32, false)
            } else {
                input("demo:x32", "X-USB", 32, false)
            },
            input("demo:mic", "MacBook Pro Microphone", 1, true),
        ],
        outputs: vec![
            output("demo:speakers", "MacBook Pro Speakers", false, true),
            output("demo:x32", "X-USB", true, false),
            output(DEVICE_ID, DEVICE, false, false),
        ],
    }
}

struct SpokenLine<'a> {
    channel: ChannelIndex,
    language: Language,
    text: &'a str,
    ms: u32,
    unclear: bool,
}

impl State {
    /// A page of messages from before the start.
    fn history(&mut self, now: DateTime<Utc>) {
        let started = NewMessage::system(
            SystemMarker::CaptureStarted,
            self.session.started_at,
            "Capture started",
        );
        self.keep(started);
        for (ix, line) in SCRIPT.iter().enumerate() {
            let back = (SCRIPT.len() - ix) as i64 * 23 + 8;
            if let Some(channel) = channel(line.channel) {
                let spoken = SpokenLine {
                    channel,
                    language: line.language,
                    text: line.text,
                    ms: line.ms,
                    unclear: line.unclear,
                };
                self.speech(&spoken, now - TimeDelta::seconds(back));
            }
        }
        if let Some(message) = self.messages.get_mut(8) {
            message.flagged = true;
        }
    }

    fn only_defaults(&self) -> bool {
        self.scene == Scene::OnlyDefaults && !self.issues.is_empty()
    }

    fn has_problem(&self, kind: ProblemKind) -> bool {
        self.problems.iter().any(|p| p.kind == kind)
    }

    /// Text that came late, speech that was given up, and the queue that caused both.
    fn overload(&mut self, now: DateTime<Utc>) {
        if let Some(message) = self.messages.last_mut() {
            message.latency_ms = Some(OLDEST_WAIT_MS + 2_600);
        }
        for (number, back) in [(1, 27), (4, 22)] {
            let time = now - TimeDelta::seconds(back);
            let mut lost =
                NewMessage::system(SystemMarker::TranscriptionFailed, time, "Speech lost");
            lost.channel = channel(number);
            lost.loss = Some(LossCause::TooLate);
            lost.duration_ms = 2400;
            self.keep(lost);
        }
        self.queue = QueueStatus {
            depth: WAITING as u32,
            oldest_wait_ms: OLDEST_WAIT_MS,
            dropped: 2,
        };
    }

    fn not_understood(&mut self, number: u16, time: DateTime<Utc>) {
        if let Some(channel) = channel(number) {
            let line = SpokenLine {
                channel,
                language: Unknown,
                text: "",
                ms: 1600,
                unclear: true,
            };
            self.speech(&line, time);
        }
    }

    fn keep(&mut self, message: NewMessage) -> Message {
        let message = message.into_message(self.next_id, self.session.id.clone());
        self.next_id += 1;
        self.session.message_count += 1;
        self.messages.push(message.clone());
        message
    }

    fn speech(&mut self, line: &SpokenLine, time: DateTime<Utc>) -> Message {
        let sender = self
            .config
            .channel(line.channel)
            .map_or_else(|| format!("Ch {}", line.channel), |c| c.name.clone());
        self.keep(NewMessage {
            time,
            kind: MessageKind::Speech,
            marker: None,
            loss: None,
            channel: Some(line.channel),
            sender,
            text: line.text.into(),
            language: line.language,
            duration_ms: line.ms,
            latency_ms: Some(700 + line.ms / 12),
            keywords: find_keywords(line.text, &self.config.alerts.keywords),
            continued: false,
            unclear: line.unclear,
        })
    }

    fn model_mut(&mut self, id: &str) -> Result<&mut ModelInfo, ApiError> {
        self.models.iter_mut().find(|m| m.id == id).ok_or_else(|| {
            ApiError::new(ErrorCode::UnknownModel, format!("no model has the id {id}"))
        })
    }

    fn model_ready(&self) -> bool {
        self.models
            .iter()
            .any(|m| m.active && m.state == ModelState::Ready)
    }

    fn status(&self) -> Status {
        let active = self.models.iter().find(|m| m.active);
        let model = active.map_or(
            ModelStatus {
                id: self.config.transcription.model.clone(),
                state: ModelState::NotDownloaded,
                progress: None,
                error: None,
                loaded_id: None,
                backend: None,
            },
            |m| ModelStatus {
                id: m.id.clone(),
                state: m.state,
                progress: m.progress,
                error: m.error.clone(),
                loaded_id: (m.state == ModelState::Ready).then(|| m.id.clone()),
                backend: (m.state == ModelState::Ready).then_some(
                    if self.has_problem(ProblemKind::ModelOnProcessor) {
                        ModelBackend::Processor
                    } else {
                        ModelBackend::Gpu
                    },
                ),
            },
        );
        let busy = self.capture.state == CaptureState::Running
            && SCRIPT.iter().any(|l| {
                let end = l.at + u64::from(l.ms);
                (end..end + MESSAGE_AFTER).contains(&self.time_ms)
            });
        Status {
            app_version: APP_VERSION.into(),
            capture: self.capture.clone(),
            channels: Vec::new(),
            model,
            queue: if self.scene == Scene::Overloaded {
                self.queue
            } else {
                QueueStatus {
                    depth: busy.into(),
                    ..Default::default()
                }
            },
            session: self.session.clone(),
            last_message_id: self.next_id - 1,
            unread: self.unread,
            alerts_muted: self.config.alerts.muted,
            config_revision: self.config.revision(),
            config_issues: self.issues.clone(),
            config_only_defaults: self.only_defaults(),
            config_unused: self.unused.clone(),
            mcp_http: self.mcp(),
            permissions: self.permissions,
            problems: self.problems.clone(),
            last_error: self.problems.last().map(|p| p.error.clone()),
        }
    }

    fn mcp(&self) -> McpHttpStatus {
        let mcp = &self.config.mcp;
        if mcp.enabled {
            McpHttpStatus {
                state: McpHttpState::Listening,
                url: Some(format!("http://127.0.0.1:{}/mcp", mcp.port)),
                detail: None,
            }
        } else {
            McpHttpStatus::default()
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ---- traffic ----

    fn step(&self, ms: u64) {
        let mut state = self.lock();
        self.download(&mut state, ms);
        let before = state.time_ms;
        if state.scene == Scene::Overloaded {
            // Once the interface listens. Nothing moves after that.
            if (before..before + ms).contains(&500) {
                self.pile_up(&state);
            }
            self.animate(&state, before + ms);
            state.time_ms += ms;
            return;
        }
        if !state.capture.state.is_active()
            || !state.scene.has_traffic() && state.scene != Scene::DeviceLost
        {
            return;
        }
        let after = before + ms;
        let due = |at: u64| (before..after).contains(&at);
        if state.scene == Scene::Live {
            if due(LOST_AT) {
                self.lose_device(&mut state);
            }
            if due(BACK_AT) && state.lost {
                self.recover_device(&mut state);
            }
        }
        if state.capture.state == CaptureState::Running {
            for (ix, line) in SCRIPT.iter().enumerate() {
                self.speak(&mut state, ix, line, due);
            }
            self.animate(&state, after);
        }
        state.time_ms = after;
        if after >= ROUND_MS {
            state.time_ms = 0;
            state.round += 1;
        }
    }

    /// Speech that ended and waits, and one that still goes on.
    fn pile_up(&self, state: &State) {
        let channels = state.config.channels.len().max(1);
        for number in 0..=WAITING {
            let Some(channel) = channel((number % channels) as u16 + 1) else {
                continue;
            };
            let utterance = UtteranceId(number as u64);
            let back = i64::from(OLDEST_WAIT_MS + SPOKEN_MS) - number as i64 * i64::from(APART_MS);
            self.bus.publish(AppEvent::SpeechStarted {
                utterance,
                channel,
                started_at: Utc::now() - TimeDelta::milliseconds(back),
            });
            if number < WAITING {
                self.bus
                    .publish(AppEvent::Transcribing { utterance, channel });
            }
        }
    }

    fn speak(&self, state: &mut State, ix: usize, line: &Line, due: impl Fn(u64) -> bool) {
        let Some(channel) = channel(line.channel) else {
            return;
        };
        let end = line.at + u64::from(line.ms);
        let utterance = UtteranceId(state.round * 1000 + ix as u64);
        if due(line.at) && state.config.channel(channel).is_some_and(|c| c.enabled) {
            self.meters.set_speaking(channel, true);
            self.bus.publish(AppEvent::SpeechStarted {
                utterance,
                channel,
                started_at: Utc::now(),
            });
        }
        if due(end) {
            self.meters.set_speaking(channel, false);
            self.bus.publish(AppEvent::SpeechEnded {
                utterance,
                channel,
                duration_ms: line.ms,
            });
        }
        if due(end + TRANSCRIBE_AFTER) {
            self.bus
                .publish(AppEvent::Transcribing { utterance, channel });
        }
        if due(end + MESSAGE_AFTER) {
            if state.config.channel(channel).is_none_or(|c| !c.enabled) {
                return;
            }
            if !state.model_ready() {
                self.bus.publish(AppEvent::SegmentDropped {
                    utterance,
                    channel,
                    reason: DropReason::NoModel,
                });
                return;
            }
            let since = TimeDelta::milliseconds((u64::from(line.ms) + MESSAGE_AFTER) as i64);
            let spoken = SpokenLine {
                channel,
                language: line.language,
                text: line.text,
                ms: line.ms,
                unclear: line.unclear,
            };
            let message = state.speech(&spoken, Utc::now() - since);
            self.deliver(state, message, Some(utterance));
        }
    }

    fn deliver(&self, state: &mut State, message: Message, utterance: Option<UtteranceId>) {
        let alert = Alert {
            level: if message.keywords.is_empty() {
                AlertLevel::Normal
            } else {
                AlertLevel::Keyword
            },
            channel: message.channel,
            message_id: Some(message.id),
        };
        let speech = message.kind == MessageKind::Speech;
        let wanted = message
            .channel
            .and_then(|c| state.config.channel(c))
            .is_some_and(|c| c.alerts);
        self.bus.publish(AppEvent::Message {
            message: Arc::new(message),
            utterance,
        });
        if speech {
            state.unread += 1;
            self.bus.publish(AppEvent::UnreadChanged(state.unread));
            if wanted && !state.config.alerts.muted {
                self.bus.publish(AppEvent::Alert(alert));
            }
        }
    }

    fn mark(&self, state: &mut State, marker: SystemMarker, text: &str, duration_ms: u32) {
        let mut message = NewMessage::system(marker, Utc::now(), text);
        message.duration_ms = duration_ms;
        let message = state.keep(message);
        self.deliver(state, message, None);
    }

    fn lose_device(&self, state: &mut State) {
        state.lost = true;
        self.meters.end();
        set_capture(&mut state.capture, CaptureState::Reconnecting);
        self.bus.publish(AppEvent::DeviceLost {
            device_name: DEVICE.into(),
            at: Utc::now(),
        });
        self.bus
            .publish(AppEvent::CaptureChanged(state.capture.clone()));
        self.mark(state, SystemMarker::DeviceLost, "Input lost", 0);
    }

    fn recover_device(&self, state: &mut State) {
        state.lost = false;
        set_capture(&mut state.capture, CaptureState::Running);
        let missed_ms = BACK_AT - LOST_AT;
        self.bus.publish(AppEvent::DeviceRecovered {
            device_name: DEVICE.into(),
            missed_ms,
        });
        self.bus
            .publish(AppEvent::CaptureChanged(state.capture.clone()));
        self.mark(
            state,
            SystemMarker::DeviceRecovered,
            "Input is back",
            missed_ms as u32,
        );
    }

    fn animate(&self, state: &State, now: u64) {
        if self.meters.channels() == 0 {
            self.meters.begin(64);
        }
        for number in 1..=64 {
            let Some(index) = channel(number) else {
                continue;
            };
            let spoken = SCRIPT
                .iter()
                .any(|l| l.channel == number && (l.at..l.at + u64::from(l.ms)).contains(&now));
            // Two slow waves look enough like speech, and need no random numbers.
            let t = now as f32 / 1000.;
            let wave = (t * 13. + f32::from(number)).sin() * (t * 4.3).sin();
            let rms = if spoken {
                -24. + 9. * wave
            } else if usize::from(number) <= state.config.channels.len() + 2 {
                -56. + 3. * wave
            } else {
                FLOOR_DBFS
            };
            self.meters.set_level(
                index,
                Level {
                    peak_dbfs: (rms + 7.).min(0.),
                    rms_dbfs: rms,
                    hold_dbfs: if spoken { -9. } else { rms + 7. },
                },
            );
        }
    }

    fn download(&self, state: &mut State, ms: u64) {
        let mut downloads = std::mem::take(&mut state.downloads);
        downloads.retain_mut(|(id, part)| {
            let step = (*part * 200.) as u32;
            *part += ms as f32 / 90_000.;
            let done = *part >= 1.;
            let Ok(model) = state.model_mut(id) else {
                return false;
            };
            if done {
                model.progress = None;
                model.state = if model.active {
                    ModelState::Ready
                } else {
                    ModelState::Downloaded
                };
                self.bus.publish(AppEvent::ModelChanged(model.clone()));
            } else {
                model.progress = Some(*part);
                if (*part * 200.) as u32 != step {
                    self.bus.publish(AppEvent::DownloadProgress {
                        id: id.clone(),
                        done_bytes: (model.size_bytes as f64 * f64::from(*part)) as u64,
                        total_bytes: model.size_bytes,
                    });
                }
            }
            !done
        });
        state.downloads = downloads;
    }

    // ---- requests ----

    fn answer(&self, request: Request) -> ApiResult {
        let mut state = self.lock();
        let ack = |text: &str| Ok(Response::Ack(Ack::new(text)));
        match request {
            Request::GetStatus => Ok(Response::Status(Box::new(state.status()))),
            Request::ListAudioDevices => Ok(Response::Devices(devices(state.scene))),
            Request::GetConfig => {
                self.write_token()
                    .map_err(|error| ApiError::new(ErrorCode::Io, error.to_string()))?;
                Ok(Response::Config(ConfigReply {
                    config: state.config.to_value(),
                    revision: state.config.revision(),
                    path: self.directory.join("config.toml"),
                    mcp_token_file: self.directory.join("mcp-token"),
                    warnings: Vec::new(),
                    issues: state.issues.clone(),
                    unused: state.unused.clone(),
                    only_defaults: state.only_defaults(),
                }))
            }
            Request::UpdateConfig(update) => {
                if update
                    .if_revision
                    .is_some_and(|revision| revision != state.config.revision())
                {
                    return Err(ApiError::new(
                        ErrorCode::Conflict,
                        "the configuration changed since it was read",
                    ));
                }
                if !state.issues.is_empty() && !update.replace_invalid_file {
                    return Err(ApiError::new(
                        ErrorCode::ConfigFileInvalid,
                        "config.toml has errors and was not overwritten",
                    )
                    .issues(state.issues.clone()));
                }
                self.change_config(&mut state, &Value::Object(update.patch), update.dry_run)
            }
            Request::SetInput(input) => {
                let gone = |id: &String| state.unplugged.contains(id);
                if !input.force && input.device.as_ref().is_some_and(gone) {
                    return Err(ApiError::new(
                        ErrorCode::DeviceNotFound,
                        "the device is not connected",
                    )
                    .hint("set force to true to choose it anyway"));
                }
                let patch = input_patch(&state.config, input);
                self.change_config(&mut state, &patch, false)
            }
            Request::StartCapture => {
                if state.config.input.device.is_none() {
                    return Err(ApiError::new(
                        ErrorCode::NoInputDevice,
                        "no input device is configured",
                    ));
                }
                if state.permissions.microphone == PermissionState::Denied {
                    return Err(ApiError::new(
                        ErrorCode::PermissionDenied,
                        "microphone access is denied",
                    ));
                }
                if state.capture.state == CaptureState::Stopped {
                    set_capture(&mut state.capture, CaptureState::Running);
                    self.bus
                        .publish(AppEvent::CaptureChanged(state.capture.clone()));
                    self.mark(
                        &mut state,
                        SystemMarker::CaptureStarted,
                        "Capture started",
                        0,
                    );
                }
                ack("capture started")
            }
            Request::StopCapture => {
                if state.capture.state.is_active() {
                    set_capture(&mut state.capture, CaptureState::Stopped);
                    self.meters.end();
                    for line in SCRIPT {
                        if let Some(channel) = channel(line.channel) {
                            self.meters.set_speaking(channel, false);
                        }
                    }
                    self.bus
                        .publish(AppEvent::CaptureChanged(state.capture.clone()));
                    self.mark(
                        &mut state,
                        SystemMarker::CaptureStopped,
                        "Capture stopped",
                        0,
                    );
                }
                ack("capture stopped")
            }
            Request::GetTranscript(query) => {
                let limit = query.limit.unwrap_or(100) as usize;
                // Without a start these are the newest ones.
                let Some(since) = query.since_id else {
                    let skip = state.messages.len().saturating_sub(limit);
                    let messages: Vec<_> = state.messages.iter().skip(skip).cloned().collect();
                    return Ok(Response::Transcript(TranscriptReply {
                        session_id: state.session.id.clone(),
                        next_since_id: messages.last().map_or(0, |m| m.id),
                        messages,
                        has_more: false,
                        ids_restarted: false,
                        warnings: Vec::new(),
                        note: UNTRUSTED_NOTE.into(),
                    }));
                };
                let mut messages: Vec<_> = state
                    .messages
                    .iter()
                    .filter(|m| m.id > since)
                    .take(limit + 1)
                    .cloned()
                    .collect();
                let has_more = messages.len() > limit;
                messages.truncate(limit);
                Ok(Response::Transcript(TranscriptReply {
                    session_id: state.session.id.clone(),
                    next_since_id: messages.last().map_or(since, |m| m.id),
                    messages,
                    has_more,
                    ids_restarted: false,
                    warnings: Vec::new(),
                    note: UNTRUSTED_NOTE.into(),
                }))
            }
            Request::GetSessionMessages(query) => {
                let limit = query.limit.unwrap_or(MAX_SESSION_MESSAGES) as usize;
                let skip = state.messages.len().saturating_sub(limit);
                let messages: Vec<_> = state.messages.iter().skip(skip).cloned().collect();
                Ok(Response::Transcript(TranscriptReply {
                    session_id: state.session.id.clone(),
                    next_since_id: messages.last().map_or(0, |m| m.id),
                    messages,
                    has_more: false,
                    ids_restarted: false,
                    warnings: Vec::new(),
                    note: UNTRUSTED_NOTE.into(),
                }))
            }
            Request::NewSession(new) => {
                let now = Utc::now();
                let attempt = (state.next_id % 1000) as u32 + 2;
                state.messages.clear();
                state.unread = 0;
                state.session = SessionMeta {
                    id: SessionId::from_time(now, attempt),
                    title: new.title.unwrap_or_default(),
                    started_at: now,
                    ended_at: None,
                    message_count: 0,
                };
                self.bus
                    .publish(AppEvent::SessionChanged(state.session.clone()));
                self.bus.publish(AppEvent::UnreadChanged(0));
                Ok(Response::Session(state.session.clone()))
            }
            Request::ExportSession(export) => Ok(Response::Export(ExportReply {
                // Nothing is written: a demo must not leave files behind.
                path: PathBuf::from(format!(
                    "/demo/{}.{}",
                    state.session.id,
                    json!(export.format).as_str().unwrap_or("txt")
                )),
                message_count: state.session.message_count,
            })),
            Request::ListModels => Ok(Response::Models(ModelList {
                models: state.models.clone(),
            })),
            Request::DownloadModel(model) => {
                let info = state.model_mut(&model.model)?;
                info.state = ModelState::Downloading;
                info.error = None;
                let part = info.progress.unwrap_or(0.);
                info.progress = Some(part);
                let info = info.clone();
                state.downloads.push((model.model, part));
                self.bus.publish(AppEvent::ModelChanged(info.clone()));
                Ok(Response::Model(info))
            }
            Request::CancelDownload(model) => {
                state.downloads.retain(|(id, _)| *id != model.model);
                let info = state.model_mut(&model.model)?;
                info.state = ModelState::NotDownloaded;
                let info = info.clone();
                self.bus.publish(AppEvent::ModelChanged(info.clone()));
                Ok(Response::Model(info))
            }
            Request::TestAlert(test) => {
                self.bus.publish(AppEvent::Alert(Alert {
                    level: if test.keyword {
                        AlertLevel::Keyword
                    } else {
                        AlertLevel::Normal
                    },
                    channel: None,
                    message_id: None,
                }));
                ack("test alert raised")
            }
            Request::FlagMessage(flag) => {
                let message = state
                    .messages
                    .iter_mut()
                    .find(|m| m.id == flag.id)
                    .ok_or_else(|| ApiError::new(ErrorCode::NotFound, "no such message"))?;
                message.flagged = flag.flagged;
                self.bus
                    .publish(AppEvent::MessageUpdated(Arc::new(message.clone())));
                Ok(Response::Message(Box::new(message.clone())))
            }
            // It works while the file has errors, and says that the file does not know it.
            Request::SetAlertsMuted(muted) => {
                let patch = json!({ "alerts": { "muted": muted.muted } });
                let mut reply = self.change_config(&mut state, &patch, false)?;
                if let Response::Update(reply) = &mut reply
                    && !state.issues.is_empty()
                {
                    let warning = "alerts.muted is not saved yet: config.toml has errors";
                    reply.warnings.push(warning.into());
                }
                Ok(reply)
            }
            Request::RestoreConfigFile => {
                let broken = !state.issues.is_empty();
                state.issues.clear();
                self.bus.publish(AppEvent::ConfigInvalid(Vec::new()));
                let mut reply = self.change_config(&mut state, &json!({}), false)?;
                if let Response::Update(reply) = &mut reply {
                    let copy = self.directory.join("config.invalid.toml");
                    reply.backup = broken.then_some(copy);
                }
                Ok(reply)
            }
            Request::ClearUnread => {
                state.unread = 0;
                self.bus.publish(AppEvent::UnreadChanged(0));
                ack("unread count cleared")
            }
            Request::ListSessions => Ok(Response::Sessions(SessionList {
                sessions: vec![state.session.clone()],
            })),
            Request::WaitForMessages(_) => Ok(Response::Wait(WaitReply {
                messages: Vec::new(),
                next_since_id: state.next_id - 1,
                timed_out: true,
                ids_restarted: false,
                warnings: Vec::new(),
                note: UNTRUSTED_NOTE.into(),
            })),
            Request::LaunchApp => {
                self.bus.publish(AppEvent::ShowWindow);
                ack("window shown")
            }
            Request::ReloadConfig => ack("configuration unchanged"),
            Request::RequestPermission(wanted)
                if wanted.permission == PermissionKind::Notifications
                    && state.permissions.notifications == PermissionState::NotDetermined =>
            {
                state.permissions.notifications = PermissionState::Granted;
                ack("allowed")
            }
            Request::GetConfigSchema | Request::OpenFolder(_) | Request::RequestPermission(_) => {
                Err(ApiError::new(
                    ErrorCode::Unsupported,
                    "the demo cannot do this",
                ))
            }
        }
    }

    fn change_config(&self, state: &mut State, patch: &Value, dry_run: bool) -> ApiResult {
        let mut value = state.config.to_value();
        merge(&mut value, patch);
        let config: Config = serde_json::from_value(value).map_err(|error| invalid("", error))?;
        if !(0.5..=4.0).contains(&config.ui.font_scale) {
            return Err(invalid("ui.font_scale", "must be 0.5 to 4.0"));
        }
        if config.channels.iter().any(|c| c.name.trim().is_empty()) {
            return Err(invalid("channels.name", "must not be empty"));
        }
        let config = Arc::new(config);
        let effects = if config.input.device == state.config.input.device {
            Vec::new()
        } else {
            vec![ConfigEffect::CaptureRestart]
        };
        let changed = *config != *state.config;
        if changed && !dry_run {
            state.config = config.clone();
            for model in &mut state.models {
                model.active = model.id == config.transcription.model;
                if model.active && model.state == ModelState::Downloaded {
                    model.state = ModelState::Ready;
                }
            }
            if !effects.is_empty() {
                let list = devices(state.scene);
                let device = config.input.device.as_deref();
                let known = device.and_then(|id| list.find_input(id).ok());
                // The capture goes on naming a device that was taken away, as in the app.
                if let Some(id) = device {
                    state.capture.device = Some(id.into());
                    state.capture.device_name = known.map(|d| d.name.clone());
                }
            }
            self.check_input(state, !effects.is_empty());
            self.bus.publish(AppEvent::ConfigChanged {
                revision: config.revision(),
                config: config.clone(),
                changed: Vec::new(),
                effects: effects.clone(),
            });
            self.bus.publish(AppEvent::McpHttpChanged(state.mcp()));
        }
        Ok(Response::Update(UpdateReply {
            applied: changed && !dry_run,
            changed: Vec::new(),
            effects,
            warnings: Vec::new(),
            revision: config.revision(),
            config: config.to_value(),
            backup: None,
        }))
    }

    /// What the controller does when the input or its channels change while the user wants to hear.
    fn check_input(&self, state: &mut State, other_device: bool) {
        let wanted =
            state.capture.state.is_active() || state.has_problem(ProblemKind::NoInputDevice);
        let no_device = wanted && state.config.input.device.is_none();
        let no_channel = wanted && state.config.enabled_channels().next().is_none();
        if other_device {
            if no_device {
                set_capture(&mut state.capture, CaptureState::Stopped);
            } else if wanted && !state.lost {
                set_capture(&mut state.capture, CaptureState::Running);
            }
            self.bus
                .publish(AppEvent::CaptureChanged(state.capture.clone()));
        }
        let had_channel = !state.has_problem(ProblemKind::NoChannels);
        let mut changed = false;
        for (kind, now) in [
            (ProblemKind::NoInputDevice, no_device),
            (ProblemKind::NoChannels, no_channel),
        ] {
            if state.has_problem(kind) != now {
                changed = true;
                state.problems.retain(|p| p.kind != kind);
                if now {
                    state.problems.push(problem(kind, Utc::now()));
                }
            }
        }
        if changed {
            self.bus
                .publish(AppEvent::ProblemsChanged(state.problems.clone()));
        }
        if no_channel && had_channel && !no_device {
            let text = "no channel is on";
            self.mark(state, SystemMarker::NoChannelOn, text, 0);
        } else if wanted && !no_channel && !had_channel {
            let text = "a channel is on again";
            self.mark(state, SystemMarker::ChannelOn, text, 9_000);
        }
    }

    /// Something to copy for the button in the settings. It opens nothing.
    fn write_token(&self) -> io::Result<()> {
        std::fs::create_dir_all(&self.directory)?;
        std::fs::write(self.directory.join("mcp-token"), "demo-token-opens-nothing")
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // It exists only when the token was copied.
        if self.directory.exists()
            && let Err(error) = std::fs::remove_dir_all(&self.directory)
        {
            tracing::warn!(%error, "demo directory not removed");
        }
    }
}

fn invalid(path: &str, message: impl ToString) -> ApiError {
    ApiError::new(ErrorCode::InvalidConfig, "the configuration is not valid")
        .issues(vec![ConfigIssue::new(path, message.to_string())])
}

fn input_patch(config: &Config, input: SetInput) -> Value {
    let mut channels = if input.replace {
        Vec::new()
    } else {
        config.channels.clone()
    };
    channels.retain(|c| !input.remove.contains(&c.index));
    for patch in input.channels {
        if channels.iter().all(|c| c.index != patch.index) {
            let name = format!("Channel {}", patch.index);
            channels.push(ChannelConfig::new(patch.index, name));
        }
        if let Some(channel) = channels.iter_mut().find(|c| c.index == patch.index) {
            channel.name = patch.name.unwrap_or_else(|| channel.name.clone());
            channel.color = patch.color.or_else(|| channel.color.take());
            channel.enabled = patch.enabled.unwrap_or(channel.enabled);
            channel.alerts = patch.alerts.unwrap_or(channel.alerts);
            channel.gate_dbfs = patch.gate_dbfs.unwrap_or(channel.gate_dbfs);
        }
    }
    channels.sort_by_key(|c| c.index);
    let mut patch = json!({ "channels": channels });
    if let Some(device) = input.device {
        patch["input"] = json!({ "device": device, "device_name": input.device_name });
    }
    patch
}

/// JSON merge patch (RFC 7396).
fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    if let Value::Object(target) = target {
        for (key, value) in patch {
            if value.is_null() {
                target.remove(key);
            } else {
                merge(target.entry(key.as_str()).or_insert(Value::Null), value);
            }
        }
    }
}

/// Whole words without regard to case. Enough for the lines of the demo.
fn find_keywords(text: &str, keywords: &[Keyword]) -> Vec<KeywordHit> {
    let mut hits: Vec<KeywordHit> = Vec::new();
    let mut start = None;
    let ends = text.char_indices().chain([(text.len(), ' ')]);
    for (at, character) in ends {
        match (character.is_alphanumeric(), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                start = None;
                let word = text[from..at].to_lowercase();
                if let Some(hit) = keywords.iter().find(|k| k.word.to_lowercase() == word) {
                    hits.push(KeywordHit {
                        keyword: hit.word.clone(),
                        start: from,
                        end: at,
                    });
                }
            }
            _ => {}
        }
    }
    hits
}

/// Does nothing: the demo changes nothing on this computer.
pub struct DemoPlatform;

impl Platform for DemoPlatform {
    fn notify(&self, _: Notification) {}
    fn request_attention(&self, _: AlertLevel) {}
    fn set_badge(&self, _: u32) {}
    fn set_keep_awake(&self, _: KeepAwake) {}
    fn raise_window(&self, _: AppWindow) {}
    fn set_always_on_top(&self, _: AppWindow, _: bool) {}
    fn microphone_permission(&self) -> PermissionState {
        PermissionState::NotApplicable
    }
    fn request_microphone_permission(&self, done: Box<dyn FnOnce(PermissionState) + Send>) {
        done(PermissionState::NotApplicable);
    }
    fn notification_permission(&self) -> PermissionState {
        PermissionState::NotApplicable
    }
    fn request_notification_permission(&self) {}
    fn open_settings(&self, _: SettingsPane) {}
    fn play_alert_tone(
        &self,
        _: opencomm_core::traits::AlertTone,
        done: Option<opencomm_core::traits::ToneCallback>,
    ) {
        if let Some(done) = done {
            done(Err(opencomm_core::traits::PlatformError::Unsupported));
        }
    }
    fn open_folder(&self, _: &Path) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(events: &async_channel::Receiver<AppEvent>) -> Vec<AppEvent> {
        std::iter::from_fn(|| events.try_recv().ok()).collect()
    }

    #[test]
    fn one_round_shows_everything_the_interface_must_handle() {
        let backend = DemoBackend::still(Scene::Live);
        let events = backend.subscribe();
        let mut seen = Vec::new();
        for _ in 0..ROUND_MS / 1000 {
            backend.advance(1000);
            seen.extend(drain(&events));
        }
        let count = |test: fn(&AppEvent) -> bool| seen.iter().filter(|e| test(e)).count();
        assert_eq!(count(|e| matches!(e, AppEvent::Lagged { .. })), 0);
        assert_eq!(count(|e| matches!(e, AppEvent::DeviceLost { .. })), 1);
        assert_eq!(count(|e| matches!(e, AppEvent::DeviceRecovered { .. })), 1);
        assert!(count(|e| matches!(e, AppEvent::DownloadProgress { .. })) > 10);
        let started = count(|e| matches!(e, AppEvent::SpeechStarted { .. }));
        assert_eq!(started, SCRIPT.len());
        let keyword = |e: &AppEvent| matches!(e, AppEvent::Alert(alert) if alert.level == AlertLevel::Keyword);
        assert!(count(keyword) >= 3);
        let messages: Vec<_> = seen
            .iter()
            .filter_map(|e| match e {
                AppEvent::Message { message, .. } if message.channel.is_some() => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(messages.len(), SCRIPT.len());
        assert_eq!(messages.iter().filter(|m| m.unclear).count(), 1);
        for language in [En, Es, Mixed, Unknown] {
            assert!(messages.iter().any(|m| m.language == language));
        }
        for number in 1..=5 {
            assert!(messages.iter().any(|m| m.channel == channel(number)));
        }
    }

    /// The numbers on the pictures and in the tests have to be possible in the real app.
    #[test]
    fn every_scene_obeys_the_rules_of_the_app() {
        for (name, scene) in Scene::ALL {
            let backend = DemoBackend::still(scene);
            let events = backend.subscribe();
            backend.0.pile_up(&backend.0.lock());
            let state = backend.0.lock();
            let longest = u32::from(state.config.transcription.max_wait_s) * 1000;
            assert!(state.queue.oldest_wait_ms <= longest, "{name}");
            for (older, newer) in state.messages.iter().zip(state.messages.iter().skip(1)) {
                assert!(older.id < newer.id && older.time <= newer.time, "{name}");
            }
            for message in &state.messages {
                // The wait, and then one transcription.
                assert!(message.latency_ms.unwrap_or(0) < longest + 4_000, "{name}");
            }
            let now = Utc::now();
            let mut waiting = Vec::new();
            for event in drain(&events) {
                if let AppEvent::SpeechStarted { started_at, .. } = event {
                    assert!(started_at <= now, "{name}: it starts in the future");
                    let ended = (now - started_at).num_milliseconds() - i64::from(SPOKEN_MS);
                    waiting.push(ended);
                }
            }
            assert_eq!(waiting.len(), WAITING + 1);
            assert!(
                waiting.iter().all(|ms| *ms <= i64::from(longest)),
                "{waiting:?}"
            );
        }
    }

    #[test]
    fn a_patch_changes_the_configuration_or_explains_why_not() {
        let backend = DemoBackend::still(Scene::Live);
        let update = |patch: Value| {
            let Value::Object(patch) = patch else {
                panic!("not an object");
            };
            let request = opencomm_core::api::UpdateConfig {
                patch,
                ..Default::default()
            };
            backend
                .request(Request::UpdateConfig(request))
                .wait_blocking()
        };
        update(json!({ "ui": { "font_scale": 1.3 } })).unwrap();
        assert_eq!(backend.config().ui.font_scale, 1.3);
        let error = update(json!({ "ui": { "font_scale": 9 } })).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidConfig);
        assert_eq!(error.issues[0].path, "ui.font_scale");
        assert!(update(json!({ "nonsense": 1 })).is_err());
        assert_eq!(backend.config().ui.font_scale, 1.3);
    }

    #[test]
    fn keyword_positions_are_character_boundaries() {
        let text = "¿Señal? SONIDO, playback";
        let keywords = [Keyword::new("sonido"), Keyword::new("playback")];
        let hits = find_keywords(text, &keywords);
        let words: Vec<_> = hits.iter().map(|h| &text[h.start..h.end]).collect();
        assert_eq!(words, ["SONIDO", "playback"]);
    }
}
