//! macOS services through objc2.
//!
//! No sound may start here: notification sounds and the system beep use the system default output,
//! which may feed the PA. Tones go through [`AlertPlayer`].

use crate::alert::AlertPlayer;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::{
    MainThreadMarker,
    rc::{Retained, autoreleasepool},
    runtime::{Bool, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSApplication, NSRequestUserAttentionType, NSWindow, NSWindowCollectionBehavior, NSWindowLevel,
};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_foundation::{NSActivityOptions, NSBundle, NSError, NSInteger, NSProcessInfo, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent,
    UNNotificationRequest, UNNotificationSettings, UNUserNotificationCenter,
};
use opencomm_core::{
    BUNDLE_ID,
    events::AlertLevel,
    status::PermissionState,
    traits::{AlertTone, AppWindow, KeepAwake, Notification, Platform, SettingsPane, ToneCallback},
};
use std::{
    ffi::OsStr,
    path::Path,
    process::{Command, Stdio},
    ptr::NonNull,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `UNUserNotificationCenter` aborts the process outside an app bundle, so both conditions are
/// required before touching it. False under `cargo run` and `cargo test`.
pub fn is_bundled() -> bool {
    autoreleasepool(|_| {
        let bundle = NSBundle::mainBundle();
        bundle.bundleIdentifier().is_some() && bundle.bundlePath().to_string().ends_with(".app")
    })
}

pub struct MacPlatform {
    main: Arc<MainThread>,
    notifications: Notifications,
    keep_awake: Mutex<(KeepAwake, Option<Activity>)>,
    player: AlertPlayer,
}

impl MacPlatform {
    /// May be called before the GPUI main loop runs, on any thread.
    pub fn new(player: AlertPlayer) -> Self {
        Self {
            main: Arc::default(),
            notifications: Notifications::new(is_bundled()),
            keep_awake: Mutex::default(),
            player,
        }
    }
}

impl Platform for MacPlatform {
    fn notify(&self, notification: Notification) {
        self.notifications.send(Task::Show(notification));
    }

    fn request_attention(&self, level: AlertLevel) {
        self.main
            .update(|work| work.attention = work.attention.max(Some(level)));
    }

    fn set_badge(&self, unread: u32) {
        self.main.update(|work| work.badge = Some(unread));
    }

    fn set_keep_awake(&self, mode: KeepAwake) {
        let mut current = lock(&self.keep_awake);
        if current.0 != mode {
            // The new activity begins before the old one ends, so there is no gap.
            *current = (mode, Activity::begin(mode));
        }
    }

    fn raise_window(&self, window: AppWindow) {
        self.main.update(|work| work.window(window).raise = true);
    }

    fn set_always_on_top(&self, window: AppWindow, on: bool) {
        self.main
            .update(|work| work.window(window).always_on_top = Some(on));
    }

    fn microphone_permission(&self) -> PermissionState {
        microphone_permission()
    }

    fn request_microphone_permission(&self, done: Box<dyn FnOnce(PermissionState) + Send>) {
        let state = microphone_permission();
        // SAFETY: AVMediaTypeAudio is an immutable framework constant.
        let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
            return done(state);
        };
        if state != PermissionState::NotDetermined {
            return done(state);
        }
        let done = Mutex::new(Some(done));
        let handler = RcBlock::new(move |_granted: Bool| {
            let done = lock(&done).take();
            if let Some(done) = done {
                done(microphone_permission());
            }
        });
        // SAFETY: the media type is audio, which this method accepts. The handler may run on any
        // queue: it owns only a Send closure behind a mutex.
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &handler) };
    }

    fn notification_permission(&self) -> PermissionState {
        self.notifications.permission()
    }

    fn request_notification_permission(&self) {
        self.notifications.send(Task::RequestPermission);
    }

    fn open_settings(&self, pane: SettingsPane) {
        let url = match pane {
            SettingsPane::Microphone => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone".into()
            }
            SettingsPane::Notifications => format!(
                "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id={BUNDLE_ID}"
            ),
        };
        open(url.as_ref());
    }

    fn play_alert_tone(&self, tone: AlertTone, done: Option<ToneCallback>) {
        self.player.play(tone, done);
    }

    fn open_folder(&self, path: &Path) {
        // `open` would start a program or read a leading "-" as an option.
        if path.is_absolute() && path.is_dir() {
            open(path.as_os_str());
        } else {
            tracing::warn!("cannot open {}: not a folder", path.display());
        }
    }
}

