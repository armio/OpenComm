//! Decides when a notification, a tone or a Dock bounce may happen, so that a burst of messages
//! does not become a burst of banners. Only logic: the caller passes the time and does the work.

use opencomm_core::{events::AlertLevel, model::ChannelIndex, traits::Notification};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// Between two normal banners of one channel.
const CHANNEL_GAP: Duration = Duration::from_secs(3);
/// Between two normal banners of any channels.
const BANNER_GAP: Duration = Duration::from_secs(1);
/// Between a normal tone and any tone before it. The same for the Dock.
const NORMAL_NOISE_GAP: Duration = Duration::from_secs(2);
const KEYWORD_NOISE_GAP: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Slot {
    shown: Option<Instant>,
    /// Only the newest waits: it replaces the banner of the ones before it anyway.
    waiting: Option<Notification>,
}

#[derive(Default)]
pub(super) struct Throttle {
    channels: BTreeMap<ChannelIndex, Slot>,
    last_banner: Option<Instant>,
    last_noise: Option<Instant>,
    last_keyword_noise: Option<Instant>,
}

fn passed(since: Option<Instant>, gap: Duration, now: Instant) -> bool {
    since.is_none_or(|t| now.saturating_duration_since(t) >= gap)
}

impl Throttle {
    /// Keeps the banner of a normal message until [`due`](Self::due) returns it. Banners for
    /// keywords do not come here: they are shown at once.
    pub fn queue(&mut self, channel: ChannelIndex, notification: Notification) {
        self.channels.entry(channel).or_default().waiting = Some(notification);
    }

    /// The next banner to show now. Call it until it returns `None`.
    pub fn due(&mut self, now: Instant) -> Option<Notification> {
        if !passed(self.last_banner, BANNER_GAP, now) {
            return None;
        }
        // The channel that was shown longest ago goes first, so a busy one cannot hide the others.
        let slot = self
            .channels
            .values_mut()
            .filter(|s| s.waiting.is_some() && passed(s.shown, CHANNEL_GAP, now))
            .min_by_key(|s| s.shown)?;
        slot.shown = Some(now);
        self.last_banner = Some(now);
        slot.waiting.take()
    }

    /// When to call [`due`](Self::due) again.
    pub fn deadline(&self) -> Option<Instant> {
        let channel = self
            .channels
            .values()
            .filter(|s| s.waiting.is_some())
            .map(|s| s.shown.map(|t| t + CHANNEL_GAP))
            .min()?;
        channel.max(self.last_banner.map(|t| t + BANNER_GAP))
    }

    /// The user looked at the log or muted the alerts.
    pub fn forget_waiting(&mut self) {
        for slot in self.channels.values_mut() {
            slot.waiting = None;
        }
    }

    /// Whether a tone and a Dock bounce of this level may happen now.
    pub fn allow_noise(&mut self, level: AlertLevel, now: Instant) -> bool {
        let allowed = match level {
            AlertLevel::Normal => passed(self.last_noise, NORMAL_NOISE_GAP, now),
            AlertLevel::Keyword => passed(self.last_keyword_noise, KEYWORD_NOISE_GAP, now),
        };
        if allowed {
            self.last_noise = Some(now);
            if level == AlertLevel::Keyword {
                self.last_keyword_noise = Some(now);
            }
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(n: u16) -> ChannelIndex {
        ChannelIndex::new(n).unwrap()
    }

    fn banner(body: &str) -> Notification {
        Notification {
            tag: String::new(),
            group: String::new(),
            title: String::new(),
            subtitle: None,
            body: body.into(),
        }
    }

    #[test]
    fn a_burst_shows_the_first_and_the_newest_banner() {
        let (mut throttle, start) = (Throttle::default(), Instant::now());
        let mut shown = Vec::new();
        for i in 0..10 {
            throttle.queue(channel(1), banner(&i.to_string()));
            shown.extend(throttle.due(start + Duration::from_millis(i * 100)));
        }
        assert_eq!(shown.len(), 1);
        let deadline = throttle.deadline().unwrap();
        assert_eq!(deadline, start + CHANNEL_GAP);
        assert_eq!(throttle.due(deadline).unwrap().body, "9");
        assert_eq!(throttle.deadline(), None);
        assert_eq!(throttle.due(deadline + CHANNEL_GAP), None);
    }

    #[test]
    fn channels_take_turns() {
        let (mut throttle, start) = (Throttle::default(), Instant::now());
        for n in 1..=3 {
            throttle.queue(channel(n), banner(&n.to_string()));
        }
        assert_eq!(throttle.due(start).unwrap().body, "1");
        assert_eq!(throttle.due(start), None);
        throttle.queue(channel(1), banner("1 again"));
        assert_eq!(throttle.deadline(), Some(start + BANNER_GAP));
        assert_eq!(throttle.due(start + BANNER_GAP).unwrap().body, "2");
        assert_eq!(throttle.due(start + BANNER_GAP * 2).unwrap().body, "3");
        assert_eq!(throttle.due(start + CHANNEL_GAP).unwrap().body, "1 again");
        throttle.queue(channel(2), banner("2 again"));
        throttle.forget_waiting();
        assert_eq!(throttle.deadline(), None);
    }

    #[test]
    fn a_keyword_is_heard_right_after_a_normal_tone() {
        let (mut throttle, start) = (Throttle::default(), Instant::now());
        assert!(throttle.allow_noise(AlertLevel::Normal, start));
        assert!(!throttle.allow_noise(AlertLevel::Normal, start + Duration::from_secs(1)));
        assert!(throttle.allow_noise(AlertLevel::Keyword, start + Duration::from_secs(1)));
        assert!(!throttle.allow_noise(AlertLevel::Keyword, start + Duration::from_millis(1500)));
        assert!(!throttle.allow_noise(AlertLevel::Normal, start + Duration::from_millis(2500)));
        assert!(throttle.allow_noise(AlertLevel::Normal, start + Duration::from_secs(3)));
    }
}
