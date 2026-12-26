//! Adds up lost audio, so that a computer that is constantly too slow does not fill the log with a
//! marker for each second. Only logic: the caller passes the time and writes the markers.

use chrono::{DateTime, Utc};
use opencomm_core::model::LossCause;
use std::time::{Duration, Instant};

/// Between two markers of one cause.
const MARKER_GAP: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq)]
pub(super) struct Loss {
    pub cause: LossCause,
    pub lost_ms: u32,
    /// When the first loss in this sum began.
    pub at: DateTime<Utc>,
}

/// One sum for each cause, so that every marker has its true cause and length.
#[derive(Default)]
pub(super) struct Losses {
    waiting: Vec<Loss>,
    last_marker: Vec<(LossCause, Instant)>,
}

impl Losses {
    pub fn add(&mut self, cause: LossCause, lost_ms: u32, at: DateTime<Utc>) {
        match self.waiting.iter_mut().find(|loss| loss.cause == cause) {
            Some(loss) => {
                loss.lost_ms = loss.lost_ms.saturating_add(lost_ms);
                loss.at = loss.at.min(at);
            }
            None => self.waiting.push(Loss { cause, lost_ms, at }),
        }
    }

    fn ready_at(&self, cause: LossCause) -> Option<Instant> {
        let last = self.last_marker.iter().find(|(known, _)| *known == cause);
        last.map(|(_, at)| *at + MARKER_GAP)
    }

    /// The next marker to write now. The first loss of a cause does not wait. Call it until it
    /// returns `None`.
    pub fn due(&mut self, now: Instant) -> Option<Loss> {
        let ready = |loss: &Loss| self.ready_at(loss.cause).is_none_or(|at| now >= at);
        let at = self.waiting.iter().position(ready)?;
        let loss = self.waiting.remove(at);
        self.last_marker.retain(|(cause, _)| *cause != loss.cause);
        self.last_marker.push((loss.cause, now));
        Some(loss)
    }

    /// Everything that waits, for the end of the capture.
    pub fn rest(&mut self) -> Vec<Loss> {
        std::mem::take(&mut self.waiting)
    }

    /// When to call [`due`](Self::due) again.
    pub fn deadline(&self) -> Option<Instant> {
        let waiting = self.waiting.iter();
        waiting.filter_map(|loss| self.ready_at(loss.cause)).min()
    }
}

/// The English sentence for the log. The UI has its own texts.
pub(super) fn text(cause: LossCause) -> &'static str {
    match cause {
        LossCause::Overrun => "Audio was missed: the computer was too busy",
        LossCause::EngineBusy => "Audio was missed: the speech detection was too busy",
        LossCause::Paused => "Audio was missed: the device was paused",
        LossCause::Reopened => "Audio was missed: the device was opened again",
        LossCause::QueueFull => "Speech was missed: the transcription is too slow",
        LossCause::TooLate => {
            "Speech was missed: it waited too long, because the transcription is too slow"
        }
        LossCause::NoModel => "Speech was missed: no speech model is loaded",
        LossCause::EngineError => "Speech was heard, but the transcription failed",
        LossCause::Shutdown => "Speech was missed: the app was closed before it was transcribed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cause_has_its_own_sum_and_its_own_gap() {
        let (mut losses, start, at) = (Losses::default(), Instant::now(), Utc::now());
        let later = at + chrono::Duration::seconds(1);
        let loss = |cause, lost_ms, at| Loss { cause, lost_ms, at };
        losses.add(LossCause::Overrun, 100, at);
        losses.add(LossCause::Paused, 5000, later);
        assert_eq!(losses.due(start), Some(loss(LossCause::Overrun, 100, at)));
        assert_eq!(
            losses.due(start),
            Some(loss(LossCause::Paused, 5000, later))
        );
        assert_eq!(losses.due(start), None);
        assert_eq!(losses.deadline(), None);

        losses.add(LossCause::Overrun, 200, at);
        losses.add(LossCause::Overrun, 300, later);
        assert_eq!(losses.due(start + Duration::from_secs(9)), None);
        let next = losses.deadline().unwrap();
        assert_eq!(next, start + MARKER_GAP);
        // The time of the marker is the begin of the first loss.
        assert_eq!(losses.due(next), Some(loss(LossCause::Overrun, 500, at)));

        losses.add(LossCause::Overrun, 7, later);
        assert_eq!(losses.rest(), [loss(LossCause::Overrun, 7, later)]);
        assert_eq!(losses.deadline(), None);
    }
}
