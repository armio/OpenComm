//! A platform that does nothing and remembers what it was asked.

use opencomm_core::{
    events::AlertLevel,
    status::PermissionState,
    traits::{
        AlertTone, AppWindow, KeepAwake, Notification, Platform, PlatformError, SettingsPane,
        ToneCallback,
    },
};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

#[derive(Clone, Debug, PartialEq)]
pub enum PlatformCall {
    Notify(Notification),
    RequestAttention(AlertLevel),
    SetBadge(u32),
    SetKeepAwake(KeepAwake),
    RaiseWindow(AppWindow),
    SetAlwaysOnTop(AppWindow, bool),
    OpenSettings(SettingsPane),
    PlayAlertTone(AlertTone),
    OpenFolder(PathBuf),
}

/// Calls are kept until [`take_calls`](Self::take_calls), the newest 1000 of them.
#[derive(Default)]
pub struct NoopPlatform {
    calls: Mutex<Vec<PlatformCall>>,
}

impl NoopPlatform {
    pub fn take_calls(&self) -> Vec<PlatformCall> {
        std::mem::take(&mut self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn record(&self, call: PlatformCall) {
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        if calls.len() >= 1000 {
            calls.remove(0);
        }
        calls.push(call);
    }
}

impl Platform for NoopPlatform {
    fn notify(&self, notification: Notification) {
        self.record(PlatformCall::Notify(notification));
    }
    fn request_attention(&self, level: AlertLevel) {
        self.record(PlatformCall::RequestAttention(level));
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
        self.record(PlatformCall::PlayAlertTone(tone));
        if let Some(done) = done {
            done(Err(PlatformError::Unsupported));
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
        assert_eq!(platform.take_calls(), [PlatformCall::SetBadge(3)]);
        assert!(platform.take_calls().is_empty());
    }
}
