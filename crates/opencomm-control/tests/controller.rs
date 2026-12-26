//! The controller with invented audio, engine, models and operating system.

mod support;

use opencomm_core::{
    DEFAULT_MODEL_ID,
    api::{
        Ack, ApiResult, ChannelSelector, ConfigReply, DeviceList, ErrorCode, ExportFormat,
        ExportReply, ExportSession, FlagMessage, ModelInfo, ModelRef, NewSession, PermissionKind,
        Request, RequestPermission, SessionMessages, SetAlertsMuted, SetInput, TestAlert,
        TranscriptQuery, TranscriptReply, UpdateReply, WaitQuery, WaitReply,
    },
    backend::AppBackend,
    events::{AlertLevel, AppEvent, CaptureEvent, DropReason, EngineEvent},
    model::{Language, LossCause, Message, MessageKind, SessionMeta, SystemMarker},
    paths::AppPaths,
    status::{
        CaptureState, DeviceFailure, ModelBackend, ModelState, PermissionState, Problem,
        ProblemKind, QueueStatus,
    },
    traits::{AppWindow, KeepAwake, PlatformError},
};
use serde_json::json;
use std::{
    sync::{Arc, Mutex, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};
use support::{App, Call, DANTE, FakePlatform, HungDevices, STAGE_BOX, StageBoxes, channel, until};

fn all_messages(app: &App) -> Vec<Message> {
    let query = TranscriptQuery {
        since_id: Some(0),
        ..Default::default()
    };
    let reply: TranscriptReply = app.get(Request::GetTranscript(query));
    reply.messages
}

fn speech(app: &App) -> Vec<Message> {
    let mut messages = all_messages(app);
    messages.retain(|m| m.kind == MessageKind::Speech);
    messages
}

fn kinds(app: &App) -> Vec<ProblemKind> {
    app.status().problems.iter().map(|p| p.kind).collect()
}

/// What was lost: marker, cause, length, channel.
fn losses(app: &App) -> Vec<(SystemMarker, LossCause, u32, Option<u16>)> {
    let all = all_messages(app);
    let lost = all.iter().filter_map(|m| {
        let channel = m.channel.map(|c| c.number());
        Some((m.marker?, m.loss?, m.duration_ms, channel))
    });
    lost.collect()
}

fn set_device(app: &App, device: &str, force: bool) -> ApiResult {
    app.ask(Request::SetInput(SetInput {
        device: Some(device.into()),
        force,
        ..Default::default()
    }))
}

fn drain(events: &async_channel::Receiver<AppEvent>) -> Vec<AppEvent> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

#[test]
fn an_utterance_becomes_a_saved_message_and_events_in_order() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.status();
    let events = app.handle.subscribe();
    app.engine
        .say(channel(1), "FOH, sube los monitores por favor");
    until("the message is stored", || !speech(&app).is_empty());

    let message = speech(&app).remove(0);
    assert_eq!(message.sender, "Stage Manager");
    assert_eq!(message.language, Language::Es);
    assert_eq!(message.keywords[0].keyword, "FOH");
    assert_eq!(message.latency_ms, Some(300));

    let names: Vec<_> = drain(&events)
        .into_iter()
        .map(|e| match e {
            AppEvent::SpeechStarted { .. } => "started",
            AppEvent::SpeechEnded { .. } => "ended",
            AppEvent::Transcribing { .. } => "transcribing",
            AppEvent::Message { utterance, .. } => {
                assert!(utterance.is_some());
                "message"
            }
            AppEvent::Alert(alert) => {
                assert_eq!(alert.level, AlertLevel::Keyword);
                assert_eq!(alert.message_id, Some(message.id));
                "alert"
            }
            AppEvent::UnreadChanged(1) => "unread",
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    let expected = [
        "started",
        "ended",
        "transcribing",
        "message",
        "alert",
        "unread",
    ];
    assert_eq!(names, expected);

    let status = app.status();
    assert_eq!((status.last_message_id, status.unread), (message.id, 1));
    // On disk before anyone closed the app.
    let file = app
        .paths
        .sessions
        .join(format!("{}.jsonl", status.session.id));
    assert!(
        std::fs::read_to_string(file)
            .unwrap()
            .contains("sube los monitores")
    );
    app.stop();
}

#[test]
fn message_ids_continue_after_a_restart_and_in_a_new_session() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    for text in ["uno", "dos", "tres"] {
        app.engine.say(channel(1), text);
    }
    until("three messages", || speech(&app).len() == 3);
    let last = app.status().last_message_id;
    app.stop();

    let app = App::controller(home.path());
    assert_eq!(app.status().last_message_id, last);
    assert_eq!(speech(&app).len(), 3);
    let old = app.status().session.id;
    let events = app.handle.subscribe();
    let new: SessionMeta = app.get(Request::NewSession(NewSession {
        title: Some("Show".into()),
    }));
    assert_eq!(new.title, "Show");
    assert_ne!(new.id, old);
    assert!(matches!(events.try_recv(), Ok(AppEvent::SessionChanged(m)) if m == new));
    app.engine.say(channel(1), "cuatro");
    until("the fourth message", || {
        app.status().last_message_id == last + 1
    });
    // A client with an old id still gets what it missed.
    let query = TranscriptQuery {
        since_id: Some(last - 1),
        ..Default::default()
    };
    let reply: TranscriptReply = app.get(Request::GetTranscript(query));
    let texts: Vec<_> = reply.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["tres", "cuatro"]);
    app.stop();
}

#[test]
fn capture_starts_stops_and_leaves_markers() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    let error = app.ask(Request::StartCapture).unwrap_err();
    assert_eq!(error.code, ErrorCode::NoInputDevice);
    assert!(error.hint.is_some());

    app.set_up();
    app.engine.take_calls();
    app.capture.take_calls();
    app.ask(Request::StartCapture).unwrap();
    app.ask(Request::StartCapture).unwrap();
    let status = app.status();
    assert_eq!(status.capture.state, CaptureState::Running);
    assert_eq!(status.channels[0].peak_dbfs, Some(-20.0));
    assert_eq!(app.capture.take_calls(), [format!("start {DANTE}")]);
    assert_eq!(app.engine.take_calls(), ["start"]);

    app.capture.send(CaptureEvent::DeviceLost {
        device_name: "Dante".into(),
        failure: DeviceFailure::NotConnected,
        reason: "Dante is not available".into(),
    });
    app.capture.send(CaptureEvent::DeviceRecovered {
        device_name: "Dante".into(),
        missed_ms: 4200,
    });
    for lost_ms in [100, 200, 300] {
        app.capture.send(CaptureEvent::AudioLost {
            cause: LossCause::Overrun,
            lost_ms,
            at: chrono::Utc::now(),
        });
    }
    app.ask(Request::StopCapture).unwrap();
    app.status();
    let markers: Vec<_> = all_messages(&app)
        .iter()
        .map(|m| (m.marker.unwrap(), m.duration_ms))
        .collect();
    let expected = [
        (SystemMarker::CaptureStarted, 0),
        (SystemMarker::DeviceLost, 0),
        (SystemMarker::DeviceRecovered, 4200),
        // The first one at once, the others together, at the latest when the capture stops.
        (SystemMarker::AudioMissed, 100),
        (SystemMarker::AudioMissed, 500),
        (SystemMarker::CaptureStopped, 0),
    ];
    assert_eq!(markers, expected);
    assert_eq!(app.engine.take_calls(), ["stop"]);
    let calls = app.platform.take_calls();
    let awake: Vec<_> = calls
        .iter()
        .filter_map(|c| match c {
            Call::KeepAwake(mode) => Some(*mode),
            _ => None,
        })
        .collect();
    assert_eq!(awake, [KeepAwake::SystemAndDisplay, KeepAwake::Off]);
    let banners = calls.iter().filter(|c| matches!(c, Call::Notify(_)));
    assert_eq!(banners.count(), 1, "only the lost device: {calls:?}");
    app.stop();
}

#[test]
fn auto_start_waits_for_a_missing_device_without_an_error() {
    let home = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(home.path());
    paths.create().unwrap();
    let text = "[input]\ndevice = \"coreaudio:gone\"\nauto_start = true\n[[channels]]\nindex = 1\nname = \"Director\"\n";
    std::fs::write(paths.config_file(), text).unwrap();
    let app = App::controller(home.path());
    let status = app.status();
    assert_eq!(status.capture.state, CaptureState::Reconnecting);
    assert!(status.capture.reason.is_some());
    assert_eq!(status.last_error, None);
    app.stop();
}

#[test]
fn the_microphone_question_comes_before_the_capture() {
    let home = tempfile::tempdir().unwrap();
    let platform = FakePlatform {
        microphone: Mutex::new(PermissionState::NotDetermined),
        ..Default::default()
    };
    let app = App::controller_with(home.path(), platform, &[]);
    app.set_up();
    // The capture still names a device from before, and the status names the chosen one.
    app.capture.keep_name("box-1", STAGE_BOX, true);
    app.status();
    let events = app.handle.subscribe();
    app.ask(Request::StartCapture).unwrap();
    until("capture runs", || {
        app.status().capture.state == CaptureState::Running
    });
    let mut asking = drain(&events).into_iter().filter_map(|event| match event {
        AppEvent::CaptureChanged(c) if c.state == CaptureState::Starting => Some(c),
        _ => None,
    });
    let asking = asking.next().unwrap();
    assert_eq!(asking.device.as_deref(), Some(DANTE));
    assert_eq!(
        asking.device_name.as_deref(),
        Some("Dante Virtual Soundcard")
    );
    assert!(!asking.device_name_shared);
    assert!(app.platform.take_calls().contains(&Call::AskMicrophone));
    app.stop();

    let home = tempfile::tempdir().unwrap();
    let platform = FakePlatform {
        microphone: Mutex::new(PermissionState::NotDetermined),
        microphone_answer: Mutex::new(PermissionState::Denied),
        ..Default::default()
    };
    let app = App::controller_with(home.path(), platform, &[]);
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    until("the refusal is reported", || {
        let error = app.status().last_error;
        error.is_some_and(|e| e.code == ErrorCode::PermissionDenied)
    });
    assert_eq!(app.status().capture.state, CaptureState::Stopped);
    assert!(
        !app.capture
            .take_calls()
            .iter()
            .any(|c| c.starts_with("start"))
    );
    let error = app.ask(Request::StartCapture).unwrap_err();
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    let ask = Request::RequestPermission(RequestPermission {
        permission: PermissionKind::Microphone,
    });
    app.ask(ask).unwrap();
    let calls = app.platform.take_calls();
    assert!(calls.iter().any(|c| matches!(c, Call::Settings(_))));
    app.stop();
}

