//! A platform that does nothing and remembers what it was asked.

use crate::alert::AlertPlayer;
use opencomm_core::{
    events::AlertLevel,
    status::PermissionState,
    traits::{
        AlertTone, AppWindow, KeepAwake, Notification, Platform, PlatformError, SettingsPane,
        ToneCallback,
    },
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

#[derive(Clone, Debug, PartialEq)]
pub enum PlatformCall {
    Notify(Notification),
    RequestAttention(AlertLevel),
    CancelAttention,
    SetBadge(u32),
    SetKeepAwake(KeepAwake),
    RaiseWindow(AppWindow),
    SetAlwaysOnTop(AppWindow, bool),
    OpenSettings(SettingsPane),
    PlayAlertTone(AlertTone),
    OpenFolder(PathBuf),
}

/// Calls are kept until [`take_calls`](Self::take_calls), the newest [`MAX_CALLS`] of them.
///
/// The default object is silent. With an [`AlertPlayer`] it plays alert tones, because those work
/// on every system.
#[derive(Default)]
pub struct NoopPlatform {
    calls: Mutex<VecDeque<PlatformCall>>,
    player: Option<AlertPlayer>,
}

const MAX_CALLS: usize = 1000;

impl NoopPlatform {
    pub fn with_alert_player(player: AlertPlayer) -> Self {
        Self {
            player: Some(player),
            ..Self::default()
        }
    }

    pub fn take_calls(&self) -> Vec<PlatformCall> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(PoisonError::into_inner)).into()
    }

    fn record(&self, call: PlatformCall) {
        match &call {
            // What people say on comms does not belong in the diagnostic log.
            PlatformCall::Notify(n) => tracing::debug!(tag = n.tag, "no-op platform: Notify"),
            call => tracing::debug!("no-op platform: {call:?}"),
        }
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        if calls.len() >= MAX_CALLS {
            calls.pop_front();
        }
        calls.push_back(call);
    }
}

impl Platform for NoopPlatform {
    fn notify(&self, notification: Notification) {
        self.record(PlatformCall::Notify(notification));
    }
    fn request_attention(&self, level: AlertLevel) {
        self.record(PlatformCall::RequestAttention(level));
    }
    fn cancel_attention(&self) {
        self.record(PlatformCall::CancelAttention);
    }
    fn set_badge(&self, unread: u32) {
        self.record(PlatformCall::SetBadge(unread));
    }
    fn set_keep_awake(&self, mode: KeepAwake) {
        self.record(PlatformCall::SetKeepAwake(mode));
    }
    fn raise_window(&self, window: AppWindow) {
        self.record(PlatformCall::RaiseWindow(window));
    }
    fn set_always_on_top(&self, window: AppWindow, on: bool) {
        self.record(PlatformCall::SetAlwaysOnTop(window, on));
    }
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
    fn open_settings(&self, pane: SettingsPane) {
        self.record(PlatformCall::OpenSettings(pane));
    }
    fn play_alert_tone(&self, tone: AlertTone, done: Option<ToneCallback>) {
        self.record(PlatformCall::PlayAlertTone(tone.clone()));
        match (&self.player, done) {
            (Some(player), done) => player.play(tone, done),
            (None, Some(done)) => done(Err(PlatformError::Unsupported)),
            (None, None) => {}
        }
    }
    fn open_folder(&self, path: &Path) {
        self.record(PlatformCall::OpenFolder(path.to_path_buf()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_recorded_once() {
        let platform = NoopPlatform::default();
        platform.set_badge(3);
        platform.cancel_attention();
        assert_eq!(
            platform.take_calls(),
            [PlatformCall::SetBadge(3), PlatformCall::CancelAttention]
        );
        assert!(platform.take_calls().is_empty());
    }

    #[test]
    fn only_the_newest_calls_are_kept() {
        let platform = NoopPlatform::default();
        for unread in 0..MAX_CALLS as u32 + 5 {
            platform.set_badge(unread);
        }
        let calls = platform.take_calls();
        assert_eq!(calls.len(), MAX_CALLS);
        assert_eq!(calls[0], PlatformCall::SetBadge(5));
    }

    #[test]
    fn callbacks_always_run() {
        let platform = NoopPlatform::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        let tone = AlertTone {
            level: AlertLevel::Normal,
            device: "auto".into(),
            volume: 1.0,
        };
        let tone_sender = sender.clone();
        platform.play_alert_tone(
            tone,
            Some(Box::new(move |r| {
                assert_eq!(r, Err(PlatformError::Unsupported));
                tone_sender.send(()).unwrap();
            })),
        );
        platform.request_microphone_permission(Box::new(move |state| {
            assert!(state.allows_use());
            sender.send(()).unwrap();
        }));
        assert_eq!(receiver.try_iter().count(), 2);
    }
}