/// Runs `/usr/bin/open` on its own thread, which also collects the exit status.
fn open(argument: &OsStr) {
    let argument = argument.to_owned();
    let thread = std::thread::Builder::new()
        .name("open".into())
        .spawn(move || {
            let status = Command::new("/usr/bin/open")
                .arg(&argument)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                Ok(status) if status.success() => {}
                Ok(status) => tracing::warn!("open {}: {status}", argument.display()),
                Err(error) => tracing::warn!("open {}: {error}", argument.display()),
            }
        });
    if let Err(error) = thread {
        tracing::warn!("cannot start a thread: {error}");
    }
}

pub fn set_worker_thread_priority() {
    // SAFETY: changes only the quality-of-service class of the calling thread.
    let status = unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0)
    };
    if status != 0 {
        tracing::warn!("cannot raise the priority of this thread: error {status}");
    }
}

fn microphone_permission() -> PermissionState {
    // SAFETY: AVMediaTypeAudio is an immutable framework constant.
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
        return PermissionState::NotApplicable;
    };
    // SAFETY: the media type is audio, which this method accepts.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) } {
        AVAuthorizationStatus::Authorized => PermissionState::Granted,
        AVAuthorizationStatus::Denied => PermissionState::Denied,
        AVAuthorizationStatus::Restricted => PermissionState::Restricted,
        _ => PermissionState::NotDetermined,
    }
}

// ---------- keep awake ----------

struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: the token is opaque and NSProcessInfo accepts it from any thread. GPUI relies on the same
// (gpui_platform_apple, dispatcher.rs).
unsafe impl Send for Activity {}

impl Activity {
    fn begin(mode: KeepAwake) -> Option<Self> {
        // UserInitiated rules out App Nap, idle system sleep, sudden and automatic termination.
        let options = match mode {
            KeepAwake::Off => return None,
            KeepAwake::System => NSActivityOptions::UserInitiated,
            KeepAwake::SystemAndDisplay => {
                NSActivityOptions::UserInitiated | NSActivityOptions::IdleDisplaySleepDisabled
            }
        };
        let reason = NSString::from_str("Listening to production comms");
        Some(autoreleasepool(|_| {
            Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason))
        }))
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        // SAFETY: the token came from beginActivityWithOptions and ends once.
        autoreleasepool(|_| unsafe { NSProcessInfo::processInfo().endActivity(&self.0) });
    }
}

// ---------- main thread ----------

/// Work for AppKit. One slot per kind, so calls that the main thread has not handled yet cannot
/// pile up, even when no main loop runs.
#[derive(Default)]
struct Work {
    scheduled: bool,
    badge: Option<u32>,
    attention: Option<AlertLevel>,
    main: WindowWork,
    overlay: WindowWork,
}

#[derive(Clone, Copy, Default)]
struct WindowWork {
    raise: bool,
    always_on_top: Option<bool>,
}

impl Work {
    fn window(&mut self, window: AppWindow) -> &mut WindowWork {
        match window {
            AppWindow::Main => &mut self.main,
            AppWindow::Overlay => &mut self.overlay,
        }
    }
}

#[derive(Default)]
struct MainThread {
    work: Mutex<Work>,
    /// The Dock bounce that goes on until the app is activated.
    critical_request: Mutex<Option<NSInteger>>,
}

impl MainThread {
    /// The main queue runs only inside the GPUI main loop. That gives two guarantees: GPUI has
    /// already registered its own NSApplication subclass, and none of its state is borrowed when
    /// AppKit calls back into it.
    fn update(self: &Arc<Self>, change: impl FnOnce(&mut Work)) {
        let mut work = lock(&self.work);
        change(&mut work);
        if !work.scheduled {
            work.scheduled = true;
            let this = self.clone();
            DispatchQueue::main().exec_async(move || this.run());
        }
    }

    fn run(&self) {
        let mut work = std::mem::take(&mut *lock(&self.work));
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::error!("the main queue does not run on the main thread");
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        if let Some(unread) = work.badge {
            let label = match unread {
                0 => None,
                1..=99 => Some(NSString::from_str(&unread.to_string())),
                _ => Some(NSString::from_str("99+")),
            };
            app.dockTile().setBadgeLabel(label.as_deref());
        }
        if let Some(level) = work.attention
            && !app.isActive()
        {
            self.bounce(&app, level);
        }
        for window in [AppWindow::Main, AppWindow::Overlay] {
            let work = *work.window(window);
            if !work.raise && work.always_on_top.is_none() {
                continue;
            }
            let Some(native) = find_window(&app, window) else {
                tracing::debug!("the window {:?} does not exist", window.title());
                continue;
            };
            if let Some(on) = work.always_on_top {
                set_always_on_top(&native, window, on);
            }
            // Restoring a minimized window would activate the app and take the keyboard focus.
            if work.raise && !native.isMiniaturized() {
                native.orderFrontRegardless();
            }
        }
    }