#[test]
fn a_configuration_change_reaches_everyone() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.status();
    app.capture.take_calls();
    app.engine.take_calls();
    let events = app.handle.subscribe();

    let channels = json!({ "channels": [
        { "index": 1, "name": "Stage Manager" },
        { "index": 5, "name": "Video" },
    ]});
    let reply = app.patch(channels).unwrap();
    let reply = UpdateReply::try_from(reply).unwrap();
    assert!(reply.applied && reply.effects.is_empty(), "{reply:?}");
    assert_eq!(app.engine.take_calls(), ["apply [1, 5]"]);
    assert_eq!(app.capture.take_calls(), ["channels [1, 5]"]);
    assert_eq!(app.handle.config().channels.len(), 2);
    let seen = drain(&events);
    let AppEvent::ConfigChanged { revision, .. } = &seen[0] else {
        panic!("{seen:?}");
    };
    assert_eq!(*revision, reply.revision);

    // A name changes nothing in the audio.
    app.patch(json!({ "channels": [
        { "index": 1, "name": "SM" },
        { "index": 5, "name": "Video" },
    ]}))
    .unwrap();
    assert!(app.engine.take_calls().is_empty() && app.capture.take_calls().is_empty());

    app.patch(json!({ "input": { "device": "MacBook Pro Microphone" } }))
        .unwrap();
    let start = "start MacBook Pro Microphone".to_owned();
    assert_eq!(app.capture.take_calls(), [start]);
    app.patch(json!({ "ui": { "always_on_top": true } }))
        .unwrap();
    let calls = app.platform.take_calls();
    assert!(calls.contains(&Call::OnTop(AppWindow::Main, true)));

    app.patch(json!({ "input": { "device": null } })).unwrap();
    assert_eq!(app.capture.take_calls(), ["stop"]);

    let error = app
        .patch(json!({ "vad": { "sensitivity": 300 } }))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidConfig);
    assert_eq!(error.issues[0].path, "vad.sensitivity");
    app.stop();
}

#[test]
fn a_model_loads_as_soon_as_it_is_downloaded() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    until("the first model is ready", || {
        app.status().model.state == ModelState::Ready
    });
    let load = format!("load {DEFAULT_MODEL_ID}");
    assert_eq!(app.engine.take_calls(), ["apply []".to_owned(), load]);

    let patch = json!({ "transcription": { "model": "small-model" } });
    let reply = UpdateReply::try_from(app.patch(patch).unwrap()).unwrap();
    assert!(reply.warnings.iter().any(|w| w.contains("download_model")));
    let model = app.status().model;
    assert_eq!(model.state, ModelState::NotDownloaded);
    assert_eq!(model.loaded_id.as_deref(), Some(DEFAULT_MODEL_ID));

    let events = app.handle.subscribe();
    let _: ModelInfo = app.get(Request::DownloadModel(ModelRef {
        model: "small-model".into(),
    }));
    until("the model is ready", || {
        app.status().model.state == ModelState::Ready
    });
    assert_eq!(app.engine.take_calls(), ["load small-model"]);
    let seen = drain(&events);
    let progress = |e: &AppEvent| matches!(e, AppEvent::DownloadProgress { .. });
    assert!(seen.iter().any(progress));

    app.engine.send(EngineEvent::Model {
        id: "small-model".into(),
        state: ModelState::Failed,
        error: Some("damaged".into()),
    });
    until("the failure is visible", || {
        app.status().model.state == ModelState::Failed
    });
    assert!(app.status().last_error.unwrap().message.contains("damaged"));

    let unknown = Request::DownloadModel(ModelRef { model: "x".into() });
    assert_eq!(app.ask(unknown).unwrap_err().code, ErrorCode::UnknownModel);
    app.stop();
}

#[test]
fn an_audio_file_waits_for_the_model_and_not_for_a_permission() {
    let home = tempfile::tempdir().unwrap();
    let app = App::with_input_file(home.path(), DANTE);
    let status = app.status();
    assert_eq!(status.capture.state, CaptureState::Stopped);
    assert_eq!(status.capture.device.as_deref(), Some(DANTE));
    let _: ModelInfo = app.get(Request::DownloadModel(ModelRef {
        model: DEFAULT_MODEL_ID.into(),
    }));
    until("the file plays", || {
        app.status().capture.state == CaptureState::Running
    });
    app.stop();
}

#[test]
fn a_vocabulary_that_the_model_ignores_gives_a_warning() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    let warns = |patch| {
        let reply = UpdateReply::try_from(app.patch(patch).unwrap()).unwrap();
        reply.warnings.iter().any(|w| w.contains("vocabulary"))
    };
    assert!(warns(
        json!({ "transcription": { "vocabulary": ["Marisol"] } })
    ));
    assert!(!warns(json!({ "ui": { "font_scale": 1.2 } })));
    assert!(!warns(
        json!({ "transcription": { "model": "small-model" } })
    ));
    assert!(warns(
        json!({ "transcription": { "model": DEFAULT_MODEL_ID } })
    ));
    app.stop();
}

#[test]
fn lost_speech_is_visible_and_the_reason_is_reported_once() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller_with(home.path(), FakePlatform::default(), &[]);
    app.set_up();
    app.status();
    let events = app.handle.subscribe();
    app.engine.drop_speech(channel(2), DropReason::Filtered);
    app.engine.drop_speech(channel(2), DropReason::NoModel);
    app.engine.drop_speech(channel(2), DropReason::NoModel);
    app.engine.drop_speech(channel(2), DropReason::EngineError);
    app.status();
    let messages = all_messages(&app);
    let markers: Vec<_> = messages.iter().filter_map(|m| m.marker).collect();
    use SystemMarker::{AudioMissed, TranscriptionFailed};
    assert_eq!(markers, [AudioMissed, AudioMissed, TranscriptionFailed]);
    assert_eq!(messages[0].sender, "Director");
    let seen = drain(&events);
    let count = |f: fn(&AppEvent) -> bool| seen.iter().filter(|e| f(e)).count();
    assert_eq!(count(|e| matches!(e, AppEvent::SegmentDropped { .. })), 4);
    assert_eq!(count(|e| matches!(e, AppEvent::Error(_))), 1);
    assert_eq!(count(|e| matches!(e, AppEvent::Alert(_))), 0);
    assert_eq!(app.status().unread, 0);
    app.stop();
}

#[test]
fn alerts_follow_the_configuration() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    let say = |n: u16, text: &str| {
        let before = app.status().last_message_id;
        app.engine.say(channel(n), text);
        until("the message", || app.status().last_message_id > before);
        app.platform.take_calls()
    };
    let banners = |calls: &[Call]| -> Vec<(String, Option<String>)> {
        calls
            .iter()
            .filter_map(|c| match c {
                Call::Notify(n) => Some((n.body.clone(), n.subtitle.clone())),
                _ => None,
            })
            .collect()
    };
    app.patch(json!({ "alerts": { "sound": { "enabled": true } } }))
        .unwrap();
    app.platform.take_calls();

    let calls = say(1, "standby");
    assert_eq!(banners(&calls), [("standby".into(), None)]);
    assert!(calls.contains(&Call::Attention(AlertLevel::Normal)));
    assert!(calls.contains(&Call::Badge(1)));
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, Call::Tone(t) if t.device == "auto"))
    );
    assert!(!calls.contains(&Call::Raise(AppWindow::Main)));

    // A burst: no more banners now, but the newest one follows.
    for i in 0..5 {
        let calls = say(1, &format!("burst {i}"));
        assert!(banners(&calls).is_empty(), "{calls:?}");
        assert!(!calls.iter().any(|c| matches!(c, Call::Tone(_))));
    }
    // A keyword is never held back.
    let calls = say(1, "audio, baja el dos");
    let expected = ("audio, baja el dos".into(), Some("audio".into()));
    assert_eq!(banners(&calls), [expected]);
    assert!(calls.contains(&Call::Raise(AppWindow::Main)));
    assert!(calls.contains(&Call::Attention(AlertLevel::Keyword)));
    let mut late = Vec::new();
    until("the newest message of the burst", || {
        late.extend(app.platform.take_calls());
        !banners(&late).is_empty()
    });
    assert_eq!(banners(&late), [("burst 4".into(), None)]);

    app.ask(Request::SetAlertsMuted(SetAlertsMuted { muted: true }))
        .unwrap();
    app.platform.take_calls();
    let events = app.handle.subscribe();
    let calls = say(2, "audio, urgente");
    assert!(
        calls.iter().all(|c| matches!(c, Call::Badge(_))),
        "{calls:?}"
    );
    let flash = |e: &AppEvent| matches!(e, AppEvent::Alert(_));
    assert!(drain(&events).iter().any(flash), "the flash stays");

    app.patch(json!({ "alerts": { "muted": false }, "channels": [
        { "index": 2, "name": "Director", "alerts": false },
    ]}))
    .unwrap();
    app.platform.take_calls();
    drain(&events);
    let calls = say(2, "audio, urgente");
    assert!(
        calls.iter().all(|c| matches!(c, Call::Badge(_))),
        "{calls:?}"
    );
    assert!(!drain(&events).iter().any(flash));

    app.ask(Request::ClearUnread).unwrap();
    assert_eq!(app.status().unread, 0);
    assert!(app.platform.take_calls().contains(&Call::Badge(0)));
    app.stop();
}

