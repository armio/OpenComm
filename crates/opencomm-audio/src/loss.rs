//! Adds up lost audio and tells the app, at most once per interval.

use chrono::{DateTime, Utc};
use opencomm_core::{
    events::{CaptureEvent, EventSink},
    model::LossCause,
};
use std::time::{Duration, Instant};

pub struct LossSum {
    cause: LossCause,
    every: Duration,
    /// Microseconds that no event told yet.
    lost: u64,
    /// When the first loss in the sum began.
    at: Option<DateTime<Utc>>,
    last_event: Option<Instant>,
}

impl LossSum {
    pub fn new(cause: LossCause, every: Duration) -> Self {
        Self {
            cause,
            every,
            lost: 0,
            at: None,
            last_event: None,
        }
    }

    pub fn add(&mut self, micros: u64, at: DateTime<Utc>) {
        if micros > 0 {
            self.lost += micros;
            self.at.get_or_insert(at);
        }
    }

    pub fn is_due(&self) -> bool {
        self.last_event.is_none_or(|at| at.elapsed() >= self.every)
    }

    /// `last` sends the rest without waiting for the interval, because the stream ends.
    pub fn report(&mut self, events: &EventSink<CaptureEvent>, last: bool) {
        let Some(at) = self.at.filter(|_| last || self.is_due()) else {
            return;
        };
        // What is less than a millisecond stays for the next event.
        let ms = if last {
            self.lost.div_ceil(1000)
        } else {
            self.lost / 1000
        };
        if ms == 0 {
            return;
        }
        self.lost = self.lost.saturating_sub(ms * 1000);
        self.at = (self.lost > 0).then(Utc::now);
        self.last_event = Some(Instant::now());
        events(CaptureEvent::AudioLost {
            cause: self.cause,
            lost_ms: u32::try_from(ms).unwrap_or(u32::MAX),
            at,
        });
    }
}

/// Length of `frames` at `rate` frames per second.
pub fn micros(frames: u64, rate: u32) -> u64 {
    (u128::from(frames) * 1_000_000 / u128::from(rate.max(1))) as u64
}
