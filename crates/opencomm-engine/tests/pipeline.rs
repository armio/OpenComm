//! The engine with a scripted model and a detector that is a pure function of the level.
use chrono::{DateTime, TimeDelta, Utc};
use opencomm_core::{
    config::{VadConfig, VadPreset},
    events::{DropReason, EngineEvent, TranscribedUtterance},
    frames::{
        AudioBlock, DEFAULT_FRAME_CAPACITY, Delivery, FrameMessage, FrameSender, FrameSink,
        StreamId, frame_channel,
    },
    levels::Meters,
    model::{ChannelIndex, UtteranceId},
    status::{ModelBackend, ModelState},
    traits::{
        EngineChannel, EngineControl, EngineSettings, ModelSpec, RejectReason, SegmentMargins,
        SpeechMargins, SttError, TranscribeOptions, Transcriber, TranscriberLoader, Transcript,
    },
};
use opencomm_engine::{Detectors, Engine, EngineParts, QUEUE_CAPACITY, run_to_end};
use opencomm_vad::FrameVad;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

const BLOCK: usize = 160;
const WAIT: Duration = Duration::from_secs(20);

fn ch(number: u16) -> ChannelIndex {
    ChannelIndex::new(number).unwrap()
}

/// Speech above -40 dBFS. A sample of exactly 0.77 makes it panic.
struct LevelVad;
impl FrameVad for LevelVad {
    fn frame_len(&self) -> usize {
        256
    }
    fn predict(&mut self, frame: &[f32]) -> f32 {
        assert!(!frame.contains(&0.77), "scripted detector failure");
        let power = frame.iter().map(|x| x * x).sum::<f32>() / frame.len() as f32;
        if power > 1e-4 { 0.95 } else { 0.02 }
    }
    fn reset(&mut self) {}
}

type Script = Arc<dyn Fn(&[f32], &TranscribeOptions) -> Result<Transcript, SttError> + Send + Sync>;

struct Mock {
    id: String,
    script: Script,
    backend: Option<ModelBackend>,
}
impl Transcriber for Mock {
    fn model_id(&self) -> &str {
        &self.id
    }
    fn margins(&self) -> SpeechMargins {
        if self.id == "wide" {
            SpeechMargins {
                pre_roll_ms: Some(600),
                post_roll_ms: Some(500),
            }
        } else {
            SpeechMargins::default()
        }
    }
    fn backend(&self) -> Option<ModelBackend> {
        self.backend
    }
    fn transcribe(&mut self, a: &[f32], o: &TranscribeOptions) -> Result<Transcript, SttError> {
        let mut transcript = (self.script)(a, o)?;
        if transcript.text == "ID" {
            transcript.text = self.id.clone();
        }
        Ok(transcript)
    }
}
struct Loader(Script);
impl TranscriberLoader for Loader {
    fn load(&self, spec: &ModelSpec) -> Result<Box<dyn Transcriber>, SttError> {
        match spec.id.as_str() {
            "broken" => Err(SttError::Load {
                path: spec.path.clone(),
                reason: "bad magic".into(),
            }),
            "panics" => panic!("scripted loader failure"),
            id => Ok(Box::new(Mock {
                id: id.into(),
                script: self.0.clone(),
                backend: None,
            })),
        }
    }
}

fn text(text: &str) -> Result<Transcript, SttError> {
    Ok(Transcript {
        text: text.into(),
        ..Transcript::default()
    })
}
fn spec(id: &str) -> ModelSpec {
    ModelSpec {
        id: id.into(),
        path: "/nowhere".into(),
        threads: 1,
    }
}
fn settings(channels: &[u16]) -> EngineSettings {
    EngineSettings {
        channels: channels
            .iter()
            .map(|n| EngineChannel {
                index: ch(*n),
                gate_dbfs: None,
            })
            .collect(),
        vad: VadConfig::default(),
        vocabulary: vec![],
        keep_audio: false,
        max_wait: Duration::from_secs(120),
        double_check: true,
    }
}

/// Feeds blocks and collects events.
struct Rig {
    engine: Engine,
    source: Source,
    events: mpsc::Receiver<EngineEvent>,
    seen: Vec<EngineEvent>,
    meters: Arc<Meters>,
}

struct Source {
    tx: FrameSender,
    stream: StreamId,
    epoch: DateTime<Utc>,
    positions: HashMap<u16, u64>,
    lost: HashMap<u16, u64>,
}