#[test]
fn unclear_speech_with_a_keyword_raises_the_keyword_alert() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.status();
    app.platform.take_calls();
    let events = app.handle.subscribe();
    app.engine
        .say_unclear(channel(1), "audio, the vocal is gone");
    until("the message", || speech(&app).len() == 1);
    let message = speech(&app).remove(0);
    // A missed call is worse than a doubtful alert, and the message still says that it is doubtful.
    assert!(message.unclear);
    assert_eq!(message.keywords.len(), 1);
    let alert = drain(&events).into_iter().find_map(|e| match e {
        AppEvent::Alert(alert) => Some(alert.level),
        _ => None,
    });
    assert_eq!(alert, Some(AlertLevel::Keyword));
    let calls = app.platform.take_calls();
    assert!(calls.contains(&Call::Attention(AlertLevel::Keyword)));
    let banner = |c: &Call| matches!(c, Call::Notify(n) if n.subtitle.as_deref().is_some_and(|s| s.contains("unclear")));
    assert!(calls.iter().any(banner), "{calls:?}");
    let query = WaitQuery {
        since_id: Some(0),
        keywords_only: true,
        ..Default::default()
    };
    let reply: WaitReply = app.get(Request::WaitForMessages(query));
    assert_eq!(reply.messages.len(), 1);
    // Speech that the model did not understand at all is not hidden.
    app.platform.take_calls();
    app.engine.say_unclear(channel(2), "");
    until("the empty message", || speech(&app).len() == 2);
    let message = speech(&app).remove(1);
    assert!(message.unclear && message.text.is_empty() && message.keywords.is_empty());
    // Two banners in one second would be too many, so it may come a little later.
    until("the banner", || {
        let is = |c: &Call| matches!(c, Call::Notify(n) if n.body == message.readable_text());
        app.platform.take_calls().iter().any(is)
    });
    app.stop();
}

#[test]
fn a_hung_audio_driver_gives_errors_and_not_a_hang() {
    let home = tempfile::tempdir().unwrap();
    let platform = FakePlatform::default();
    let app = App::build(home.path(), platform, &[], Arc::new(HungDevices), None);
    app.set_up();
    let start = Instant::now();
    let error = app.ask(Request::ListAudioDevices).unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    let waited = start.elapsed();
    assert!((9..13).contains(&waited.as_secs()), "{waited:?}");

    app.ask(Request::StartCapture).unwrap();
    app.capture.hangs.store(true, SeqCst);
    let (sessions, session) = (app.paths.sessions.clone(), app.status().session.id);
    app.stop();
    let text = std::fs::read_to_string(sessions.join(format!("{session}.jsonl"))).unwrap();
    assert!(text.contains("capture_stopped"), "{text}");
}

#[test]
fn a_device_that_nobody_could_check_does_not_replace_the_one_that_is_heard() {
    let home = tempfile::tempdir().unwrap();
    let platform = FakePlatform::default();
    let app = App::build(home.path(), platform, &[], Arc::new(HungDevices), None);
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.status();
    app.capture.take_calls();
    let other = "coreaudio:BuiltInMic";
    let error = set_device(&app, other, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::DeviceNotFound);
    assert!(error.hint.unwrap().contains("force"));
    app.patch(json!({ "input": { "device": other } }))
        .unwrap_err();
    assert!(app.capture.take_calls().is_empty());
    assert_eq!(app.handle.config().input.device.as_deref(), Some(DANTE));
    // Everything else can still change, and the user can insist.
    app.patch(json!({ "vad": { "sensitivity": 70 } })).unwrap();
    let reply = UpdateReply::try_from(set_device(&app, other, true).unwrap()).unwrap();
    assert!(!reply.warnings.is_empty());
    assert_eq!(app.capture.take_calls(), [format!("start {other}")]);

    // When nothing is heard, a driver that hangs does not forbid another device.
    app.capture.get_stuck();
    app.status();
    let reply = UpdateReply::try_from(set_device(&app, DANTE, false).unwrap()).unwrap();
    assert!(!reply.warnings.is_empty());
    app.stop();
}

#[test]
fn a_device_that_does_not_open_is_not_called_disconnected() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.status();
    app.platform.take_calls();
    let input = || {
        let mut problems = app.status().problems;
        problems.retain(|p| p.kind == ProblemKind::InputDevice);
        problems.remove(0).error
    };
    let lost = |failure, reason: &str| {
        app.capture.fail(failure, reason);
        app.capture.send(CaptureEvent::DeviceLost {
            device_name: "Dante Virtual Soundcard".into(),
            failure,
            reason: reason.into(),
        });
    };
    lost(DeviceFailure::CannotOpen, "the sample rate changed");
    let error = input();
    assert_eq!(error.code, ErrorCode::Audio);
    assert_eq!(
        error.message,
        "Dante Virtual Soundcard does not open: the sample rate changed"
    );
    let marker = all_messages(&app).pop().unwrap();
    assert_eq!(marker.marker, Some(SystemMarker::DeviceLost));
    assert!(marker.text.starts_with(&error.message), "{}", marker.text);
    let calls = app.platform.take_calls();
    let banner = |c: &Call| matches!(c, Call::Notify(n) if n.body.contains("does not open"));
    assert!(calls.iter().any(banner), "{calls:?}");

    // The same outage with another cause: the problem follows, without another marker.
    app.capture
        .fail(DeviceFailure::NotConnected, "it is not in the list");
    let error = input();
    assert_eq!(error.code, ErrorCode::DeviceNotFound);
    assert!(error.message.contains("is not connected"), "{error:?}");
    app.capture
        .fail(DeviceFailure::NoAudio, "nothing came for 10 s");
    let error = input();
    assert_eq!(error.code, ErrorCode::Audio);
    assert!(error.message.contains("sends no audio: nothing came"));
    // Only the system can say that another program has it, and two inputs with one name are connected.
    app.capture.fail(DeviceFailure::InUse, "resource busy");
    let error = input();
    assert_eq!(error.code, ErrorCode::Audio);
    assert_eq!(
        error.message,
        "Dante Virtual Soundcard is used by another program: resource busy"
    );
    let reason = "two inputs are named Dante Virtual Soundcard";
    app.capture.fail(DeviceFailure::Ambiguous, reason);
    let error = input();
    assert_eq!(error.code, ErrorCode::DeviceAmbiguous);
    assert_eq!(error.message, reason);
    assert!(error.hint.unwrap().contains("ask the user"));
    let markers = all_messages(&app);
    let lost = markers
        .iter()
        .filter(|m| m.marker == Some(SystemMarker::DeviceLost));
    assert_eq!(lost.count(), 1);
    app.stop();
}

#[test]
fn capture_without_a_channel_is_a_problem() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    assert!(kinds(&app).is_empty());
    let enable = |enabled: bool| {
        let channels = json!([
            { "index": 1, "name": "Stage Manager", "enabled": enabled },
            { "index": 2, "name": "Director", "enabled": false },
        ]);
        app.patch(json!({ "channels": channels })).unwrap();
    };
    enable(false);
    assert_eq!(kinds(&app), [ProblemKind::NoChannels]);
    let reason = app.status().capture.reason.unwrap();
    assert!(reason.contains("no channel is enabled"), "{reason}");
    enable(true);
    assert!(kinds(&app).is_empty());
    assert_eq!(app.status().capture.reason, None);
    enable(false);
    app.ask(Request::StopCapture).unwrap();
    assert!(kinds(&app).is_empty());
    app.stop();
}

/// Who only reads the log must see from where on nothing is transcribed, and until when.
#[test]
fn the_log_says_when_no_channel_is_on() {
    use SystemMarker::{CaptureStarted, CaptureStopped, ChannelOn, NoChannelOn};
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    let enable = |on: bool| {
        let channels = json!([
            { "index": 1, "name": "Stage Manager", "enabled": on },
            { "index": 2, "name": "Director", "enabled": false },
        ]);
        app.patch(json!({ "channels": channels })).unwrap();
        app.status();
    };
    let mut seen = 0;
    let mut new_markers = || {
        app.status();
        let all = all_messages(&app);
        let new: Vec<_> = all[seen..].iter().map(|m| m.marker.unwrap()).collect();
        seen = all.len();
        new
    };
    enable(false);
    assert!(new_markers().is_empty(), "nobody wants to listen");
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(new_markers(), [NoChannelOn, CaptureStarted]);
    // Other changes do not repeat it.
    app.patch(json!({ "vad": { "sensitivity": 60 } })).unwrap();
    app.ask(Request::StartCapture).unwrap();
    assert!(new_markers().is_empty());
    std::thread::sleep(Duration::from_millis(60));
    enable(true);
    assert_eq!(new_markers(), [ChannelOn]);
    let last = all_messages(&app).pop().unwrap();
    assert!((60..15_000).contains(&last.duration_ms), "{last:?}");
    app.patch(json!({ "vad": { "sensitivity": 50 } })).unwrap();
    assert!(new_markers().is_empty());

    // A stop ends it, and its own marker says so. The next start begins again.
    enable(false);
    app.ask(Request::StopCapture).unwrap();
    assert_eq!(new_markers(), [NoChannelOn, CaptureStopped]);
    enable(true);
    enable(false);
    assert!(new_markers().is_empty(), "nobody wants to listen");
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(new_markers(), [NoChannelOn, CaptureStarted]);

    // The same for a device that is taken away while capture stays wanted.
    app.patch(json!({ "input": { "device": null } })).unwrap();
    assert_eq!(new_markers(), [CaptureStopped]);
    app.patch(json!({ "vad": { "sensitivity": 60 } })).unwrap();
    assert!(new_markers().is_empty());
    app.patch(json!({ "input": { "device": DANTE } })).unwrap();
    assert_eq!(new_markers(), [NoChannelOn, CaptureStarted]);
    enable(true);
    assert_eq!(new_markers(), [ChannelOn]);
    app.stop();
}