    fn bounce(&self, app: &NSApplication, level: AlertLevel) {
        match level {
            AlertLevel::Normal => {
                app.requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
            }
            AlertLevel::Keyword => {
                let mut request = lock(&self.critical_request);
                if let Some(old) = request.take() {
                    app.cancelUserAttentionRequest(old);
                }
                *request =
                    Some(app.requestUserAttention(NSRequestUserAttentionType::CriticalRequest));
            }
        }
    }
}

fn find_window(app: &NSApplication, window: AppWindow) -> Option<Retained<NSWindow>> {
    app.windows()
        .iter()
        .find(|native| native.title().to_string() == window.title())
}

/// `NSFloatingWindowLevel` and `NSPopUpMenuWindowLevel`: the values GPUI uses for its floating and
/// pop-up windows.
const FLOATING: NSWindowLevel = 3;
const POP_UP: NSWindowLevel = 101;
const NORMAL: NSWindowLevel = 0;

fn set_always_on_top(native: &NSWindow, window: AppWindow, on: bool) {
    native.setLevel(match (on, window) {
        (false, _) => NORMAL,
        (true, AppWindow::Main) => FLOATING,
        (true, AppWindow::Overlay) => POP_UP,
    });
    if window == AppWindow::Overlay {
        // Without this the overlay disappears behind a mixing app in full screen.
        let everywhere = NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary;
        let mut behavior = native.collectionBehavior();
        behavior.set(everywhere, on);
        native.setCollectionBehavior(behavior);
    }
}

// ---------- notifications ----------

enum Task {
    Show(Notification),
    RequestPermission,
    Refresh,
}

/// The state changes in System Settings without a message to the app.
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// Calls of the notification center can wait for a system service, so they run on their own thread.
struct Notifications {
    /// `None` when the app does not run from its bundle.
    commands: Option<SyncSender<Task>>,
    state: Arc<NotificationState>,
    last_refresh: Mutex<Option<Instant>>,
}

struct NotificationState {
    permission: Mutex<PermissionState>,
    prompt: Mutex<Prompt>,
}

#[derive(Default)]
struct Prompt {
    open: bool,
    /// Shown when the user allows notifications.
    waiting: Option<Notification>,
}

impl Notifications {
    fn new(bundled: bool) -> Self {
        let state = Arc::new(NotificationState {
            permission: Mutex::new(if bundled {
                PermissionState::NotDetermined
            } else {
                PermissionState::NotApplicable
            }),
            prompt: Mutex::default(),
        });
        let this = Self {
            commands: bundled.then(|| Self::spawn(state.clone())).flatten(),
            state,
            last_refresh: Mutex::default(),
        };
        if !bundled {
            tracing::info!("no notifications: the app does not run from its bundle");
        }
        this.permission();
        this
    }

    fn spawn(state: Arc<NotificationState>) -> Option<SyncSender<Task>> {
        let (sender, receiver) = sync_channel(64);
        let thread = std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                for command in receiver {
                    autoreleasepool(|_| state.handle(command));
                }
            });
        match thread {
            Ok(_) => Some(sender),
            Err(error) => {
                tracing::error!("no notifications, the thread did not start: {error}");
                None
            }
        }
    }

    fn send(&self, command: Task) {
        let Some(commands) = &self.commands else {
            return;
        };
        match commands.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => tracing::warn!("too many notifications, one was dropped"),
            Err(TrySendError::Disconnected(_)) => tracing::error!("no notification thread"),
        }
    }

    fn permission(&self) -> PermissionState {
        let mut last = lock(&self.last_refresh);
        if last.is_none_or(|at| at.elapsed() >= REFRESH_INTERVAL) {
            *last = Some(Instant::now());
            self.send(Task::Refresh);
        }
        *lock(&self.state.permission)
    }
}

/// Reached only from the thread of [`Notifications`], which exists only in a bundled app.
impl NotificationState {
    fn handle(self: &Arc<Self>, command: Task) {
        match command {
            Task::Show(notification) => {
                if *lock(&self.permission) == PermissionState::Granted {
                    post(&notification);
                } else {
                    // Asks the user once. When the answer is known, the system repeats it silently.
                    self.request(Some(notification));
                }
            }
            Task::RequestPermission => self.request(None),
            Task::Refresh => self.refresh(),
        }
    }