impl Source {
    fn send(&self, message: FrameMessage) {
        let started = Instant::now();
        while self.tx.deliver(message.clone()) == Delivery::Full {
            assert!(started.elapsed() < WAIT, "the engine does not read");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn begin(&mut self, stream: u64) {
        self.stream = StreamId(stream);
        self.positions.clear();
        self.send(FrameMessage::StreamStarted {
            stream: self.stream,
            started_at: self.epoch,
        });
    }
    fn end(&self) {
        self.send(FrameMessage::StreamEnded {
            stream: self.stream,
        });
    }
    fn at(&self, position: u64) -> DateTime<Utc> {
        self.epoch + TimeDelta::microseconds(position as i64 * 125 / 2)
    }
    fn push(&mut self, channel: u16, value: impl Fn(usize) -> f32, blocks: usize) {
        for _ in 0..blocks {
            let position = self.positions.get(&channel).copied().unwrap_or(0);
            let lost_before = self.lost.remove(&channel).unwrap_or(0);
            self.send(FrameMessage::Block(AudioBlock {
                stream: self.stream,
                channel: ch(channel),
                position,
                captured_at: self.at(position),
                lost_before,
                samples: (0..BLOCK).map(&value).collect(),
            }));
            self.positions.insert(channel, position + BLOCK as u64);
        }
    }
    /// In units of 10 ms.
    fn talk(&mut self, channel: u16, blocks: usize) {
        self.push(channel, |i| if i % 8 < 4 { 0.2 } else { -0.2 }, blocks);
    }
    fn quiet(&mut self, channel: u16, blocks: usize) {
        self.push(channel, |_| 0.0, blocks);
    }
    /// 0.5 s of speech with 1 s of silence after it.
    fn say(&mut self, channel: u16) {
        self.talk(channel, 50);
        self.quiet(channel, 100);
    }
    fn lose(&mut self, channel: u16, samples: u64) {
        *self.positions.entry(channel).or_default() += samples;
        self.lost.insert(channel, samples);
    }
}

fn source(tx: FrameSender) -> Source {
    Source {
        tx,
        stream: StreamId(1),
        epoch: Utc::now(),
        positions: HashMap::new(),
        lost: HashMap::new(),
    }
}

impl Rig {
    fn new(channels: &[u16], script: Script) -> Self {
        Self::with_loader(channels, Loader(script))
    }

    fn with_loader(channels: &[u16], loader: impl TranscriberLoader + 'static) -> Self {
        let (tx, frames) = frame_channel(DEFAULT_FRAME_CAPACITY);
        let (sink, events) = mpsc::channel();
        let sink = Mutex::new(sink);
        let meters = Arc::new(Meters::new());
        let engine = Engine::spawn_with_detectors(
            EngineParts {
                frames,
                loader: Arc::new(loader),
                meters: meters.clone(),
                events: Arc::new(move |event| {
                    let _ = sink.lock().unwrap().send(event);
                }),
                settings: settings(channels),
                thread_init: Arc::new(|| {}),
            },
            Detectors::custom(|| Box::new(LevelVad)),
        )
        .unwrap();
        engine.start();
        let mut source = source(tx);
        source.begin(1);
        Self {
            engine,
            source,
            events,
            seen: vec![],
            meters,
        }
    }

    fn with_model(channels: &[u16], script: Script) -> Self {
        let rig = Self::new(channels, script);
        rig.engine.load_model(spec("m"));
        rig
    }

    /// Reads events until `done`, and fails after a long time.
    fn until(&mut self, what: &str, done: impl Fn(&[EngineEvent]) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(&self.seen) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(event) => self.seen.push(event),
                Err(_) => panic!("no {what} in {:#?}", self.seen),
            }
        }
    }
    fn until_waiting(&self, utterances: u32) {
        let started = Instant::now();
        while self.engine.snapshot().queue.depth != utterances {
            assert!(started.elapsed() < WAIT, "never {utterances} in the queue");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn until_finished(&mut self, utterances: usize) {
        self.until("end of all utterances", |seen| {
            seen.iter().filter(|e| finished(e).is_some()).count() >= utterances
        });
    }
    /// Shuts down and checks the promise about pairs of events.
    fn finish(mut self) -> Vec<EngineEvent> {
        self.engine.shutdown(WAIT);
        self.seen.extend(self.events.try_iter());
        check_pairs(&self.seen);
        self.seen
    }
}

fn finished(event: &EngineEvent) -> Option<UtteranceId> {
    match event {
        EngineEvent::Transcribed(t) => Some(t.utterance),
        EngineEvent::Dropped { utterance, .. } => Some(*utterance),
        _ => None,
    }
}

/// For each utterance: started, ended, transcribing, finished, in this order, first and last once.
fn check_pairs(events: &[EngineEvent]) {
    let mut last: HashMap<UtteranceId, u8> = HashMap::new();
    for event in events {
        let (id, step) = match event {
            EngineEvent::SpeechStarted { utterance, .. } => (*utterance, 1),
            EngineEvent::SpeechEnded { utterance, .. } => (*utterance, 2),
            EngineEvent::Transcribing { utterance, .. } => (*utterance, 3),
            EngineEvent::Model { .. } => continue,
            other => (finished(other).unwrap(), 4),
        };
        let before = last.insert(id, step).unwrap_or(0);
        assert!(
            before < step && (step == 1) == (before == 0),
            "{event:?} after step {before}"
        );
    }
    assert!(
        last.values().all(|step| *step == 4),
        "unfinished: {events:#?}"
    );
}

fn texts(events: &[EngineEvent]) -> Vec<&TranscribedUtterance> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Transcribed(t) => Some(t),
            _ => None,
        })
        .collect()
}
fn drops(events: &[EngineEvent]) -> Vec<(u64, DropReason)> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Dropped {
                utterance, reason, ..
            } => Some((utterance.0, *reason)),
            _ => None,
        })
        .collect()
}
fn models(events: &[EngineEvent]) -> Vec<(&str, ModelState)> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Model { id, state, .. } => Some((id.as_str(), *state)),
            _ => None,
        })
        .collect()
}

/// A model that waits for a permit before each answer, or until it is cancelled.
fn gated(answer_when_cancelled: bool) -> (mpsc::Sender<()>, Script) {
    let (permit, permits) = mpsc::channel::<()>();
    let permits = Mutex::new(permits);
    let script: Script = Arc::new(move |_: &[f32], options: &TranscribeOptions| {
        loop {
            let permits = permits.lock().unwrap();
            match permits.recv_timeout(Duration::from_millis(2)) {
                Ok(()) => return text("ID"),
                Err(_) if options.cancel.is_cancelled() && answer_when_cancelled => {
                    return text("just in time");
                }
                Err(_) if options.cancel.is_cancelled() => return Err(SttError::Cancelled),
                Err(_) => {}
            }
        }
    });
    (permit, script)
}