/// Capture that ends before its device ever sent audio has no other marker for that.
#[test]
fn no_channel_on_ends_also_when_the_device_never_opened() {
    use SystemMarker::{CaptureStopped, ChannelOn, NoChannelOn};
    let markers =
        |app: &App| -> Vec<_> { all_messages(app).iter().filter_map(|m| m.marker).collect() };
    let missing = |app: &App| set_device(app, "coreaudio:gone", true).unwrap();
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    missing(&app);
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
    assert_eq!(markers(&app), [NoChannelOn]);
    app.ask(Request::StopCapture).unwrap();
    app.status();
    assert_eq!(markers(&app), [NoChannelOn, CaptureStopped]);
    // Once, and not without a beginning.
    app.ask(Request::StopCapture).unwrap();
    app.ask(Request::NewSession(NewSession::default())).unwrap();
    assert_eq!(markers(&app), [NoChannelOn, CaptureStopped]);

    // The device is taken away, or a channel comes back.
    app.ask(Request::StartCapture).unwrap();
    app.patch(json!({ "input": { "device": null } })).unwrap();
    app.status();
    assert_eq!(markers(&app)[2..], [NoChannelOn, CaptureStopped]);
    missing(&app);
    app.status();
    app.patch(json!({ "channels": [{ "index": 1, "name": "SM" }] }))
        .unwrap();
    app.ask(Request::StopCapture).unwrap();
    app.status();
    assert_eq!(markers(&app)[4..], [NoChannelOn, ChannelOn]);

    // The app closes.
    app.patch(json!({ "channels": [] })).unwrap();
    app.ask(Request::StartCapture).unwrap();
    app.stop();
    let app = App::controller(home.path());
    assert_eq!(markers(&app)[6..], [NoChannelOn, CaptureStopped]);
    app.stop();
}

#[test]
fn no_channel_on_ends_when_the_capture_was_already_gone() {
    use SystemMarker::{CaptureStarted, CaptureStopped, DeviceLost, NoChannelOn};
    let markers =
        |app: &App| -> Vec<_> { all_messages(app).iter().filter_map(|m| m.marker).collect() };
    // It ended by itself and waits for the next try.
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.patch(json!({ "input": { "device": DANTE } })).unwrap();
    app.ask(Request::StartCapture).unwrap();
    app.status();
    app.capture.give_up();
    app.status();
    app.ask(Request::StopCapture).unwrap();
    app.status();
    let expected = [NoChannelOn, CaptureStarted, DeviceLost, CaptureStopped];
    assert_eq!(markers(&app), expected);
    app.stop();

    // The user does not allow the microphone, or stops before the answer.
    let home = tempfile::tempdir().unwrap();
    let platform = FakePlatform {
        microphone: Mutex::new(PermissionState::NotDetermined),
        microphone_answer: Mutex::new(PermissionState::Denied),
        ..FakePlatform::default()
    };
    let app = App::controller_with(home.path(), platform, &[]);
    app.patch(json!({ "input": { "device": DANTE } })).unwrap();
    app.ask(Request::StartCapture).unwrap();
    app.status();
    assert_eq!(markers(&app), [NoChannelOn, CaptureStopped]);
    app.stop();
}

#[test]
fn the_last_message_with_a_keyword_is_found_behind_others() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.engine.say(channel(1), "FOH, sube monitores");
    for i in 0..5 {
        app.engine.say(channel(2), &format!("line {i}"));
    }
    let query = TranscriptQuery {
        keywords_only: true,
        limit: Some(1),
        ..Default::default()
    };
    let reply: TranscriptReply = app.get(Request::GetTranscript(query));
    assert_eq!(reply.messages.len(), 1);
    assert_eq!(reply.messages[0].text, "FOH, sube monitores");
    // A follower goes on after everything that it was not shown.
    assert_eq!(reply.next_since_id, 6);
    app.stop();
}

#[test]
fn a_crash_leaves_one_marker_with_its_length() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.engine.say(channel(1), "standby");
    until("the message", || speech(&app).len() == 1);
    let session = app.status().session.id;
    let file = app.paths.sessions.join(format!("{session}.jsonl"));
    // What a crash leaves: the file without the note that the session ended.
    let text = std::fs::read(&file).unwrap();
    app.stop();
    std::fs::write(&file, text).unwrap();
    let last_seen = std::time::SystemTime::now() + Duration::from_millis(1500);
    let handle = std::fs::File::options().append(true).open(&file).unwrap();
    handle.set_modified(last_seen).unwrap();
    std::thread::sleep(Duration::from_millis(3500));

    let gaps = |app: &App| -> Vec<Message> {
        let mut messages = all_messages(app);
        messages.retain(|m| m.marker == Some(SystemMarker::AppNotRunning));
        messages
    };
    let app = App::controller(home.path());
    assert_eq!(app.status().session.id, session);
    let found = gaps(&app);
    assert_eq!(found.len(), 1);
    assert!((1900..4000).contains(&found[0].duration_ms), "{found:?}");
    assert!((chrono::Utc::now() - found[0].time).num_seconds() < 5);
    app.stop();
    // After a normal end there is none.
    let app = App::controller(home.path());
    assert_eq!(gaps(&app).len(), 1);
    app.stop();
}

#[test]
fn the_session_file_says_that_the_app_is_running() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.engine.say(channel(1), "standby");
    until("the message", || speech(&app).len() == 1);
    let session = app.status().session.id;
    let file = app.paths.sessions.join(format!("{session}.jsonl"));
    let modified = || std::fs::metadata(&file).unwrap().modified().unwrap();
    let before = modified();
    until("a note after about 10 s without a message", || {
        modified() > before + Duration::from_secs(1)
    });
    app.stop();
}

#[test]
fn a_capture_that_ends_by_itself_starts_again() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.status();
    app.capture.take_calls();
    app.platform.take_calls();
    app.capture.give_up();
    let status = app.status();
    assert_eq!(status.capture.state, CaptureState::Reconnecting);
    assert_eq!(kinds(&app), [ProblemKind::Capture]);
    let banner = |c: &Call| matches!(c, Call::Notify(_));
    assert!(app.platform.take_calls().iter().any(banner));
    let running = || app.status().capture.state == CaptureState::Running;
    let waited = until("the capture runs again", running);
    assert!(waited > Duration::from_millis(700), "{waited:?}");
    assert_eq!(app.capture.take_calls(), [format!("start {DANTE}")]);
    assert!(kinds(&app).is_empty());

    // The second time it waits longer, but the user does not have to.
    app.capture.give_up();
    std::thread::sleep(Duration::from_millis(1300));
    assert!(app.capture.take_calls().is_empty());
    app.ask(Request::StartCapture).unwrap();
    assert!(running());
    app.capture.give_up();
    app.ask(Request::StopCapture).unwrap();
    app.capture.take_calls();
    assert_eq!(app.status().capture.state, CaptureState::Stopped);
    let markers: Vec<_> = all_messages(&app).iter().filter_map(|m| m.marker).collect();
    let (lost, found) = (SystemMarker::DeviceLost, SystemMarker::DeviceRecovered);
    let expected = [
        SystemMarker::CaptureStarted,
        lost,
        found,
        lost,
        found,
        lost,
        SystemMarker::CaptureStopped,
    ];
    assert_eq!(markers, expected);
    let gap = all_messages(&app)[2].duration_ms;
    assert!((800..3000).contains(&gap), "{gap}");
    app.stop();
}

#[test]
fn a_test_alert_reports_a_sound_that_cannot_play() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.patch(json!({ "alerts": { "muted": true } })).unwrap();
    let test = Request::TestAlert(TestAlert { keyword: true });
    let ack: Ack = app.get(test.clone());
    assert_eq!(ack.message, "alert raised: flash, notification, Dock");
    app.patch(json!({ "alerts": { "sound": { "enabled": true } } }))
        .unwrap();
    let ack: Ack = app.get(test.clone());
    assert!(ack.message.ends_with("sound"));

    let missing = DeviceList::default().find_output("auto").unwrap_err();
    *app.platform.tone_error.lock().unwrap() = Some(PlatformError::Device(missing));
    let error = app.ask(test).unwrap_err();
    assert_eq!(error.code, ErrorCode::DeviceNotFound);

    // The same problem with a real message appears in the status.
    app.patch(json!({ "alerts": { "muted": false } })).unwrap();
    app.engine.say(channel(1), "hello");
    until("the sound problem", || app.status().last_error.is_some());
    app.stop();
}

#[test]
fn messages_can_be_flagged_exported_and_saved_as_audio() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.patch(json!({ "logging": { "save_audio_clips": true } }))
        .unwrap();
    app.engine
        .say_with_audio(channel(3), "cue ten", Some(vec![0.1_f32; 1600].into()));
    until("the message", || app.status().last_message_id == 1);
    let events = app.handle.subscribe();
    let message: Message = app.get(Request::FlagMessage(FlagMessage {
        id: 1,
        flagged: true,
    }));
    assert!(message.flagged && message.sender == "Channel 3");
    assert!(matches!(events.try_recv(), Ok(AppEvent::MessageUpdated(_))));
    let missing = Request::FlagMessage(FlagMessage {
        id: 99,
        flagged: true,
    });
    assert_eq!(app.ask(missing).unwrap_err().code, ErrorCode::NotFound);
    let clip = app
        .paths
        .clips
        .join(message.session_id.as_str())
        .join("1.wav");
    assert!(clip.is_file(), "{clip:?}");
    let export: ExportReply = app.get(Request::ExportSession(ExportSession {
        session_id: None,
        format: ExportFormat::Txt,
    }));
    assert_eq!(export.message_count, 1);
    assert!(
        std::fs::read_to_string(export.path)
            .unwrap()
            .contains("cue ten")
    );
    app.stop();
}