    fn request(self: &Arc<Self>, notification: Option<Notification>) {
        {
            let mut prompt = lock(&self.prompt);
            if notification.is_some() {
                prompt.waiting = notification;
            }
            if std::mem::replace(&mut prompt.open, true) {
                return;
            }
        }
        let this = self.clone();
        let done = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            // SAFETY: the error is null or valid during the callback.
            if let Some(error) = unsafe { error.as_ref() } {
                tracing::warn!("notification permission: {}", error.localizedDescription());
            }
            let waiting = {
                let mut prompt = lock(&this.prompt);
                prompt.open = false;
                prompt.waiting.take()
            };
            if granted.as_bool() {
                *lock(&this.permission) = PermissionState::Granted;
                if let Some(notification) = waiting {
                    post(&notification);
                }
            } else {
                // Refused, or an error left the question open: ask the system which.
                this.refresh();
            }
        });
        // No Sound option, see the top of this file. Badge, because the user's setting for badges
        // also covers the Dock label of an app that is registered for notifications.
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Badge,
                &done,
            );
    }

    fn refresh(self: &Arc<Self>) {
        let this = self.clone();
        let done = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: the settings object is valid during the callback.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            *lock(&this.permission) = match status {
                UNAuthorizationStatus::NotDetermined => PermissionState::NotDetermined,
                UNAuthorizationStatus::Denied => PermissionState::Denied,
                _ => PermissionState::Granted,
            };
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .getNotificationSettingsWithCompletionHandler(&done);
    }
}

fn post(notification: &Notification) {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&notification.title));
    if let Some(subtitle) = &notification.subtitle {
        content.setSubtitle(&NSString::from_str(subtitle));
    }
    content.setBody(&NSString::from_str(&notification.body));
    content.setThreadIdentifier(&NSString::from_str(&notification.group));
    // No setSound, see the top of this file.
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(&notification.tag),
        &content,
        None,
    );
    let done = RcBlock::new(|error: *mut NSError| {
        // SAFETY: the error is null or valid during the callback.
        if let Some(error) = unsafe { error.as_ref() } {
            tracing::warn!("notification not shown: {}", error.localizedDescription());
        }
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .addNotificationRequest_withCompletionHandler(&request, Some(&done));
}

/// These run on a Mac only, in CI. They cover what works without a bundle, a user and a main loop.
#[cfg(test)]
mod tests {
    use super::*;
    use opencomm_core::{
        api::DeviceList,
        traits::{AudioDevices, AudioError},
    };

    struct NoDevices;

    impl AudioDevices for NoDevices {
        fn list(&self) -> Result<DeviceList, AudioError> {
            Ok(DeviceList::default())
        }
    }

    fn platform() -> MacPlatform {
        MacPlatform::new(AlertPlayer::spawn(Arc::new(NoDevices)))
    }

    #[test]
    fn notifications_are_off_outside_a_bundle() {
        assert!(!is_bundled());
        let platform = platform();
        platform.request_notification_permission();
        platform.notify(Notification {
            tag: "1".into(),
            group: "comms".into(),
            title: "Director".into(),
            subtitle: None,
            body: "Stand by".into(),
        });
        assert_eq!(
            platform.notification_permission(),
            PermissionState::NotApplicable
        );
    }

    #[test]
    fn keep_awake_can_change_at_any_time() {
        let platform = platform();
        for mode in [
            KeepAwake::System,
            KeepAwake::SystemAndDisplay,
            KeepAwake::SystemAndDisplay,
            KeepAwake::Off,
            KeepAwake::Off,
        ] {
            platform.set_keep_awake(mode);
            let current = lock(&platform.keep_awake);
            assert_eq!(current.0, mode);
            assert_eq!(current.1.is_some(), mode != KeepAwake::Off);
        }
    }

    #[test]
    fn work_for_the_main_thread_is_merged_until_it_runs() {
        let platform = platform();
        for unread in 0..100 {
            platform.set_badge(unread);
        }
        platform.request_attention(AlertLevel::Keyword);
        platform.request_attention(AlertLevel::Normal);
        platform.raise_window(AppWindow::Main);
        platform.set_always_on_top(AppWindow::Overlay, true);
        let work = lock(&platform.main.work);
        assert!(work.scheduled);
        assert_eq!(work.badge, Some(99));
        assert_eq!(work.attention, Some(AlertLevel::Keyword));
        assert!(work.main.raise && !work.overlay.raise);
        assert_eq!(work.overlay.always_on_top, Some(true));
    }

    #[test]
    fn the_microphone_state_can_be_read() {
        platform().microphone_permission();
    }

    #[test]
    fn the_thread_priority_can_be_raised() {
        std::thread::spawn(|| {
            set_worker_thread_priority();
            let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
            let mut relative = 0;
            // SAFETY: both pointers are valid, and the thread asks about itself.
            let status = unsafe {
                libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative)
            };
            assert_eq!(status, 0);
            assert_eq!(
                class as u32,
                libc::qos_class_t::QOS_CLASS_USER_INITIATED as u32
            );
        })
        .join()
        .unwrap();
    }
}