#[test]
fn channels_share_one_queue_and_new_ones_go_by_age() {
    let (permit, script) = gated(false);
    let mut rig = Rig::with_model(&[1, 2, 3], script);
    rig.source.quiet(1, 100);
    rig.source.say(1);
    rig.source.say(3);
    rig.source.talk(2, 30);
    rig.source.quiet(2, 100);
    rig.source.say(7); // not enabled
    rig.source.say(1);
    rig.until("four ends of speech", |seen| {
        seen.iter()
            .filter(|e| matches!(e, EngineEvent::SpeechEnded { .. }))
            .count()
            == 4
    });
    for _ in 0..4 {
        permit.send(()).unwrap();
    }
    rig.until_finished(4);
    let at = rig.source.at(100 * BLOCK as u64);
    let events = rig.finish();
    let done = texts(&events);
    let channels: Vec<u16> = done.iter().map(|t| t.channel.number()).collect();
    assert_eq!(channels, [1, 3, 2, 1]);
    // exact to the frame of the detector (16 ms)
    assert!(
        (done[0].started_at - at).num_milliseconds().abs() <= 16,
        "{:?}",
        done[0]
    );
    assert!(done[0].duration_ms.abs_diff(500) <= 32 && done[2].duration_ms.abs_diff(300) <= 32);
    assert!(
        done.iter()
            .all(|t| t.latency_ms >= 690 && t.audio.is_none() && !t.continued)
    );
}

#[test]
fn a_full_queue_drops_the_oldest_and_says_so() {
    let (permit, script) = gated(false);
    let mut rig = Rig::with_model(&[1], script);
    rig.source.say(1);
    rig.until("a running transcription", |seen| {
        seen.iter()
            .any(|e| matches!(e, EngineEvent::Transcribing { .. }))
    });
    for _ in 0..QUEUE_CAPACITY + 2 {
        rig.source.say(1);
    }
    rig.until_finished(2);
    // 1 is running, 2 and 3 were the oldest that waited
    assert_eq!(
        drops(&rig.seen),
        [(2, DropReason::QueueFull), (3, DropReason::QueueFull)]
    );
    let queue = rig.engine.snapshot().queue;
    assert_eq!((queue.depth as usize, queue.dropped), (QUEUE_CAPACITY, 2));
    for _ in 0..=QUEUE_CAPACITY {
        permit.send(()).unwrap();
    }
    rig.until_finished(QUEUE_CAPACITY + 3);
    assert_eq!(rig.engine.snapshot().queue.depth, 0);
    let events = rig.finish();
    let ids: Vec<u64> = texts(&events).iter().map(|t| t.utterance.0).collect();
    let expected: Vec<u64> = std::iter::once(1)
        .chain(4..=QUEUE_CAPACITY as u64 + 3)
        .collect();
    assert_eq!(ids, expected);
}

#[test]
fn lost_audio_closes_the_utterance_and_keeps_the_time() {
    let mut rig = Rig::with_model(
        &[1, 2],
        Arc::new(|_: &[f32], _: &TranscribeOptions| text("x")),
    );
    rig.source.talk(1, 50);
    rig.source.lose(1, 32_000);
    let resumed = rig.source.at(rig.source.positions[&1]);
    rig.source.say(1);
    // a jump in the position counts as a loss even when nobody reports it
    rig.source.talk(2, 50);
    *rig.source.positions.get_mut(&2).unwrap() += 16_000;
    rig.source.say(2);
    rig.until_finished(4);
    let events = rig.finish();
    let one: Vec<_> = texts(&events)
        .into_iter()
        .filter(|t| t.channel == ch(1))
        .collect();
    assert_eq!((texts(&events).len(), one.len()), (4, 2));
    assert!(one[0].duration_ms <= 512 && one[1].duration_ms <= 512);
    assert!((one[1].started_at - resumed).num_milliseconds().abs() <= 1);
}

#[test]
fn a_new_stream_closes_everything_and_starts_at_zero() {
    let mut rig = Rig::with_model(
        &[1, 2],
        Arc::new(|_: &[f32], _: &TranscribeOptions| text("x")),
    );
    rig.source.talk(1, 50);
    rig.source.talk(2, 50);
    rig.source.end();
    rig.until_finished(2);
    assert!(!rig.meters.is_speaking(ch(1)));
    // the old stream does not end, the new one just begins
    rig.source.begin(2);
    rig.source.talk(1, 50);
    rig.source.begin(3);
    rig.source.talk(1, 50);
    // the late end of an old stream changes nothing
    rig.source.send(FrameMessage::StreamEnded {
        stream: StreamId(2),
    });
    rig.source.talk(1, 20);
    rig.source.quiet(1, 100);
    rig.until_finished(4);
    let events = rig.finish();
    assert_eq!(texts(&events).len(), 4);
    assert!(texts(&events)[3].duration_ms.abs_diff(700) <= 32);
}