#[test]
fn a_stuck_controller_gives_an_error_and_not_a_hang() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.status();
    let blocked = app.capture.calls.lock().unwrap();
    let stop = app.handle.request(Request::StopCapture);
    let start = Instant::now();
    let mut waiting: Vec<_> = (0..100)
        .map(|_| app.handle.request(Request::GetStatus))
        .collect();
    assert!(start.elapsed() < Duration::from_secs(1));
    let refused = waiting.pop().unwrap().wait_blocking().unwrap_err();
    assert_eq!(refused.code, ErrorCode::Busy);
    drop(blocked);
    stop.wait_blocking().unwrap();
    let answered = waiting.into_iter().map(|r| r.wait_blocking());
    let answered = answered.filter(Result::is_ok).count();
    // 64 wait. One of them is the stop itself when the controller has not taken it yet.
    assert!((63..=64).contains(&answered), "{answered}");
    app.stop();
}

#[test]
fn a_slow_subscriber_does_not_stop_the_others() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    let slow = app.handle.subscribe();
    for i in 0..600 {
        app.engine.say(channel(1), &format!("message {i}"));
    }
    until("all messages are stored", || {
        app.status().last_message_id == 600
    });
    let seen = drain(&slow);
    app.engine.say(channel(1), "one more");
    until("one more", || app.status().last_message_id == 601);
    assert!(seen.len() < 600 * 5);
    let lagged = |e: &AppEvent| matches!(e, AppEvent::Lagged { missed } if *missed > 0);
    assert!(drain(&slow).iter().any(lagged));
    app.stop();
}

#[test]
fn the_ui_can_wait_for_messages_too() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    let query = |timeout_s| {
        Request::WaitForMessages(WaitQuery {
            since_id: Some(0),
            keywords_only: true,
            timeout_s: Some(timeout_s),
            ..Default::default()
        })
    };
    let nothing: WaitReply = app.get(query(0));
    assert!(nothing.timed_out && nothing.messages.is_empty());
    let pending = app.handle.request(query(20));
    app.engine.say(channel(1), "standby");
    app.engine.say(channel(2), "FOH, copy?");
    let reply = WaitReply::try_from(pending.wait_blocking().unwrap()).unwrap();
    assert_eq!(reply.messages.len(), 1);
    assert_eq!(reply.messages[0].sender, "Director");
    assert_eq!(reply.next_since_id, 2);
    app.stop();
}

#[test]
fn messages_return_to_the_real_folder_when_it_works_again() {
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join("sessions");
    std::fs::write(&sessions, "not a folder").unwrap();
    let app = App::controller(home.path());
    let problem = app.status().problems.remove(0);
    assert_eq!(problem.kind, ProblemKind::Log);
    assert!(problem.error.message.contains("sessions"), "{problem:?}");
    assert!(problem.error.hint.unwrap().contains("only in memory"));
    app.engine.say(channel(1), "still here");
    until("the message", || speech(&app).len() == 1);
    assert_eq!(kinds(&app), [ProblemKind::Log], "the problem stays");

    let events = app.handle.subscribe();
    std::fs::remove_file(&sessions).unwrap();
    let waited = until("the folder is used", || kinds(&app).is_empty());
    assert!(waited < Duration::from_secs(7), "{waited:?}");
    let last = all_messages(&app).pop().unwrap();
    assert_eq!(last.marker, Some(SystemMarker::LogRestored));
    assert!(last.duration_ms > 0);
    let changed = |e: &AppEvent| matches!(e, AppEvent::ProblemsChanged(p) if p.is_empty());
    assert!(drain(&events).iter().any(changed));
    let file = sessions.join(format!("{}.jsonl", app.status().session.id));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("still here") && text.contains("log_restored"));

    // The folder disappears while the file is open.
    std::fs::remove_dir_all(&sessions).unwrap();
    app.engine.say(channel(1), "after that");
    let restored = || {
        let all = all_messages(&app);
        let markers = all
            .iter()
            .filter(|m| m.marker == Some(SystemMarker::LogRestored));
        markers.count() == 2
    };
    until("the second marker", restored);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("still here") && text.contains("after that"));
    app.stop();
}

/// The messages are safe in the session file, so there is one problem and never a marker.
#[test]
fn a_text_file_that_cannot_be_written_is_one_problem_without_markers() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "[logging]\nformats = [\"jsonl\", \"txt\"]\n[[channels]]\nindex = 1\nname = \"SM\"\n",
    )
    .unwrap();
    let app = App::controller(home.path());
    app.engine.say(channel(1), "one");
    until("the message", || speech(&app).len() == 1);
    assert!(kinds(&app).is_empty(), "{:?}", app.status().problems);

    let session = app.status().session.id;
    let file = home.path().join(format!("sessions/{session}.txt"));
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    app.engine.say(channel(1), "two");
    until("the problem", || kinds(&app) == [ProblemKind::TextFiles]);
    // Longer than one round of trying again.
    std::thread::sleep(Duration::from_secs(6));
    app.engine.say(channel(1), "three");
    until("the message", || speech(&app).len() == 3);
    assert_eq!(kinds(&app), [ProblemKind::TextFiles]);

    std::fs::remove_dir(&file).unwrap();
    until("the file is written again", || kinds(&app).is_empty());
    let text = std::fs::read_to_string(&file).unwrap();
    for word in ["one", "two", "three"] {
        assert!(text.contains(word), "{word} is missing: {text}");
    }
    let restored = |m: &Message| m.marker == Some(SystemMarker::LogRestored);
    assert!(!all_messages(&app).iter().any(restored));
    app.stop();
}

/// The text files are written anew after a crash. What stands in the way is told at once.
#[test]
fn a_text_file_that_cannot_be_written_after_a_crash_is_a_problem_at_the_start() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.engine.say(channel(1), "one");
    until("the message", || speech(&app).len() == 1);
    let session = app.status().session.id;
    let file = home.path().join(format!("sessions/{session}.txt"));
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    // Without its last record the session looks as after a crash.
    let log = home.path().join(format!("sessions/{session}.jsonl"));
    let crashed = std::fs::read(&log).unwrap();
    app.stop();
    std::fs::write(&log, crashed).unwrap();

    let app = App::controller(home.path());
    assert_eq!(kinds(&app), [ProblemKind::TextFiles]);
    std::fs::remove_dir(&file).unwrap();
    until("the file is written again", || kinds(&app).is_empty());
    assert!(std::fs::read_to_string(&file).unwrap().contains("one"));
    app.stop();
}

#[test]
fn an_agent_with_the_id_of_another_log_is_told_at_once() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.engine.say(channel(1), "one");
    until("the message", || speech(&app).len() == 1);
    let start = Instant::now();
    let reply: WaitReply = app.get(Request::WaitForMessages(WaitQuery {
        since_id: Some(5000),
        timeout_s: Some(20),
        ..Default::default()
    }));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(reply.ids_restarted && !reply.timed_out);
    assert_eq!(reply.next_since_id, 1);
    app.stop();
}

/// A file with more messages than fit into memory.
#[test]
fn old_messages_are_read_on_another_thread() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    for i in 0..2300 {
        app.engine.say(channel(1), &format!("message {i}"));
    }
    until("all messages", || app.status().last_message_id == 2300);
    let page = |since_id| -> TranscriptReply {
        app.get(Request::GetTranscript(TranscriptQuery {
            since_id: Some(since_id),
            limit: Some(3),
            ..Default::default()
        }))
    };
    let ids = |reply: &TranscriptReply| reply.messages.iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(ids(&page(0)), [1, 2, 3]);
    assert_eq!(ids(&page(2200)), [2201, 2202, 2203]);
    app.stop();
}

#[test]
fn shutdown_ends_everything_and_later_requests_fail() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.engine.take_calls();
    app.engine.say(channel(1), "last words");
    let handle = app.handle.clone();
    let (engine, sessions) = (app.engine.clone(), app.paths.sessions.clone());
    let session = app.status().session.id;
    app.stop();
    assert_eq!(engine.take_calls(), ["stop", "shutdown"]);
    let text = std::fs::read_to_string(sessions.join(format!("{session}.jsonl"))).unwrap();
    assert!(text.contains("last words") && text.contains("capture_stopped"));
    assert!(text.trim_end().lines().last().unwrap().contains("end"));
    let error = handle
        .request(Request::GetStatus)
        .wait_blocking()
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::AppNotRunning);
}

#[test]
fn a_config_reply_names_the_file() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    let reply: ConfigReply = app.get(Request::GetConfig);
    assert_eq!(reply.path, app.paths.config_file());
    assert_eq!(reply.config["mcp"]["port"], 47823);
    let devices: DeviceList = app.get(Request::ListAudioDevices);
    assert_eq!(devices.inputs[0].id, DANTE);
    let _: Arc<_> = app.handle.meters();
    app.stop();
}

