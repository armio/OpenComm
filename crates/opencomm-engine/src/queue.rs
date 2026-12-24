//! The queue between segmentation and transcription, shared by all channels, oldest first.

use chrono::{DateTime, Utc};
use opencomm_core::{
    events::DropReason,
    model::{ChannelIndex, UtteranceId},
    status::QueueStatus,
    traits::{CancelToken, EngineSnapshot, ModelSpec, TranscribeOptions},
};
use std::{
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
    pub samples: Vec<f32>,
    pub queued_at: Instant,
    /// Time between the end of the speech and `queued_at`.
    pub delay_before: Duration,
}

pub enum Work {
    Transcribe {
        utterance: Utterance,
        options: TranscribeOptions,
        keep_audio: bool,
    },
    Load(ModelSpec),
}

enum Job {
    Utterance(Utterance),
    Load(ModelSpec),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    /// Live audio: never wait, lose the oldest.
    DropOldest,
    /// Files: the producer waits, nothing is lost.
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
    jobs: VecDeque<Job>,
    phase: Phase,
    dropped: u64,
    running: CancelToken,
    loaded_model: Option<String>,
    vocabulary: Vec<String>,
    keep_audio: bool,
}

impl Inner {
    fn waiting(&self) -> impl Iterator<Item = &Utterance> {
        self.jobs.iter().filter_map(|job| match job {
            Job::Utterance(utterance) => Some(utterance),
            Job::Load(_) => None,
        })
    }
}

pub struct Queue {
    inner: Mutex<Inner>,
    changed: Condvar,
    capacity: usize,
    overflow: Overflow,
}

impl Queue {
    pub fn new(capacity: usize, overflow: Overflow) -> Self {
        Self {
            inner: Mutex::new(Inner {
                jobs: VecDeque::new(),
                phase: Phase::Open,
                dropped: 0,
                running: CancelToken::default(),
                loaded_model: None,
                vocabulary: Vec::new(),
                keep_audio: false,
            }),
            changed: Condvar::new(),
            capacity,
            overflow,
        }
    }

    /// No code that can panic runs under the lock, so a poisoned one is still consistent.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the utterance that is lost, if any: the oldest one when the queue is full, or this
    /// one when the queue is closed.
    pub fn push(&self, utterance: Utterance) -> Option<(Utterance, DropReason)> {
        let mut inner = self.lock();
        while self.overflow == Overflow::Wait
            && inner.phase == Phase::Open
            && inner.waiting().count() >= self.capacity
        {
            inner = self
                .changed
                .wait(inner)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if inner.phase == Phase::Closed {
            return Some((utterance, DropReason::Cancelled));
        }
        let mut lost = None;
        if inner.waiting().count() >= self.capacity
            && let Some(oldest) = inner
                .jobs
                .iter()
                .position(|job| matches!(job, Job::Utterance(_)))
            && let Some(Job::Utterance(oldest)) = inner.jobs.remove(oldest)
        {
            inner.dropped += 1;
            lost = Some((oldest, DropReason::QueueFull));
        }
        inner.jobs.push_back(Job::Utterance(utterance));
        self.changed.notify_all();
        lost
    }

    pub fn load(&self, spec: ModelSpec) {
        let mut inner = self.lock();
        if inner.phase != Phase::Closed {
            inner.jobs.push_back(Job::Load(spec));
            self.changed.notify_all();
        }
    }

    /// Waits for work. `None` when there will be no more.
    pub fn next(&self) -> Option<Work> {
        let mut inner = self.lock();
        loop {
            if inner.phase == Phase::Closed {
                return None;
            }
            if let Some(job) = inner.jobs.pop_front() {
                self.changed.notify_all();
                return Some(match job {
                    Job::Load(spec) => Work::Load(spec),
                    Job::Utterance(utterance) => {
                        // Under the lock, so `close` always reaches the running transcription.
                        inner.running = CancelToken::default();
                        Work::Transcribe {
                            utterance,
                            options: TranscribeOptions {
                                vocabulary: inner.vocabulary.clone(),
                                cancel: inner.running.clone(),
                            },
                            keep_audio: inner.keep_audio,
                        }
                    }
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

    pub fn finish(&self) {
        let mut inner = self.lock();
        if inner.phase == Phase::Open {
            inner.phase = Phase::Finishing;
        }
        self.changed.notify_all();
    }

    /// Cancels the running transcription and returns what was still waiting.
    pub fn close(&self) -> Vec<Utterance> {
        let mut inner = self.lock();
        inner.phase = Phase::Closed;
        inner.running.cancel();
        self.changed.notify_all();
        std::mem::take(&mut inner.jobs)
            .into_iter()
            .filter_map(|job| match job {
                Job::Utterance(utterance) => Some(utterance),
                Job::Load(_) => None,
            })
            .collect()
    }

    pub fn set_options(&self, vocabulary: Vec<String>, keep_audio: bool) {
        let mut inner = self.lock();
        inner.vocabulary = vocabulary;
        inner.keep_audio = keep_audio;
    }

    pub fn set_loaded_model(&self, id: Option<String>) {
        self.lock().loaded_model = id;
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        let inner = self.lock();
        let oldest = inner.waiting().next().map(|u| u.queued_at.elapsed());
        EngineSnapshot {
            queue: QueueStatus {
                depth: u32::try_from(inner.waiting().count()).unwrap_or(u32::MAX),
                oldest_wait_ms: oldest.map_or(0, crate::millis),
                dropped: inner.dropped,
            },
            loaded_model: inner.loaded_model.clone(),
        }
    }
}