#[test]
fn settings_change_while_running() {
    let vocabulary = Arc::new(Mutex::new(vec![]));
    let seen = vocabulary.clone();
    let script: Script = Arc::new(move |audio: &[f32], options: &TranscribeOptions| {
        *seen.lock().unwrap() = options.vocabulary.clone();
        text(&audio.len().to_string())
    });
    let mut rig = Rig::with_model(&[1, 2], script);
    rig.source.talk(1, 40);
    rig.source.talk(2, 40);
    rig.until("two starts", |seen| {
        seen.iter()
            .filter(|e| matches!(e, EngineEvent::SpeechStarted { .. }))
            .count()
            == 2
    });

    // Channel 2 goes: its words are kept. Channel 3 comes. Channel 1 goes on without a cut.
    let mut next = settings(&[1, 3]);
    next.vocabulary = vec!["FOH".into()];
    next.keep_audio = true;
    next.vad.preset = VadPreset::PartyLine;
    rig.engine.apply(next.clone());
    rig.until_finished(1);
    assert!(rig.meters.is_speaking(ch(1)) && !rig.meters.is_speaking(ch(2)));
    rig.source.talk(1, 30);
    rig.source.quiet(1, 50); // enough for the party line, not for the default
    rig.source.say(2);
    rig.source.say(3);
    rig.until_finished(3);
    let channels: Vec<u16> = texts(&rig.seen)
        .iter()
        .map(|t| t.channel.number())
        .collect();
    assert_eq!(channels, [2, 1, 3]);
    let one = texts(&rig.seen)[1].clone();
    assert!(one.duration_ms.abs_diff(700) <= 32, "{one:?}");
    assert_eq!(one.audio.unwrap().len().to_string(), one.transcript.text);
    assert_eq!(*vocabulary.lock().unwrap(), ["FOH"]);

    // A gate above the level of the talk (-14 dBFS) silences the channel.
    next.channels[0].gate_dbfs = Some(-12.0);
    rig.engine.apply(next);
    rig.source.say(1);
    rig.source.say(3);
    rig.until_finished(4);
    let events = rig.finish();
    assert_eq!(texts(&events).len(), 4);
    assert_eq!(texts(&events)[3].channel, ch(3));
}

#[test]
fn a_model_change_happens_between_utterances() {
    let mut rig = Rig::new(
        &[1],
        Arc::new(|_: &[f32], _: &TranscribeOptions| text("ID")),
    );
    rig.source.say(1);
    rig.until_finished(1);
    assert_eq!(drops(&rig.seen), [(1, DropReason::NoModel)]);

    let ready = |id: &'static str, state| {
        move |seen: &[EngineEvent]| models(seen).last() == Some(&(id, state))
    };
    rig.engine.load_model(spec("a"));
    rig.until("model a", ready("a", ModelState::Ready));
    rig.source.say(1);
    rig.until_finished(2);
    for bad in ["broken", "panics"] {
        rig.engine.load_model(spec(bad));
        rig.until("a failure", ready(bad, ModelState::Failed));
        assert_eq!(rig.engine.snapshot().loaded_model.as_deref(), Some("a"));
    }
    rig.source.say(1);
    rig.until_finished(3);
    rig.engine.load_model(spec("b"));
    rig.until("model b", ready("b", ModelState::Ready));
    assert_eq!(rig.engine.snapshot().loaded_model.as_deref(), Some("b"));
    rig.source.say(1);
    rig.until_finished(4);

    let events = rig.finish();
    let by: Vec<&str> = texts(&events)
        .iter()
        .map(|t| t.transcript.text.as_str())
        .collect();
    assert_eq!(by, ["a", "a", "b"]);
    use ModelState::*;
    assert_eq!(
        models(&events),
        [
            ("a", Loading),
            ("a", Ready),
            ("broken", Loading),
            ("broken", Failed),
            ("panics", Loading),
            ("panics", Failed),
            ("b", Loading),
            ("a", Downloaded),
            ("b", Ready)
        ]
    );
}

#[test]
fn stop_keeps_the_last_words_and_start_works_again() {
    let mut rig = Rig::with_model(&[1], Arc::new(|_: &[f32], _: &TranscribeOptions| text("x")));
    // everything is still in the frame queue when `stop` is called
    rig.source.say(1);
    rig.source.talk(1, 50);
    rig.source.end();
    rig.engine.stop();
    rig.until_finished(2);
    rig.source.begin(2);
    rig.source.say(1);
    // `start` must not reach back to audio from before it
    std::thread::sleep(Duration::from_millis(300));
    rig.engine.start();
    rig.source.begin(3);
    rig.source.say(1);
    rig.until_finished(3);
    let events = rig.finish();
    assert_eq!(texts(&events).len(), 3);
}

#[test]
fn shutdown_reports_every_utterance() {
    let (_permit, script) = gated(false);
    let mut rig = Rig::with_model(&[1, 2], script);
    rig.source.say(1);
    rig.source.say(1);
    rig.source.say(1);
    rig.source.talk(2, 50);
    rig.until("running, waiting and open speech", |seen| {
        seen.iter()
            .any(|e| matches!(e, EngineEvent::Transcribing { .. }))
            && seen
                .iter()
                .filter(|e| matches!(e, EngineEvent::SpeechStarted { .. }))
                .count()
                == 4
    });
    let started = Instant::now();
    let events = rig.finish();
    assert!(started.elapsed() < Duration::from_secs(5));
    let mut dropped = drops(&events);
    dropped.sort_by_key(|d| d.0);
    assert_eq!(dropped, [1, 2, 3, 4].map(|id| (id, DropReason::Shutdown)));
}