#[test]
fn every_loss_gives_one_marker_with_its_cause_and_length() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    let missed = SystemMarker::AudioMissed;
    let at = chrono::Utc::now() - chrono::Duration::seconds(90);
    let mut expected = Vec::new();
    for (cause, lost_ms) in [
        (LossCause::Overrun, 100),
        (LossCause::EngineBusy, 200),
        (LossCause::Paused, 60_000),
        (LossCause::Reopened, 700),
    ] {
        app.capture
            .send(CaptureEvent::AudioLost { cause, lost_ms, at });
        expected.push((missed, cause, lost_ms, None));
    }
    // More of the same waits for the marker of the next ten seconds, or for the end.
    for lost_ms in [30, 5] {
        let cause = LossCause::Overrun;
        app.capture
            .send(CaptureEvent::AudioLost { cause, lost_ms, at });
    }
    for (reason, cause) in [
        (DropReason::QueueFull, LossCause::QueueFull),
        (DropReason::TooLate, LossCause::TooLate),
        (DropReason::NoModel, LossCause::NoModel),
        (DropReason::EngineError, LossCause::EngineError),
        (DropReason::Shutdown, LossCause::Shutdown),
    ] {
        assert_eq!(reason.loss_cause(), Some(cause));
        app.engine.drop_speech(channel(2), reason);
        let marker = match cause {
            LossCause::EngineError => SystemMarker::TranscriptionFailed,
            _ => missed,
        };
        expected.push((marker, cause, 900, Some(2)));
    }
    for reason in [
        DropReason::NotSpeech,
        DropReason::Filtered,
        DropReason::Cancelled,
    ] {
        assert_eq!(reason.loss_cause(), None);
        app.engine.drop_speech(channel(2), reason);
    }
    until("the markers", || losses(&app).len() == expected.len());
    assert_eq!(losses(&app), expected);
    app.ask(Request::StopCapture).unwrap();
    app.status();
    expected.push((missed, LossCause::Overrun, 35, None));
    assert_eq!(losses(&app), expected);
    let overrun = all_messages(&app)
        .into_iter()
        .find(|m| m.loss == Some(LossCause::Overrun));
    assert_eq!(
        overrun.unwrap().time.timestamp_millis(),
        at.timestamp_millis()
    );
    app.stop();
}

#[test]
fn closing_the_app_says_what_was_not_transcribed() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    *app.engine.waiting.lock().unwrap() =
        vec![(channel(1), 1000), (channel(2), 400), (channel(1), 2000)];
    let session = app.status().session.id;
    let file = app.paths.sessions.join(format!("{session}.jsonl"));
    app.stop();
    let text = std::fs::read_to_string(file).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let [.., first, second, stopped, end] = lines.as_slice() else {
        panic!("{text}");
    };
    for (line, index, length) in [(first, 1, 3000), (second, 2, 400)] {
        assert_eq!(line["loss"], "shutdown", "{text}");
        assert_eq!(line["channel"], index);
        assert_eq!(line["duration_ms"], length);
    }
    assert!(first["text"].as_str().unwrap().contains("2 utterances"));
    assert_eq!(stopped["marker"], "capture_stopped");
    assert!(end.to_string().contains("end"));
}

#[test]
fn slow_transcription_is_a_problem_until_it_catches_up() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    let events = app.handle.subscribe();
    let queue = |depth, oldest_wait_ms| QueueStatus {
        depth,
        oldest_wait_ms,
        dropped: 0,
    };
    let set = |status| *app.engine.queue.lock().unwrap() = status;
    set(queue(3, 5000));
    let behind = || kinds(&app) == [ProblemKind::TranscriptionBehind];
    let waited = until("the delay is reported", behind);
    assert!((1500..4000).contains(&waited.as_millis()), "{waited:?}");
    for wait in [6100, 7200, 8300] {
        set(queue(3, wait));
        std::thread::sleep(Duration::from_millis(600));
    }
    set(queue(0, 0));
    until("the problem goes away", || kinds(&app).is_empty());
    let events = drain(&events);
    let errors = events.iter().filter(|e| matches!(e, AppEvent::Error(_)));
    assert_eq!(errors.count(), 1, "the text does not change every second");
    let shown = |status| {
        let is = |e: &AppEvent| matches!(e, AppEvent::QueueChanged(q) if *q == status);
        events.iter().any(is)
    };
    assert!(shown(queue(3, 5000)) && shown(queue(0, 0)));
    app.stop();
}

#[test]
fn problems_appear_and_go_away_with_their_cause() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.status();
    let events = app.handle.subscribe();
    let shown = |kind: ProblemKind| {
        until("the problem", || kinds(&app) == [kind]);
        let is = |p: &Vec<Problem>| p.len() == 1 && p[0].kind == kind;
        let event = |e: &AppEvent| matches!(e, AppEvent::ProblemsChanged(p) if is(p));
        assert!(drain(&events).iter().any(event), "{kind:?}");
    };
    let gone = || {
        until("no problem", || kinds(&app).is_empty());
        let event = |e: &AppEvent| matches!(e, AppEvent::ProblemsChanged(p) if p.is_empty());
        assert!(drain(&events).iter().any(event));
    };
    let restart = || {
        app.ask(Request::StopCapture).unwrap();
        app.ask(Request::StartCapture).unwrap();
    };

    let device_name = "Dante".to_owned();
    app.capture.send(CaptureEvent::DeviceLost {
        device_name,
        failure: DeviceFailure::NotConnected,
        reason: "Dante is not available".into(),
    });
    shown(ProblemKind::InputDevice);
    restart();
    gone();
    app.capture.get_stuck();
    shown(ProblemKind::AudioDriver);
    restart();
    gone();
    let ready = |error: Option<&str>| {
        app.engine.send(EngineEvent::Model {
            id: DEFAULT_MODEL_ID.into(),
            state: ModelState::Ready,
            error: error.map(Into::into),
        });
    };
    ready(Some("the graphics processor failed"));
    shown(ProblemKind::ModelOnProcessor);
    ready(None);
    gone();
    // The processor alone is normal here.
    assert_ne!(app.status().model.backend, Some(ModelBackend::Processor));
    app.stop();
}

#[test]
fn a_device_that_is_not_connected_cannot_silence_a_running_show() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    assert_eq!(
        app.handle.config().input.device_name.as_deref(),
        Some("Dante Virtual Soundcard")
    );
    // Stopped: a warning, and the choice counts.
    let reply = UpdateReply::try_from(set_device(&app, "Dante VSC", false).unwrap()).unwrap();
    assert!(reply.applied);
    let warned = |r: &UpdateReply| r.warnings.iter().any(|w| w.contains("Dante VSC"));
    assert!(warned(&reply), "{:?}", reply.warnings);
    set_device(&app, DANTE, false).unwrap();

    app.ask(Request::StartCapture).unwrap();
    app.capture.take_calls();
    let error = set_device(&app, "Dante VSC", false).unwrap_err();
    assert_eq!(error.code, ErrorCode::DeviceNotFound);
    assert!(error.hint.unwrap().contains("force"));
    let patch = json!({ "input": { "device": "Dante VSC" } });
    let error = app.patch(patch).unwrap_err();
    assert_eq!(error.code, ErrorCode::DeviceNotFound);
    assert!(error.hint.unwrap().contains("set_input"));
    assert!(app.capture.take_calls().is_empty());
    assert_eq!(app.status().capture.state, CaptureState::Running);

    let patch = json!({ "alerts": { "sound": { "device": "Dante VSC" } } });
    let reply = UpdateReply::try_from(app.patch(patch).unwrap()).unwrap();
    assert!(reply.applied && warned(&reply), "{:?}", reply.warnings);

    set_device(&app, "Dante VSC", true).unwrap();
    assert_eq!(app.capture.take_calls(), ["start Dante VSC"]);
    assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
    app.stop();
}

#[test]
fn a_new_device_and_a_start_keep_their_order() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.capture.take_calls();
    let change = app.handle.request(Request::SetInput(SetInput {
        device: Some("coreaudio:BuiltInMic".into()),
        ..Default::default()
    }));
    let start = app.handle.request(Request::StartCapture);
    change.wait_blocking().unwrap();
    start.wait_blocking().unwrap();
    assert_eq!(app.capture.take_calls(), ["start coreaudio:BuiltInMic"]);
    app.stop();
}

#[test]
fn a_removed_device_does_not_end_the_wish_to_listen() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.capture.take_calls();
    app.patch(json!({ "input": { "device": null } })).unwrap();
    assert_eq!(app.capture.take_calls(), ["stop"]);
    let status = app.status();
    assert_eq!(status.capture.state, CaptureState::Stopped);
    // Somebody took the device away, and nothing says so but this.
    let reason = status.capture.reason.unwrap();
    assert!(reason.contains("no input device"), "{reason}");
    assert_eq!(kinds(&app), [ProblemKind::NoInputDevice]);
    std::thread::sleep(Duration::from_millis(1300));
    assert!(app.capture.take_calls().is_empty(), "nothing to start");
    app.set_up();
    assert!(kinds(&app).is_empty());
    assert_eq!(app.capture.take_calls(), [format!("start {DANTE}")]);
    assert_eq!(app.status().capture.state, CaptureState::Running);

    app.ask(Request::StopCapture).unwrap();
    app.patch(json!({ "input": { "device": null } })).unwrap();
    app.capture.take_calls();
    assert!(kinds(&app).is_empty(), "nobody wants to hear anything");
    assert_eq!(app.status().capture.reason, None);
    app.set_up();
    assert!(app.capture.take_calls().is_empty(), "the user stopped it");
    app.stop();
}

#[test]
fn a_device_with_a_new_id_is_remembered_without_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(home.path());
    paths.create().unwrap();
    let text = "[input]\ndevice = \"coreaudio:old\"\ndevice_name = \"Dante Virtual Soundcard\"\n";
    std::fs::write(paths.config_file(), text).unwrap();
    let app = App::controller(home.path());
    app.ask(Request::StartCapture).unwrap();
    let known = || app.handle.config().input.device.as_deref() == Some(DANTE);
    until("the new id is saved", known);
    app.status();
    assert_eq!(app.capture.take_calls(), ["start coreaudio:old"]);
    let text = std::fs::read_to_string(paths.config_file()).unwrap();
    assert!(text.contains(DANTE), "{text}");
    app.stop();
}

