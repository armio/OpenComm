//! The queue between segmentation and transcription.
//!
//! It serves the channels in turn: next is the oldest utterance of the channel that was served least
//! recently, so one busy channel cannot delay the others. A model to load goes before all utterances.
//! Live speech that waited longer than the limit is given back instead of being transcribed: a late
//! "go" is worse than a visible gap, and without the limit every message would be as late as the
//! whole queue is long.

use chrono::{DateTime, Utc};
use opencomm_core::{
    events::DropReason,
    model::{ChannelIndex, UtteranceId},
    status::{ModelBackend, QueueStatus},
    traits::{
        CancelToken, EngineSettings, EngineSnapshot, ModelSpec, SegmentMargins, SpeechMeasures,
        SpeechWaiting, TranscribeOptions,
    },
};
use std::{
    collections::BTreeMap,
    collections::VecDeque,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// A finished stretch of speech that waits for its text.
pub struct Utterance {
    pub id: UtteranceId,
    pub channel: ChannelIndex,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u32,
    pub continued: bool,
    pub speech: SpeechMeasures,
    pub margins: SegmentMargins,
    pub samples: Vec<f32>,
    pub queued_at: Instant,
    /// Time between the end of the speech and `queued_at`.
    pub delay_before: Duration,
}

impl Utterance {
    /// Time since the end of the speech.
    pub fn age(&self, now: Instant) -> Duration {
        self.delay_before + now.saturating_duration_since(self.queued_at)
    }

    fn head(&self) -> Head {
        Head {
            id: self.id,
            channel: self.channel,
            started_at: self.started_at,
            duration_ms: self.duration_ms,
        }
    }
}

/// What an event about an utterance needs.
#[derive(Clone, Copy)]
pub struct Head {
    pub id: UtteranceId,
    pub channel: ChannelIndex,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u32,
}

/// An utterance that will not be transcribed, and why. The caller reports it.
pub type Lost = (Head, DropReason);

pub enum Work {
    /// These waited too long.
    TooLate(Vec<Lost>),
    Transcribe {
        utterance: Utterance,
        options: TranscribeOptions,
        keep_audio: bool,
    },
    Load(ModelSpec),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    /// Live audio: never wait, lose the oldest and what waited too long.
    DropOldest,
    /// Files: the producer waits, nothing is lost and nothing is too late.
    Wait,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    /// The jobs that are left are done, then the consumer ends.
    Finishing,
    Closed,
}

struct Inner {
    /// Channels without a waiting utterance have no entry.
    waiting: BTreeMap<ChannelIndex, VecDeque<Utterance>>,
    /// When each channel was served last, as a count of served utterances.
    served: BTreeMap<ChannelIndex, u64>,
    turn: u64,
    load: Option<ModelSpec>,
    phase: Phase,
    dropped: u64,
    /// The utterance that is being transcribed, until somebody reports its end.
    running: Option<Head>,
    cancel: CancelToken,
    /// Kept by `tell_waiting`. The running transcription has a clone.
    other_speech: SpeechWaiting,
    loaded_model: Option<String>,
    backend: Option<ModelBackend>,
    vocabulary: Vec<String>,
    keep_audio: bool,
    max_wait: Duration,
    double_check: bool,
    overflow: Overflow,
}

impl Inner {
    fn depth(&self) -> usize {
        self.waiting.values().map(VecDeque::len).sum()
    }

    fn take_first(&mut self, channel: ChannelIndex) -> Option<Utterance> {
        let queue = self.waiting.get_mut(&channel)?;
        let first = queue.pop_front();
        if queue.is_empty() {
            self.waiting.remove(&channel);
        }
        self.tell_waiting();
        first
    }

    fn put(&mut self, utterance: Utterance) {
        self.waiting
            .entry(utterance.channel)
            .or_default()
            .push_back(utterance);
        self.tell_waiting();
    }

    /// After every change of `waiting`, so that the running transcription also knows about speech that
    /// arrives while it runs. A file loses nothing by waiting, so there no speech counts.
    fn tell_waiting(&self) {
        self.other_speech
            .set(self.overflow == Overflow::DropOldest && !self.waiting.is_empty());
    }

    /// The oldest utterance of the channel that was served least recently.
    fn take_next(&mut self) -> Option<Utterance> {
        let now = Instant::now();
        let channel = self
            .waiting
            .iter()
            .filter_map(|(channel, queue)| Some((channel, queue.front()?)))
            .min_by_key(|(channel, first)| {
                let served = self.served.get(channel).copied().unwrap_or(0);
                (served, std::cmp::Reverse(first.age(now)))
            })
            .map(|(channel, _)| *channel)?;
        self.turn += 1;
        self.served.insert(channel, self.turn);
        self.take_first(channel)
    }

    /// Makes room: the oldest utterance of the channel with the most.
    fn take_from_longest(&mut self) -> Option<Utterance> {
        let now = Instant::now();
        let channel = self
            .waiting
            .iter()
            .filter_map(|(channel, queue)| Some((channel, queue.len(), queue.front()?)))
            .max_by_key(|(_, count, first)| (*count, first.age(now)))
            .map(|(channel, ..)| *channel)?;
        self.take_first(channel)
    }

    fn take_late(&mut self) -> Vec<Lost> {
        let (now, limit) = (Instant::now(), self.max_wait);
        let mut late = Vec::new();
        for queue in self.waiting.values_mut() {
            queue.retain(|utterance| {
                let keep = utterance.age(now) <= limit;
                if !keep {
                    late.push((utterance.head(), DropReason::TooLate));
                }
                keep
            });
        }
        self.waiting.retain(|_, queue| !queue.is_empty());
        self.tell_waiting();
        self.dropped += late.len() as u64;
        late.sort_by_key(|(head, _)| head.id.0);
        late
    }
}

pub struct Queue {
    inner: Mutex<Inner>,
    changed: Condvar,
    capacity: usize,
}

impl Queue {
    pub fn new(capacity: usize, overflow: Overflow) -> Self {
        Self {
            inner: Mutex::new(Inner {
                waiting: BTreeMap::new(),
                served: BTreeMap::new(),
                turn: 0,
                load: None,
                phase: Phase::Open,
                dropped: 0,
                running: None,
                cancel: CancelToken::default(),
                other_speech: SpeechWaiting::default(),
                loaded_model: None,
                backend: None,
                vocabulary: Vec::new(),
                keep_audio: false,
                max_wait: Duration::MAX,
                double_check: false,
                overflow,
            }),
            changed: Condvar::new(),
            capacity,
        }
    }

    /// No code that can panic runs under the lock, so a poisoned one is still consistent.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the utterance that is lost, if any: when the queue is full the oldest one of the
    /// channel with the most, or this one when the queue is closed.
    pub fn push(&self, utterance: Utterance) -> Option<Lost> {
        let mut inner = self.lock();
        while inner.overflow == Overflow::Wait
            && inner.phase == Phase::Open
            && inner.depth() >= self.capacity
        {
            inner = self
                .changed
                .wait(inner)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if inner.phase == Phase::Closed {
            return Some((utterance.head(), DropReason::Shutdown));
        }
        let mut lost = None;
        if inner.depth() >= self.capacity
            && let Some(oldest) = inner.take_from_longest()
        {
            inner.dropped += 1;
            lost = Some((oldest.head(), DropReason::QueueFull));
        }
        inner.put(utterance);
        self.changed.notify_all();
        lost
    }

    /// Goes before the utterances. Replaces a load that has not begun.
    pub fn load(&self, spec: ModelSpec) {
        let mut inner = self.lock();
        if inner.phase != Phase::Closed {
            inner.load = Some(spec);
            self.changed.notify_all();
        }
    }

    /// Takes out what waited too long. The engine worker asks often, so that the report comes in time
    /// also while one long transcription or a model load runs.
    pub fn take_late(&self) -> Vec<Lost> {
        let mut inner = self.lock();
        if inner.overflow == Overflow::Wait {
            return Vec::new();
        }
        inner.take_late()
    }

    /// Waits for work. `None` when there will be no more.
    pub fn next(&self) -> Option<Work> {
        let mut inner = self.lock();
        loop {
            if inner.phase == Phase::Closed {
                return None;
            }
            if let Some(spec) = inner.load.take() {
                return Some(Work::Load(spec));
            }
            if inner.overflow == Overflow::DropOldest {
                let late = inner.take_late();
                if !late.is_empty() {
                    return Some(Work::TooLate(late));
                }
            }
            if let Some(utterance) = inner.take_next() {
                self.changed.notify_all();
                // Under the lock, so `close` always reaches the running transcription.
                inner.cancel = CancelToken::default();
                inner.running = Some(utterance.head());
                return Some(Work::Transcribe {
                    options: TranscribeOptions {
                        vocabulary: inner.vocabulary.clone(),
                        cancel: inner.cancel.clone(),
                        speech: Some(utterance.speech),
                        double_check: inner.double_check,
                        other_speech: inner.other_speech.clone(),
                        margins: utterance.margins,
                    },
                    utterance,
                    keep_audio: inner.keep_audio,
                });
            }
            if inner.phase == Phase::Finishing {
                return None;
            }
            inner = self
                .changed
                .wait(inner)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Whoever gets the utterance here reports its end, so that it is reported exactly once: the
    /// transcription thread, or `shutdown` when that thread does not end in time.
    pub fn take_running(&self) -> Option<Head> {
        self.lock().running.take()
    }

    pub fn finish(&self) {
        let mut inner = self.lock();
        if inner.phase == Phase::Open {
            inner.phase = Phase::Finishing;
        }
        self.changed.notify_all();
    }

    /// Cancels the running transcription and returns what was still waiting.
    pub fn close(&self) -> Vec<Lost> {
        let mut inner = self.lock();
        inner.phase = Phase::Closed;
        inner.load = None;
        inner.cancel.cancel();
        self.changed.notify_all();
        let mut lost: Vec<Lost> = std::mem::take(&mut inner.waiting)
            .into_values()
            .flatten()
            .map(|utterance| (utterance.head(), DropReason::Shutdown))
            .collect();
        inner.tell_waiting();
        lost.sort_by_key(|(head, _)| head.id.0);
        lost
    }

    pub fn set_options(&self, settings: &EngineSettings) {
        let mut inner = self.lock();
        inner.vocabulary = settings.vocabulary.clone();
        inner.keep_audio = settings.keep_audio;
        inner.max_wait = settings.max_wait;
        inner.double_check = settings.double_check;
    }

    pub fn set_loaded_model(&self, id: Option<String>, backend: Option<ModelBackend>) {
        let mut inner = self.lock();
        inner.loaded_model = id;
        inner.backend = backend;
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        let inner = self.lock();
        let now = Instant::now();
        let oldest = inner
            .waiting
            .values()
            .filter_map(|queue| queue.front())
            .map(|first| first.age(now))
            .max();
        EngineSnapshot {
            queue: QueueStatus {
                depth: u32::try_from(inner.depth()).unwrap_or(u32::MAX),
                oldest_wait_ms: oldest.map_or(0, crate::millis),
                dropped: inner.dropped,
            },
            loaded_model: inner.loaded_model.clone(),
            backend: inner.backend,
        }
    }
}