#[test]
fn shutdown_does_not_lose_a_finished_text() {
    let (_permit, script) = gated(true);
    let mut rig = Rig::with_model(&[1], script);
    rig.source.say(1);
    rig.until("a running transcription", |seen| {
        seen.iter()
            .any(|e| matches!(e, EngineEvent::Transcribing { .. }))
    });
    let events = rig.finish();
    assert_eq!(texts(&events)[0].transcript.text, "just in time");
}

#[test]
fn shutdown_does_not_wait_longer_than_allowed() {
    let script: Script = Arc::new(|_: &[f32], _: &TranscribeOptions| {
        std::thread::sleep(Duration::from_secs(3));
        text("late")
    });
    let mut rig = Rig::with_model(&[1], script);
    rig.source.say(1);
    rig.until("a running transcription", |seen| {
        seen.iter()
            .any(|e| matches!(e, EngineEvent::Transcribing { .. }))
    });
    let started = Instant::now();
    rig.engine.shutdown(Duration::from_millis(100));
    assert!(started.elapsed() < Duration::from_secs(2));
    // The running utterance is reported before `shutdown` returns, and only once.
    rig.seen.extend(rig.events.try_iter());
    assert_eq!(drops(&rig.seen), [(1, DropReason::Shutdown)]);
    std::thread::sleep(Duration::from_secs(4));
    rig.seen.extend(rig.events.try_iter());
    check_pairs(&rig.seen);
}

fn running(events: &[EngineEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, EngineEvent::Transcribing { .. }))
}

#[test]
fn a_busy_channel_does_not_delay_a_quiet_one() {
    let (permit, script) = gated(false);
    let mut rig = Rig::with_model(&[1, 2, 3], script);
    for _ in 0..5 {
        rig.source.say(1);
    }
    rig.source.say(2);
    rig.source.say(2);
    rig.source.say(3);
    rig.until("a running transcription", running);
    rig.until_waiting(7);
    for _ in 0..8 {
        permit.send(()).unwrap();
    }
    rig.until_finished(8);
    let events = rig.finish();
    let order: Vec<u16> = texts(&events).iter().map(|t| t.channel.number()).collect();
    assert_eq!(order, [1, 2, 3, 1, 2, 1, 1, 1]);
    let first: Vec<u64> = texts(&events)
        .iter()
        .filter(|t| t.channel == ch(1))
        .map(|t| t.utterance.0)
        .collect();
    assert_eq!(first, [1, 2, 3, 4, 5], "a channel keeps its order");
}

#[test]
fn a_full_queue_drops_from_the_channel_with_the_most() {
    let (_permit, script) = gated(false);
    let mut rig = Rig::with_model(&[1, 2], script);
    rig.source.say(2); // runs
    rig.until("a running transcription", running);
    rig.source.say(2); // 2, the oldest that waits
    for _ in 0..QUEUE_CAPACITY {
        rig.source.say(1);
    }
    rig.until_finished(1);
    assert_eq!(drops(&rig.seen), [(3, DropReason::QueueFull)]);
    rig.finish();
}

#[test]
fn speech_that_waited_too_long_is_reported_while_another_one_runs() {
    let (permit, script) = gated(false);
    let mut rig = Rig::with_model(&[1, 2], script);
    let mut limited = settings(&[1, 2]);
    limited.max_wait = Duration::from_millis(1700);
    rig.source.say(1);
    rig.until("a running transcription", running);
    rig.source.say(1);
    rig.source.say(2);
    rig.until_waiting(2);
    // The silence that ended the speech counts: it is part of the delay.
    let waited = rig.engine.snapshot().queue.oldest_wait_ms;
    assert!(waited >= 690, "{waited}");
    let started = Instant::now();
    rig.engine.apply(limited);
    // Nobody finishes the running one, and still the others are reported in time.
    rig.until_finished(2);
    assert!(started.elapsed() < Duration::from_millis(1700));
    assert_eq!(
        drops(&rig.seen),
        [(2, DropReason::TooLate), (3, DropReason::TooLate)]
    );
    let queue = rig.engine.snapshot().queue;
    assert_eq!(
        (queue.depth, queue.oldest_wait_ms, queue.dropped),
        (0, 0, 2)
    );
    permit.send(()).unwrap();
    rig.until_finished(3);
    // The queue works again.
    permit.send(()).unwrap();
    rig.source.say(2);
    rig.until_finished(4);
    assert_eq!(texts(&rig.finish()).len(), 2);
}

#[test]
fn overload_keeps_the_delay_of_every_message_bounded() {
    // 0.5 s of speech needs 0.12 s, and 200 utterances arrive at once.
    let script: Script = Arc::new(|_: &[f32], _: &TranscribeOptions| {
        std::thread::sleep(Duration::from_millis(120));
        text("x")
    });
    let mut rig = Rig::with_model(&[1, 2, 3, 4], script);
    let mut limited = settings(&[1, 2, 3, 4]);
    limited.max_wait = Duration::from_millis(2000);
    rig.engine.apply(limited);
    for _ in 0..50 {
        for channel in 1..=4 {
            rig.source.say(channel);
        }
    }
    rig.until_finished(200);
    let events = rig.finish();
    let (done, lost) = (texts(&events), drops(&events));
    assert_eq!(done.len() + lost.len(), 200);
    assert!(!done.is_empty() && !lost.is_empty());
    // The limit, one transcription, and a slow test machine.
    let worst = done.iter().map(|t| t.latency_ms).max().unwrap();
    assert!(worst < 2000 + 120 + 500, "{worst}");
    for channel in 1..=4 {
        assert!(done.iter().any(|t| t.channel == ch(channel)));
    }
}