fn boxes(ids: &[&'static str]) -> Arc<StageBoxes> {
    let boxes = Arc::new(StageBoxes::default());
    boxes.plug(ids);
    boxes
}

/// The id in `config.toml`, and whether only this id counts.
fn saved_input(app: &App) -> (String, bool) {
    // The last events are done.
    app.status();
    let text = std::fs::read_to_string(app.paths.config_file()).unwrap();
    let saved = opencomm_core::config::parse_toml(&text).unwrap().input;
    assert_eq!(saved, app.handle.config().input);
    assert_eq!(saved.device_name.as_deref(), Some(STAGE_BOX));
    (saved.device.unwrap(), saved.device_name_shared)
}

#[test]
fn the_other_input_with_the_same_name_is_never_opened_by_itself() {
    // The capture sees the second one, or only a list for the window or an agent does.
    for seen_by_list in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let plugged = boxes(&["box-1"]);
        let app = App::with_boxes(home.path(), &plugged);
        set_device(&app, "box-1", false).unwrap();
        app.ask(Request::StartCapture).unwrap();
        assert_eq!(saved_input(&app), ("box-1".into(), false));
        app.capture.take_calls();

        plugged.plug(&["box-1", "box-2"]);
        if seen_by_list {
            let _: DeviceList = app.get(Request::ListAudioDevices);
        } else {
            app.capture.look();
        }
        assert_eq!(saved_input(&app), ("box-1".into(), true));
        assert_eq!(app.capture.take_calls(), ["start box-1 by its id only"]);

        plugged.plug(&["box-2"]);
        app.capture.look();
        let is_waiting = |app: &App| {
            assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
            assert_eq!(saved_input(app), ("box-1".into(), true));
        };
        is_waiting(&app);
        app.ask(Request::StopCapture).unwrap();
        app.ask(Request::StartCapture).unwrap();
        is_waiting(&app);
        app.stop();

        let app = App::with_boxes(home.path(), &plugged);
        app.ask(Request::StartCapture).unwrap();
        is_waiting(&app);
        // The same id again, as in the middle of another change, is not a choice of the other one.
        set_device(&app, "box-1", false).unwrap();
        is_waiting(&app);
        let same = json!({ "input": { "device": "box-1", "device_name": STAGE_BOX } });
        let reply = UpdateReply::try_from(app.patch(same).unwrap()).unwrap();
        let warned = reply.warnings.iter().any(|w| w.contains(STAGE_BOX));
        assert!(warned, "{:?}", reply.warnings);
        is_waiting(&app);

        set_device(&app, "box-2", false).unwrap();
        assert_eq!(app.status().capture.state, CaptureState::Running);
        assert_eq!(saved_input(&app), ("box-2".into(), true));
        app.stop();

        // The next day the first one is back, and the chosen one is not.
        plugged.plug(&["box-1"]);
        let app = App::with_boxes(home.path(), &plugged);
        app.ask(Request::StartCapture).unwrap();
        let is_waiting = |app: &App| {
            assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
            assert_eq!(saved_input(app), ("box-2".into(), true));
        };
        is_waiting(&app);
        // The name does not say which one, and the answer says so.
        let by_name = json!({ "input": { "device": STAGE_BOX } });
        app.patch(by_name.clone()).unwrap_err();
        is_waiting(&app);
        app.ask(Request::StopCapture).unwrap();
        let reply = UpdateReply::try_from(app.patch(by_name).unwrap()).unwrap();
        let warned = reply.warnings.iter().any(|w| w.contains("were named"));
        assert!(warned, "{:?}", reply.warnings);
        app.ask(Request::StartCapture).unwrap();
        assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
        app.stop();
    }
}

#[test]
fn an_input_that_is_chosen_while_two_have_its_name_is_found_by_its_id_only() {
    let home = tempfile::tempdir().unwrap();
    let plugged = boxes(&["box-1", "box-2"]);
    let app = App::with_boxes(home.path(), &plugged);
    for id in ["box-1", "box-1", "box-2"] {
        set_device(&app, id, false).unwrap();
        assert_eq!(saved_input(&app), (id.into(), true));
    }
    // The other one is gone, and the user chooses this one again. Two still have this name.
    plugged.plug(&["box-2"]);
    set_device(&app, "box-2", false).unwrap();
    assert_eq!(saved_input(&app), ("box-2".into(), true));
    // Perhaps the same input in another port. The user must say so.
    plugged.plug(&["box-3"]);
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(saved_input(&app), ("box-2".into(), true));
    assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
    set_device(&app, "box-3", false).unwrap();
    assert_eq!(saved_input(&app), ("box-3".into(), true));
    assert_eq!(app.status().capture.state, CaptureState::Running);

    // A late report about it does not mark the next choice, which has another name.
    let mut late = app.status().capture;
    late.device_name_shared = true;
    app.patch(json!({ "input": { "device": "desk", "device_name": "Desk" } }))
        .unwrap_err();
    app.ask(Request::StopCapture).unwrap();
    app.patch(json!({ "input": { "device": "desk", "device_name": "Desk" } }))
        .unwrap();
    app.capture.send(CaptureEvent::State(late));
    app.status();
    assert!(!app.handle.config().input.device_name_shared);
    app.stop();
}

/// The app saw two inputs with one name, and only `box-2` is left.
fn marked_box(home: &std::path::Path) -> (Arc<StageBoxes>, App) {
    let plugged = boxes(&["box-1", "box-2"]);
    let app = App::with_boxes(home, &plugged);
    set_device(&app, "box-1", false).unwrap();
    assert_eq!(saved_input(&app), ("box-1".into(), true));
    plugged.plug(&["box-2"]);
    (plugged, app)
}

fn waits_for_box_2(plugged: &StageBoxes, app: &App) {
    plugged.plug(&["box-1"]);
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
    assert_eq!(saved_input(app), ("box-2".into(), true));
}

