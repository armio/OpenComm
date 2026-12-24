//! The controller with invented audio, engine, models and operating system.

mod support;

use opencomm_core::{
    DEFAULT_MODEL_ID,
    api::{
        Ack, ConfigReply, DeviceList, ErrorCode, ExportFormat, ExportReply, ExportSession,
        FlagMessage, ModelInfo, ModelRef, NewSession, PermissionKind, Request, RequestPermission,
        SetAlertsMuted, TestAlert, TranscriptQuery, TranscriptReply, UpdateReply, WaitQuery,
        WaitReply,
    },
    backend::AppBackend,
    events::{AlertLevel, AppEvent, CaptureEvent, DropReason, EngineEvent},
    model::{Language, Message, MessageKind, SessionMeta, SystemMarker},
    paths::AppPaths,
    status::{CaptureState, ModelState, PermissionState},
    traits::{AppWindow, KeepAwake, PlatformError},
};
use serde_json::json;
use std::{
    sync::{Arc, Mutex, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};
use support::{App, Call, DANTE, FakePlatform, HungDevices, channel, until};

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
    });
    app.capture.send(CaptureEvent::DeviceRecovered {
        device_name: "Dante".into(),
        missed_ms: 4200,
    });
    for lost_ms in [100, 200, 300] {
        app.capture.send(CaptureEvent::Overrun { lost_ms });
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
        // The first one at once, the others together ten seconds later.
        (SystemMarker::AudioMissed, 100),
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
    let text = "[input]\ndevice = \"coreaudio:gone\"\nauto_start = true\n";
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
    app.ask(Request::StartCapture).unwrap();
    until("capture runs", || {
        app.status().capture.state == CaptureState::Running
    });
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
fn unclear_speech_is_shown_but_never_a_keyword_alert() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.status();
    app.platform.take_calls();
    let events = app.handle.subscribe();
    app.engine
        .say_unclear(channel(1), "audio audio audio audio");
    until("the message", || speech(&app).len() == 1);
    let message = speech(&app).remove(0);
    assert!(message.unclear && message.keywords.is_empty());
    let alert = drain(&events).into_iter().find_map(|e| match e {
        AppEvent::Alert(alert) => Some(alert.level),
        _ => None,
    });
    assert_eq!(alert, Some(AlertLevel::Normal));
    let calls = app.platform.take_calls();
    assert!(calls.contains(&Call::Attention(AlertLevel::Normal)));
    assert!(!calls.contains(&Call::Raise(AppWindow::Main)));
    let subtitle = calls.iter().find_map(|c| match c {
        Call::Notify(n) => n.subtitle.as_deref(),
        _ => None,
    });
    assert_eq!(subtitle, Some("unclear"));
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
fn a_capture_that_gave_up_can_be_started_again() {
    let home = tempfile::tempdir().unwrap();
    let app = App::controller(home.path());
    app.set_up();
    app.ask(Request::StartCapture).unwrap();
    app.capture.give_up();
    assert_eq!(app.status().capture.state, CaptureState::Stopped);
    app.capture.take_calls();
    app.ask(Request::StartCapture).unwrap();
    assert_eq!(app.status().capture.state, CaptureState::Running);
    assert_eq!(app.capture.take_calls(), [format!("start {DANTE}")]);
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
fn the_app_works_without_a_usable_log_folder() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("sessions"), "not a folder").unwrap();
    let app = App::controller(home.path());
    assert_eq!(app.status().last_error.unwrap().code, ErrorCode::Io);
    app.engine.say(channel(1), "still here");
    until("the message", || speech(&app).len() == 1);
    assert!(app.status().last_error.is_some(), "the problem stays");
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