#[test]
fn a_load_goes_before_the_waiting_speech_and_replaces_an_older_load() {
    let (permit, script) = gated(false);
    let mut rig = Rig::with_model(&[1], script);
    for _ in 0..4 {
        rig.source.say(1);
    }
    rig.until("a running transcription", running);
    rig.until_waiting(3);
    rig.engine.load_model(spec("slow"));
    rig.engine.load_model(spec("fast"));
    for _ in 0..4 {
        permit.send(()).unwrap();
    }
    rig.until_finished(4);
    let events = rig.finish();
    let by: Vec<&str> = texts(&events)
        .iter()
        .map(|t| t.transcript.text.as_str())
        .collect();
    assert_eq!(by, ["m", "fast", "fast", "fast"]);
    assert!(models(&events).iter().all(|(id, _)| *id != "slow"));
}

/// Fails with a broken graphics processor. Each load on it gives a transcriber that works for so
/// many calls as the list says; the processor always works.
struct Graphics {
    works_for: Mutex<Vec<usize>>,
    processor: bool,
}
impl TranscriberLoader for Graphics {
    fn load(&self, spec: &ModelSpec) -> Result<Box<dyn Transcriber>, SttError> {
        let mut works_for = self.works_for.lock().unwrap();
        if works_for.is_empty() {
            return Err(SttError::Backend("no device".into()));
        }
        let left = Mutex::new(works_for.remove(0));
        Ok(Box::new(Mock {
            id: spec.id.clone(),
            script: Arc::new(move |_, _| {
                let mut left = left.lock().unwrap();
                if *left == 0 {
                    return Err(SttError::Backend("command buffer failed".into()));
                }
                *left -= 1;
                text("gpu")
            }),
            backend: Some(ModelBackend::Gpu),
        }))
    }
    fn load_on_processor(&self, spec: &ModelSpec) -> Result<Box<dyn Transcriber>, SttError> {
        if !self.processor {
            return Err(SttError::Engine("out of memory".into()));
        }
        Ok(Box::new(Mock {
            id: spec.id.clone(),
            script: Arc::new(|_, _| text("cpu")),
            backend: Some(ModelBackend::Processor),
        }))
    }
}
fn graphics(works_for: &[usize], processor: bool) -> Graphics {
    Graphics {
        works_for: Mutex::new(works_for.to_vec()),
        processor,
    }
}
fn said(events: &[EngineEvent]) -> Vec<&str> {
    texts(events)
        .iter()
        .map(|t| t.transcript.text.as_str())
        .collect()
}
fn errors(events: &[EngineEvent]) -> Vec<(ModelState, Option<&str>)> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Model { state, error, .. } => Some((*state, error.as_deref())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_failed_graphics_processor_is_loaded_again_and_no_speech_is_lost() {
    use ModelState::*;
    let mut rig = Rig::with_loader(&[1], graphics(&[1, 100], true));
    rig.engine.load_model(spec("m"));
    for _ in 0..3 {
        rig.source.say(1);
    }
    rig.until_finished(3);
    let snapshot = rig.engine.snapshot();
    assert_eq!(snapshot.backend, Some(ModelBackend::Gpu));
    assert_eq!(snapshot.loaded_model.as_deref(), Some("m"));
    let events = rig.finish();
    assert_eq!(said(&events), ["gpu", "gpu", "gpu"]);
    assert_eq!(
        errors(&events),
        [
            (Loading, None),
            (Ready, None),
            (Loading, None),
            (Ready, None)
        ]
    );
}

#[test]
fn the_processor_takes_over_when_the_graphics_processor_stays_broken() {
    use ModelState::*;
    // Broken at once after the second load, or some utterances later, or no second load at all.
    for (works_for, expected) in [
        (&[1, 0, 9][..], ["gpu", "cpu", "cpu", "cpu"]),
        (&[1, 1, 9][..], ["gpu", "gpu", "cpu", "cpu"]),
        (&[1][..], ["gpu", "cpu", "cpu", "cpu"]),
    ] {
        let mut rig = Rig::with_loader(&[1], graphics(works_for, true));
        rig.engine.load_model(spec("m"));
        for _ in 0..4 {
            rig.source.say(1);
        }
        rig.until_finished(4);
        assert_eq!(rig.engine.snapshot().backend, Some(ModelBackend::Processor));
        let events = rig.finish();
        assert_eq!(said(&events), expected);
        assert_eq!(
            errors(&events).last(),
            Some(&(Ready, Some("command buffer failed")))
        );
    }
}

#[test]
fn a_load_without_a_graphics_processor_uses_the_processor_and_says_why() {
    let mut rig = Rig::with_loader(&[1], graphics(&[], true));
    rig.engine.load_model(spec("m"));
    rig.source.say(1);
    rig.until_finished(1);
    let events = rig.finish();
    assert_eq!(said(&events), ["cpu"]);
    assert_eq!(
        errors(&events).last(),
        Some(&(ModelState::Ready, Some("no device")))
    );
}

#[test]
fn when_no_load_works_the_model_is_reported_as_failed() {
    let mut rig = Rig::with_loader(&[1], graphics(&[0], false));
    rig.engine.load_model(spec("m"));
    rig.source.say(1);
    rig.source.say(1);
    rig.until_finished(2);
    let snapshot = rig.engine.snapshot();
    assert_eq!((snapshot.loaded_model, snapshot.backend), (None, None));
    let events = rig.finish();
    assert_eq!(
        drops(&events),
        [(1, DropReason::EngineError), (2, DropReason::NoModel)]
    );
    assert_eq!(errors(&events).last().unwrap().0, ModelState::Failed);
}

#[test]
fn speech_that_was_not_understood_is_delivered_with_an_empty_text() {
    let script: Script = Arc::new(|_: &[f32], options: &TranscribeOptions| {
        assert!(options.speech.is_some());
        Ok(Transcript {
            unclear: true,
            ..Transcript::default()
        })
    });
    let mut rig = Rig::with_model(&[1], script);
    rig.source.say(1);
    rig.until_finished(1);
    let events = rig.finish();
    let done = texts(&events);
    assert_eq!(done.len(), 1);
    assert!(done[0].transcript.unclear && done[0].transcript.text.is_empty());
}

#[test]
fn failures_and_rejected_texts_are_reported_and_work_goes_on() {
    let calls = Mutex::new(0);
    let script: Script = Arc::new(move |_: &[f32], _: &TranscribeOptions| {
        let call = {
            let mut calls = calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        match call {
            1 => panic!("scripted model failure"),
            2 => Err(SttError::Engine("out of memory".into())),
            3 => Ok(Transcript {
                text: "Thank you.".into(),
                rejected: Some(RejectReason::Blocklist),
                ..Transcript::default()
            }),
            4 => text("  "),
            _ => text("copy"),
        }
    });
    let mut rig = Rig::with_model(&[1, 2], script);
    for _ in 0..5 {
        rig.source.say(1);
    }
    rig.until_finished(5);
    // The detector fails in the middle of an utterance; the other channel is not affected.
    rig.source.talk(1, 50);
    rig.source.talk(2, 50);
    rig.source.push(1, |_| 0.77, 2);
    rig.source.quiet(2, 100);
    rig.source.quiet(1, 100);
    rig.source.say(1);
    rig.until_finished(8);
    let events = rig.finish();
    use DropReason::*;
    assert_eq!(
        drops(&events),
        [
            (1, EngineError),
            (2, EngineError),
            (3, Filtered),
            (4, Filtered),
            (6, EngineError)
        ]
    );
    assert_eq!(texts(&events).len(), 3);
    assert!(events.iter().any(
        |e| matches!(e, EngineEvent::Dropped { detail: Some(d), .. } if d.contains("Thank you."))
    ));
}

#[test]
fn a_steady_tone_is_not_speech_and_the_speaking_flag_follows() {
    let mut rig = Rig::with_model(&[1], Arc::new(|_: &[f32], _: &TranscribeOptions| text("x")));
    rig.source.talk(1, 200);
    rig.until("a start", |seen| {
        seen.iter()
            .any(|e| matches!(e, EngineEvent::SpeechStarted { .. }))
    });
    rig.source.quiet(1, 100);
    rig.until_finished(1);
    assert!(!rig.meters.is_speaking(ch(1)));
    assert_eq!(drops(&rig.finish()), [(1, DropReason::NotSpeech)]);
}

#[test]
fn a_file_runs_to_its_end_without_losing_anything() {
    let (tx, frames) = frame_channel(64);
    let feeder = std::thread::spawn(move || {
        let mut source = source(tx);
        source.begin(1);
        for _ in 0..QUEUE_CAPACITY + 10 {
            source.say(1);
        }
        source.talk(1, 50); // cut off by the end of the file
    });
    let events = Arc::new(Mutex::new(vec![]));
    let sink = events.clone();
    let transcriber = Mock {
        id: "m".into(),
        script: Arc::new(|_: &[f32], _: &TranscribeOptions| {
            std::thread::sleep(Duration::from_millis(5));
            text("ID")
        }),
        backend: None,
    };
    run_to_end(
        &frames,
        Box::new(transcriber),
        // A file is never too late.
        &EngineSettings {
            max_wait: Duration::from_millis(1),
            double_check: true,
            ..settings(&[1])
        },
        Detectors::custom(|| Box::new(LevelVad)),
        Arc::new(move |event| sink.lock().unwrap().push(event)),
    )
    .unwrap();
    feeder.join().unwrap();
    let events = events.lock().unwrap();
    check_pairs(&events);
    assert_eq!(texts(&events).len(), QUEUE_CAPACITY + 11);
}

#[test]
fn an_unclear_text_is_delivered_with_its_flag() {
    let script: Script = Arc::new(|_: &[f32], _: &TranscribeOptions| {
        Ok(Transcript {
            text: "go go go go".into(),
            confidence: Some(0.3),
            unclear: true,
            ..Transcript::default()
        })
    });
    let mut rig = Rig::with_model(&[1], script);
    rig.source.say(1);
    rig.until_finished(1);
    let events = rig.finish();
    assert_eq!(texts(&events).len(), 1);
    assert!(texts(&events)[0].transcript.unclear);
}

#[test]
fn margins_follow_the_loaded_model_and_the_user_wins() {
    let mut rig = Rig::new(
        &[1],
        Arc::new(|audio: &[f32], _: &TranscribeOptions| text(&audio.len().to_string())),
    );
    // Audio around 0.5 s of speech, in ms. Rounding to frames of 16 ms can add three of them.
    let around = |rig: &mut Rig, model: &str, expected: usize| {
        rig.engine.load_model(spec(model));
        rig.until("the model", |seen| {
            models(seen).last() == Some(&(model, ModelState::Ready))
        });
        let before = texts(&rig.seen).len();
        rig.source.quiet(1, 100);
        rig.source.say(1);
        rig.until_finished(before + 1);
        let samples: usize = texts(&rig.seen)[before].transcript.text.parse().unwrap();
        let extra = samples / 16 - 500;
        assert!(
            (expected..=expected + 48).contains(&extra),
            "{model}: {extra} ms, expected {expected}"
        );
    };
    around(&mut rig, "plain", 500);
    around(&mut rig, "wide", 1100);
    let mut own = settings(&[1]);
    own.vad.advanced.pre_roll_ms = Some(100);
    rig.engine.apply(own);
    around(&mut rig, "wide", 600);
    around(&mut rig, "plain", 300);
    rig.finish();
}

#[test]
fn the_transcriber_knows_whether_other_speech_waits() {
    let (tell, told) = mpsc::channel();
    let (permit, permits) = mpsc::channel::<()>();
    let ends = Mutex::new((tell, permits));
    let script: Script = Arc::new(move |_: &[f32], options: &TranscribeOptions| {
        let ends = ends.lock().unwrap();
        ends.0
            .send((options.other_speech.clone(), options.double_check))
            .unwrap();
        ends.1.recv_timeout(WAIT).unwrap();
        text("x")
    });
    let mut rig = Rig::with_model(&[1, 2], script);
    let next = || told.recv_timeout(WAIT).unwrap();

    rig.source.say(1);
    let (waiting, double_check) = next();
    assert!(double_check && !waiting.is_waiting(), "nothing waits");
    // Speech that arrives in the middle counts too.
    rig.source.say(2);
    rig.source.say(1);
    rig.until_waiting(2);
    assert!(waiting.is_waiting());
    permit.send(()).unwrap();
    let (waiting, _) = next();
    assert!(waiting.is_waiting(), "one more waits");
    permit.send(()).unwrap();
    let (waiting, _) = next();
    assert!(!waiting.is_waiting(), "this one was the last");

    // What waited too long does not wait any more.
    let mut late = settings(&[1, 2]);
    late.max_wait = Duration::from_millis(900);
    late.double_check = false;
    rig.source.say(2);
    rig.until_waiting(1);
    assert!(waiting.is_waiting());
    rig.engine.apply(late);
    rig.until_waiting(0);
    assert!(!waiting.is_waiting());
    permit.send(()).unwrap();
    rig.engine.apply(EngineSettings {
        double_check: false,
        ..settings(&[1, 2])
    });
    rig.until_finished(4);
    rig.source.say(1);
    assert!(!next().1, "the setting applies at once");
    permit.send(()).unwrap();
    rig.until_finished(5);
    rig.finish();
}

#[test]
fn the_transcriber_knows_how_much_real_audio_is_around_the_speech() {
    let (tell, told) = mpsc::channel();
    let tell = Mutex::new(tell);
    let script: Script = Arc::new(move |audio: &[f32], options: &TranscribeOptions| {
        // The scripted detector is exact to its frame: everything outside of the speech is silence.
        let loud = |x: &f32| x.abs() > 0.1;
        let before = audio.iter().position(loud).unwrap() / 16;
        let after = audio.iter().rev().position(loud).unwrap() / 16;
        let real = (before as u32, after as u32);
        tell.lock().unwrap().send((options.margins, real)).unwrap();
        text("x")
    });
    let mut rig = Rig::with_model(&[1], script);
    let check = |expected: (u32, u32)| {
        let (margins, real): (SegmentMargins, _) = told.recv_timeout(WAIT).unwrap();
        for (margin, real, expected) in [
            (margins.before_ms, real.0, expected.0),
            (margins.after_ms, real.1, expected.1),
        ] {
            assert!(margin.abs_diff(real) <= 16, "{margin} {real}");
            assert!((expected..=expected + 32).contains(&margin), "{margin}");
        }
    };
    let own = |before, after| {
        let mut own = settings(&[1]);
        own.vad.advanced.pre_roll_ms = Some(before);
        own.vad.advanced.post_roll_ms = Some(after);
        own
    };
    rig.source.quiet(1, 100);
    rig.source.say(1);
    check((300, 200));
    rig.engine.apply(own(100, 50));
    rig.source.quiet(1, 100);
    rig.source.say(1);
    check((100, 48));
    // Speech at the very beginning has nothing before it, whatever the settings say.
    rig.engine.apply(own(700, 500));
    rig.source.begin(2);
    rig.source.say(1);
    check((0, 500));
    rig.finish();
}

#[test]
fn in_a_file_no_speech_counts_as_waiting() {
    let (tx, frames) = frame_channel(64);
    let feeder = std::thread::spawn(move || {
        let mut source = source(tx);
        source.begin(1);
        for _ in 0..10 {
            source.say(1);
        }
    });
    let waited = Arc::new(Mutex::new(vec![]));
    let sink = waited.clone();
    let transcriber = Mock {
        id: "m".into(),
        script: Arc::new(move |_: &[f32], options: &TranscribeOptions| {
            std::thread::sleep(Duration::from_millis(20));
            sink.lock().unwrap().push(options.other_speech.is_waiting());
            text("x")
        }),
        backend: None,
    };
    run_to_end(
        &frames,
        Box::new(transcriber),
        &settings(&[1]),
        Detectors::custom(|| Box::new(LevelVad)),
        Arc::new(|_| {}),
    )
    .unwrap();
    feeder.join().unwrap();
    assert_eq!(*waited.lock().unwrap(), [false; 10]);
}