#[test]
fn a_name_that_comes_with_the_id_of_a_connected_input_is_not_used() {
    for (first, input) in [
        (
            None,
            json!({ "device": "box-2", "device_name": "Box right" }),
        ),
        (
            None,
            json!({ "device": "box-2", "device_name": "stage box" }),
        ),
        (
            None,
            json!({ "device": "box-2", "device_name": "Desk", "device_name_shared": false }),
        ),
        (
            Some(json!({ "device_name": "Desk" })),
            json!({ "device": "box-2" }),
        ),
        (
            Some(json!({ "device": "box-1", "device_name": "Desk" })),
            json!({ "device": "box-2" }),
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let (plugged, app) = marked_box(home.path());
        if let Some(first) = first {
            app.patch(json!({ "input": first })).unwrap();
            assert_eq!(saved_input(&app), ("box-1".into(), true));
        }
        let sent = input.get("device_name").cloned();
        let reply = UpdateReply::try_from(app.patch(json!({ "input": input })).unwrap()).unwrap();
        let warned = |name: &str| reply.warnings.iter().any(|w| w.contains(name));
        if let Some(name) = sent {
            assert!(warned(&name.to_string()) && warned(STAGE_BOX), "{reply:?}");
        } else {
            assert!(!warned("device_name"), "{reply:?}");
        }
        assert_eq!(saved_input(&app), ("box-2".into(), true));
        waits_for_box_2(&plugged, &app);
        app.stop();
    }
    // Also without a mark, and for the input that is configured already.
    let home = tempfile::tempdir().unwrap();
    let app = App::with_boxes(home.path(), &boxes(&["box-1", "desk"]));
    set_device(&app, "box-1", false).unwrap();
    let wrong = SetInput {
        device: Some("box-1".into()),
        device_name: Some("desk".into()),
        ..Default::default()
    };
    let reply = UpdateReply::try_from(app.ask(Request::SetInput(wrong)).unwrap()).unwrap();
    let warned = reply.warnings.iter().any(|w| w.contains("\"desk\""));
    assert!(!reply.applied && warned, "{reply:?}");
    assert_eq!(saved_input(&app), ("box-1".into(), false));
    app.stop();
}

#[test]
fn the_name_of_a_request_counts_while_the_input_is_not_in_the_list() {
    let choose = |app: &App, name: &str| {
        let input = json!({ "device": "box-2", "device_name": name });
        let reply = UpdateReply::try_from(app.patch(json!({ "input": input })).unwrap()).unwrap();
        let warned = reply.warnings.iter().any(|w| w.contains("not available"));
        assert!(warned, "{name}: {reply:?}");
    };
    for name in [STAGE_BOX, " stage BOX", "stage box"] {
        let home = tempfile::tempdir().unwrap();
        let (plugged, app) = marked_box(home.path());
        // Another input that is called almost like this one does not take its place.
        plugged.plug(&["stage box"]);
        choose(&app, name);
        assert_eq!(saved_input(&app), ("box-2".into(), true));
        waits_for_box_2(&plugged, &app);
        app.stop();
    }
    let home = tempfile::tempdir().unwrap();
    let (plugged, app) = marked_box(home.path());
    plugged.plug(&[]);
    choose(&app, "Desk");
    let input = app.handle.config().input.clone();
    assert_eq!(input.device_name.as_deref(), Some("Desk"));
    assert!(!input.device_name_shared);
    // It has the name after all.
    plugged.plug(&["box-2"]);
    let _: DeviceList = app.get(Request::ListAudioDevices);
    assert_eq!(saved_input(&app), ("box-2".into(), true));
    waits_for_box_2(&plugged, &app);
    app.stop();
}

/// Its real name differs in letter case only, so it is not one of the two.
#[test]
fn an_input_with_a_similar_name_in_the_list_ends_the_mark() {
    let home = tempfile::tempdir().unwrap();
    let (plugged, app) = marked_box(home.path());
    plugged.plug(&["box-2", "stage box"]);
    set_device(&app, "stage box", false).unwrap();
    let input = app.handle.config().input.clone();
    assert_eq!(input.device_name.as_deref(), Some("stage box"));
    assert!(!input.device_name_shared);
    app.stop();
}

/// The app looks for the real name by itself, before it can be closed without knowing it.
#[test]
fn a_wrong_name_in_an_edit_by_hand_does_not_take_the_mark_away() {
    let home = tempfile::tempdir().unwrap();
    let (plugged, app) = marked_box(home.path());
    let text = "[input]\ndevice = \"box-2\"\ndevice_name = \"Box right\"\n";
    std::fs::write(app.paths.config_file(), text).unwrap();
    app.ask(Request::ReloadConfig).unwrap();
    until("the mark is back", || {
        app.handle.config().input.device_name_shared
    });
    assert_eq!(saved_input(&app), ("box-2".into(), true));
    waits_for_box_2(&plugged, &app);
    app.stop();
}

/// Only the capture sees the two inputs, and it does not run then, because the saved id is gone.
#[test]
fn a_shared_name_is_saved_while_the_device_is_missing() {
    let home = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(home.path());
    paths.create().unwrap();
    let text = format!("[input]\ndevice = \"box-0\"\ndevice_name = \"{STAGE_BOX}\"\n");
    std::fs::write(paths.config_file(), text).unwrap();
    let plugged = boxes(&["box-1", "box-2"]);
    let app = App::with_boxes(home.path(), &plugged);
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
    assert_eq!(saved_input(&app), ("box-0".into(), true));

    // One of them is pulled out. The other one can be the wrong one, also for the next start.
    plugged.plug(&["box-1"]);
    app.ask(Request::StopCapture).unwrap();
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(app.status().capture.state, CaptureState::Reconnecting);
    assert_eq!(saved_input(&app), ("box-0".into(), true));
    app.stop();
}

/// While nothing is open, the configuration says whether two inputs have the name of the device.
#[test]
fn the_status_takes_the_shared_name_from_the_configuration_while_stopped() {
    let home = tempfile::tempdir().unwrap();
    let plugged = boxes(&["box-1", "box-2"]);
    let app = App::with_boxes(home.path(), &plugged);
    let shown = |app: &App| {
        let capture = app.status().capture;
        assert_eq!(capture.state, CaptureState::Stopped);
        (capture.device.unwrap(), capture.device_name_shared)
    };
    // Before the first start.
    set_device(&app, "box-1", false).unwrap();
    assert_eq!(shown(&app), ("box-1".into(), true));
    app.ask(Request::StartCapture).unwrap();
    assert!(app.status().capture.device_name_shared);
    app.ask(Request::StopCapture).unwrap();
    // The real capture goes on naming the device that it had.
    app.capture.keep_name("box-1", STAGE_BOX, true);
    assert_eq!(shown(&app), ("box-1".into(), true));
    set_device(&app, "box-2", false).unwrap();
    assert_eq!(shown(&app), ("box-2".into(), true));
    let desk = json!({ "input": { "device": "desk", "device_name": "Desk" } });
    app.patch(desk).unwrap();
    assert_eq!(shown(&app), ("desk".into(), false));
    app.patch(json!({ "input": { "device": null } })).unwrap();
    assert!(!app.status().capture.device_name_shared);
    app.stop();
}

#[test]
fn the_status_names_the_chosen_device_while_none_is_open() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    let shown = |app: &App| {
        let capture = app.status().capture;
        (capture.device, capture.device_name)
    };
    assert_eq!(shown(&app), (None, None));
    app.set_up();
    let dante = (
        Some(DANTE.to_owned()),
        Some("Dante Virtual Soundcard".to_owned()),
    );
    assert_eq!(app.status().capture.state, CaptureState::Stopped);
    assert_eq!(shown(&app), dante);
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(shown(&app), dante);
    app.ask(Request::StopCapture).unwrap();
    assert_eq!(shown(&app), dante);

    // The real capture goes on naming the device that it had. The window hears of the new choice.
    app.capture
        .keep_name(DANTE, "Dante Virtual Soundcard", false);
    let events = app.handle.subscribe();
    set_device(&app, "coreaudio:gone", false).unwrap();
    let told = drain(&events).into_iter().any(|event| match event {
        AppEvent::CaptureChanged(capture) => capture.device.as_deref() == Some("coreaudio:gone"),
        _ => false,
    });
    assert!(told);
    assert_eq!(shown(&app), (Some("coreaudio:gone".into()), None));
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(shown(&app).0.as_deref(), Some("coreaudio:gone"));
    app.ask(Request::StopCapture).unwrap();
    app.patch(json!({ "input": { "device": null } })).unwrap();
    assert_eq!(shown(&app), (None, None));
    app.stop();
}

#[test]
fn the_notification_question_comes_at_the_first_start_and_never_at_a_message() {
    let home = tempfile::tempdir().unwrap();
    let platform = FakePlatform {
        microphone: Mutex::new(PermissionState::NotDetermined),
        notifications: Mutex::new(PermissionState::NotDetermined),
        ..FakePlatform::default()
    };
    let app = App::controller_with(home.path(), platform, &[DEFAULT_MODEL_ID]);
    app.set_up();
    app.engine.say(channel(1), "FOH, copy?");
    until("the message", || speech(&app).len() == 1);
    let test = Request::TestAlert(TestAlert { keyword: false });
    let ack: Ack = app.get(test.clone());
    assert!(ack.message.contains("has not asked"), "{}", ack.message);
    let questions = |app: &App| {
        let mut calls = app.platform.take_calls();
        calls.retain(|c| matches!(c, Call::AskMicrophone | Call::AskNotifications));
        calls
    };
    assert_eq!(questions(&app), []);
    for _ in 0..2 {
        app.ask(Request::StartCapture).unwrap();
        app.ask(Request::StopCapture).unwrap();
        app.status();
    }
    app.ask(Request::StartCapture).unwrap();
    until("both questions", || {
        app.status().permissions.notifications == PermissionState::Granted
    });
    assert_eq!(
        questions(&app),
        [Call::AskMicrophone, Call::AskNotifications]
    );
    *app.platform.notifications.lock().unwrap() = PermissionState::Denied;
    let ack: Ack = app.get(test);
    assert!(ack.message.contains("not allowed"), "{}", ack.message);
    app.stop();
}

#[test]
fn the_dock_stops_bouncing_when_the_messages_are_seen() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    let cancelled = || app.platform.take_calls().contains(&Call::CancelAttention);
    app.engine.say(channel(1), "FOH?");
    until("the message", || speech(&app).len() == 1);
    assert!(!cancelled());
    app.ask(Request::ClearUnread).unwrap();
    assert!(cancelled());
    app.ask(Request::SetAlertsMuted(SetAlertsMuted { muted: true }))
        .unwrap();
    assert!(cancelled());
    app.stop();
}

#[test]
fn a_change_that_nobody_waits_for_any_more_is_not_made() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.status();
    let blocked = app.capture.calls.lock().unwrap();
    let start = app.handle.request(Request::StartCapture);
    let mute = app
        .handle
        .request(Request::SetAlertsMuted(SetAlertsMuted { muted: true }));
    std::thread::sleep(Duration::from_secs(11));
    drop(blocked);
    start.wait_blocking().unwrap();
    let error = mute.wait_blocking().unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    assert!(error.message.contains("nothing was changed"));
    assert!(!app.handle.config().alerts.muted);
    app.stop();
}

/// The shared part of the core crate reaches the clients of the controller.
#[test]
fn a_session_a_wrong_name_and_a_limit_are_answered() {
    let home = tempfile::tempdir().unwrap();
    let app = App::full(home.path()).unwrap();
    app.set_up();
    for i in 0..3 {
        app.engine.say(channel(1), &format!("line {i}"));
    }
    until("the messages", || speech(&app).len() == 3);
    let query = |limit| Request::GetSessionMessages(SessionMessages { limit });
    let all: TranscriptReply = app.get(query(None));
    assert_eq!(all.messages, all_messages(&app));
    let last: TranscriptReply = app.get(query(Some(1)));
    assert_eq!(last.messages, all.messages[all.messages.len() - 1..]);

    let wrong = TranscriptQuery {
        channels: vec![ChannelSelector::Name("Lihgt".into())],
        ..Default::default()
    };
    let reply: TranscriptReply = app.get(Request::GetTranscript(wrong.clone()));
    assert!(reply.messages.is_empty() && reply.warnings.len() == 1);
    let wait = WaitQuery {
        channels: wrong.channels,
        timeout_s: Some(0),
        ..Default::default()
    };
    let reply: WaitReply = app.get(Request::WaitForMessages(wait));
    assert_eq!(reply.warnings.len(), 1);

    // A file from before the limits.
    let events = app.handle.subscribe();
    let file = home.path().join("config.toml");
    let long = "x".repeat(61);
    let text = std::fs::read_to_string(&file).unwrap();
    let text = text.replace("    \"sonido\",", &format!("    \"{long}\","));
    assert!(text.contains(&long), "{text}");
    std::fs::write(&file, text).unwrap();
    until("the file is read again", || {
        !app.status().config_unused.is_empty()
    });
    let told = drain(&events).into_iter().any(
        |e| matches!(e, AppEvent::ConfigFileState { unused, only_defaults: false } if unused.len() == 1),
    );
    assert!(told);
    let reply: ConfigReply = app.get(Request::GetConfig);
    assert_eq!((reply.unused.len(), reply.only_defaults), (1, false));
    app.stop();
}
