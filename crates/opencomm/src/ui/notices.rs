//! What is missing or broken, and the one tap that helps. Shown inside the main window: large while
//! the log is empty or when the user asks for it, as a short band above the log otherwise.

use super::{
    i18n::{self, Strings, Work, fill, megabytes, t},
    kit::{self, Btn, Tone, icon, row},
    state::{AppState, Confirm, Notice, Sheet, Tab},
    theme::{self, color, text},
};
use gpui::{
    App, Entity, FontWeight, HighlightStyle, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledText, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_kit_assets::IconName;
use opencomm_core::{
    api::{Folder, PermissionKind},
    config::ConfigIssue,
    status::{CaptureState, DeviceFailure, ProblemKind},
};

type Act = Box<dyn Fn(&mut AppState, &mut gpui::Context<AppState>)>;

struct Content {
    icon: IconName,
    /// Color of the icon and the edge.
    tint: u32,
    title: SharedString,
    /// What to do now, in one short sentence. The band shows nothing else under the title.
    now: Option<SharedString>,
    /// All of it, for the large card.
    body: Option<SharedString>,
    /// The exact words of the app or the system, which are English.
    detail: Option<SharedString>,
    progress: Option<f32>,
    action: Option<(SharedString, Tone, Act)>,
    /// A second way out, beside the main one.
    other: Option<(SharedString, Tone, Act)>,
}

fn action(
    label: impl Into<SharedString>,
    tone: Tone,
    act: impl Fn(&mut AppState, &mut gpui::Context<AppState>) + 'static,
) -> Option<(SharedString, Tone, Act)> {
    Some((label.into(), tone, Box::new(act)))
}

fn content(notice: Notice, state: &AppState, cx: &App) -> Content {
    let s = t(cx);
    let info = state.model_info();
    let id = state
        .model
        .as_ref()
        .map(|m| m.id.clone())
        .unwrap_or_default();
    let name = info.map_or_else(|| id.clone(), |m| m.name.clone());
    // The exact words of the audio system about the input.
    let reason = || state.capture.reason.clone().map(SharedString::from);
    match notice {
        Notice::MicrophoneDenied => Content {
            icon: IconName::MicOff,
            tint: theme::DANGER,
            title: s.mic_denied_title.into(),
            now: Some(s.mic_denied_now.into()),
            body: Some(s.mic_denied_body.into()),
            detail: None,
            progress: None,
            action: action(s.open_system_settings, Tone::Primary, |state, cx| {
                state.request_permission(PermissionKind::Microphone, cx)
            }),
            other: None,
        },
        Notice::MicrophoneRestricted => Content {
            icon: IconName::MicOff,
            tint: theme::DANGER,
            title: s.mic_denied_title.into(),
            now: Some(s.mic_restricted_now.into()),
            body: Some(s.mic_restricted_body.into()),
            detail: None,
            progress: None,
            action: None,
            other: None,
        },
        Notice::ConfigInvalid => {
            let mut body = issues_in_words(&state.issues, s);
            // Built-in settings are nothing to restore: that would only replace the user's own file.
            let restorable = !state.only_defaults;
            let more: &[&str] = if restorable {
                &[s.config_invalid_body, s.config_restore_help]
            } else {
                &[s.config_defaults_body]
            };
            for more in more {
                if !body.is_empty() {
                    body.push(' ');
                }
                body += more;
            }
            let now = if restorable {
                s.config_invalid_now.into()
            } else {
                match state.issues.first().and_then(|issue| issue.line) {
                    Some(line) => fill(s.config_defaults_line, &[&line.to_string()]).into(),
                    None => s.config_defaults_now.into(),
                }
            };
            let armed = state.is_armed(&Confirm::RestoreConfig);
            Content {
                icon: IconName::TriangleAlert,
                tint: theme::WARNING,
                title: s.config_invalid_title.into(),
                now: Some(now),
                body: Some(body.into()),
                detail: state.issues.first().map(|i| i.message.clone().into()),
                progress: None,
                action: action(s.open_config_folder, Tone::Neutral, |state, cx| {
                    state.open_folder(Folder::Config, cx)
                }),
                // It replaces a file, so it takes two taps.
                other: if !restorable {
                    None
                } else if armed {
                    action(s.config_restore_confirm, Tone::Danger, |state, cx| {
                        state.restore_config(cx)
                    })
                } else {
                    action(s.config_restore, Tone::Neutral, |state, cx| {
                        state.restore_config(cx)
                    })
                },
            }
        }
        // The show is not in danger, so it has no color of a warning.
        Notice::ConfigUnused => {
            let what = issues_in_words(&state.unused, s);
            let exact: Vec<_> = state.unused.iter().take(4).map(|i| i.to_string()).collect();
            Content {
                icon: IconName::FileText,
                tint: theme::SOFT_TEXT,
                title: s.config_unused_title.into(),
                body: Some(format!("{what} {}", s.config_unused_body).into()),
                now: Some(what.into()),
                detail: Some(exact.join("\n").into()),
                progress: None,
                action: action(s.open_config_folder, Tone::Neutral, |state, cx| {
                    state.open_folder(Folder::Config, cx)
                }),
                other: action(s.hide, Tone::Neutral, |state, cx| state.hide_unused(cx)),
            }
        }
        Notice::ChooseInput => Content {
            icon: IconName::Cable,
            tint: theme::ACCENT,
            title: s.setup_input_title.into(),
            now: Some(s.setup_input_now.into()),
            body: Some(s.setup_input_body.into()),
            detail: reason(),
            progress: None,
            action: action(s.setup_input_action, Tone::Primary, |state, cx| {
                state.open(Sheet::Settings(Tab::Input), cx)
            }),
            other: None,
        },
        Notice::NoInput => Content {
            icon: IconName::MicOff,
            tint: theme::WARNING,
            title: s.no_input_title.into(),
            now: Some(s.setup_input_now.into()),
            body: Some(s.setup_input_body.into()),
            // The title says the same as the reason.
            detail: None,
            progress: None,
            action: action(s.setup_input_action, Tone::Primary, |state, cx| {
                state.open(Sheet::Settings(Tab::Input), cx)
            }),
            other: None,
        },
        Notice::DeviceLost => {
            let device = state
                .capture
                .device_name
                .clone()
                .or_else(|| state.config.input.device_name.clone())
                .unwrap_or_else(|| s.the_input.into());
            // Only one of them is about a cable, so the others must not send anybody to look for it.
            // And only one of them is about another program: the system said so.
            let (title, now, more) = match state.capture.failure {
                Some(DeviceFailure::NotConnected) if state.config.input.device_name_shared => {
                    (s.device_gone_title, s.device_twin_now, s.device_lost_body)
                }
                Some(DeviceFailure::NotConnected) => {
                    (s.device_gone_title, s.device_gone_now, s.device_lost_body)
                }
                // It waits for a decision, and nothing else helps.
                Some(DeviceFailure::Ambiguous) => (
                    s.device_ambiguous_title,
                    s.device_ambiguous_now,
                    s.device_never_other,
                ),
                Some(DeviceFailure::InUse) => {
                    (s.device_in_use_title, s.device_in_use_now, s.device_waits)
                }
                Some(DeviceFailure::CannotOpen) => (
                    s.device_closed_title,
                    s.device_closed_now,
                    s.device_never_other,
                ),
                Some(DeviceFailure::NoAudio) => (
                    s.device_silent_title,
                    s.device_silent_now,
                    s.device_lost_body,
                ),
                Some(DeviceFailure::DriverStuck) => (
                    s.problem_driver_title,
                    s.problem_driver_now,
                    s.device_lost_body,
                ),
                None => (s.device_lost_title, s.device_lost_now, s.device_lost_body),
            };
            let choice = state.capture.failure == Some(DeviceFailure::Ambiguous);
            let tone = if choice { Tone::Primary } else { Tone::Neutral };
            Content {
                icon: IconName::Unplug,
                tint: theme::WARNING,
                title: fill(title, &[&device]).into(),
                now: Some(now.into()),
                body: Some(format!("{now} {more}").into()),
                detail: reason(),
                progress: None,
                action: action(s.setup_input_action, tone, |state, cx| {
                    state.open(Sheet::Settings(Tab::Input), cx)
                }),
                other: None,
            }
        }
        Notice::NoChannelOn => Content {
            icon: IconName::TriangleAlert,
            tint: theme::WARNING,
            title: s.no_channel_title.into(),
            now: Some(s.no_channel_now.into()),
            body: Some(s.no_channel_now.into()),
            detail: None,
            progress: None,
            action: action(s.open_channels, Tone::Primary, |state, cx| {
                state.open(Sheet::Settings(Tab::Input), cx)
            }),
            other: None,
        },
        Notice::ChooseChannels => Content {
            icon: IconName::ListPlus,
            tint: theme::ACCENT,
            title: s.setup_channels_title.into(),
            now: Some(s.setup_channels_now.into()),
            body: Some(s.setup_channels_body.into()),
            detail: reason(),
            progress: None,
            action: action(s.add_channels, Tone::Primary, |state, cx| {
                state.open(Sheet::Settings(Tab::Input), cx)
            }),
            other: None,
        },
        Notice::ModelMissing => {
            let size = info.map_or_else(String::new, |m| megabytes(m.size_bytes));
            let mut body = fill(s.model_missing_body, &[&name, &size]);
            if let Some(better) = state.models.iter().find(|m| m.recommended && !m.active) {
                body.push(' ');
                body += &fill(s.recommended_is, &[&better.name]);
            }
            Content {
                icon: IconName::Download,
                tint: theme::ACCENT,
                title: s.model_missing_title.into(),
                now: Some(s.model_missing_now.into()),
                body: Some(body.into()),
                detail: None,
                progress: None,
                action: action(fill(s.download_size, &[&size]), Tone::Primary, {
                    move |state, cx| state.download(id.clone(), cx)
                }),
                other: action(s.other_models, Tone::Neutral, |state, cx| {
                    state.open(Sheet::Settings(Tab::Transcription), cx)
                }),
            }
        }
        Notice::ModelDownloading => {
            let part = state
                .model
                .as_ref()
                .and_then(|m| m.progress)
                .unwrap_or_default();
            let size = info.map_or(0, |m| m.size_bytes);
            Content {
                icon: IconName::Download,
                tint: theme::ACCENT,
                title: s.model_downloading_title.into(),
                now: None,
                body: Some(
                    format!(
                        "{name}: {} / {}",
                        megabytes((size as f64 * f64::from(part)) as u64),
                        megabytes(size)
                    )
                    .into(),
                ),
                detail: None,
                progress: Some(part),
                action: action(s.cancel, Tone::Neutral, move |state, cx| {
                    state.cancel_download(id.clone(), cx)
                }),
                other: None,
            }
        }
        Notice::ModelLoading => Content {
            icon: IconName::Cpu,
            tint: theme::MUTED_TEXT,
            title: s.model_loading_title.into(),
            now: Some(s.model_loading_now.into()),
            body: Some(s.model_loading_body.into()),
            detail: None,
            progress: None,
            action: None,
            other: None,
        },
        Notice::ModelFailed | Notice::Problem(ProblemKind::Model) => {
            let failed = state.model.as_ref().and_then(|m| m.error.clone());
            let error = failed.or_else(|| {
                let problem = state.problem(ProblemKind::Model);
                problem.map(|p| p.error.message.clone())
            });
            Content {
                icon: IconName::TriangleAlert,
                tint: theme::DANGER,
                title: s.model_failed_title.into(),
                now: Some(s.model_failed_now.into()),
                body: error
                    .as_deref()
                    .and_then(|e| i18n::cause(e, Work::Download, s))
                    .map(Into::into),
                detail: error.map(Into::into),
                progress: None,
                // It continues a download, checks the file, and loads the model again.
                action: action(s.try_again, Tone::Primary, move |state, cx| {
                    state.download(id.clone(), cx)
                }),
                other: choose_model(s.choose_model),
            }
        }
        Notice::Problem(kind) => problem(kind, state, s),
    }
}

/// Where the first of them is in the file, and how many more there are.
fn issues_in_words(issues: &[ConfigIssue], s: &Strings) -> String {
    let Some(first) = issues.first() else {
        return String::new();
    };
    // "." is the whole document, for example after a syntax error. That is no place to look at.
    let path = Some(first.path.as_str()).filter(|path| *path != ".");
    let mut words = match (first.line, path) {
        (Some(line), Some(path)) => fill(s.config_invalid_line, &[&line.to_string(), path]),
        (Some(line), None) => fill(s.config_invalid_at, &[&line.to_string()]),
        (None, Some(path)) => fill(s.config_invalid_key, &[path]),
        (None, None) => String::new(),
    };
    if issues.len() > 1 {
        if !words.is_empty() {
            words.push(' ');
        }
        words += &fill(s.config_invalid_more, &[&(issues.len() - 1).to_string()]);
    }
    words
}

fn choose_model(label: &'static str) -> Option<(SharedString, Tone, Act)> {
    action(label, Tone::Neutral, |state, cx| {
        state.open(Sheet::Settings(Tab::Transcription), cx)
    })
}

/// A lasting problem that the backend reports.
fn problem(kind: ProblemKind, state: &AppState, s: &'static Strings) -> Content {
    let choose_input = || {
        action(s.setup_input_action, Tone::Neutral, |state, cx| {
            state.open(Sheet::Settings(Tab::Input), cx)
        })
    };
    let red =
        |name, title: &str, body: String, action| (name, theme::DANGER, title.into(), body, action);
    let yellow = |name, title: &str, body: &str, action| {
        (name, theme::WARNING, title.into(), body.to_owned(), action)
    };
    let (name, tint, title, body, act): (_, _, SharedString, _, _) = match kind {
        ProblemKind::AudioDriver => red(
            IconName::Unplug,
            s.problem_driver_title,
            s.problem_driver_body.into(),
            None,
        ),
        // It has a notice of its own.
        ProblemKind::InputDevice
        | ProblemKind::Capture
        | ProblemKind::NoInputDevice
        | ProblemKind::NoChannels => red(
            IconName::MicOff,
            s.problem_capture_title,
            s.problem_capture_body.into(),
            choose_input(),
        ),
        ProblemKind::Log => {
            let folder = state.paths.sessions.display().to_string();
            red(
                IconName::TriangleAlert,
                s.problem_log_title,
                fill(s.problem_log_body, &[&folder]),
                action(s.open_folder, Tone::Neutral, |state, cx| {
                    state.open_folder(Folder::Sessions, cx)
                }),
            )
        }
        ProblemKind::TextFiles => yellow(
            IconName::TriangleAlert,
            s.problem_text_files_title,
            s.problem_text_files_body,
            action(s.open_folder, Tone::Neutral, |state, cx| {
                state.open_folder(Folder::Sessions, cx)
            }),
        ),
        ProblemKind::TranscriptionBehind => {
            let wait = state.queue.oldest_wait_ms;
            let (late, plain) = if state.is_dropping() {
                (s.problem_behind_losing, s.problem_behind_losing_plain)
            } else {
                (s.problem_behind_title, s.problem_behind_plain)
            };
            let title = if wait >= 1000 {
                fill(late, &[&(wait / 1000).to_string()])
            } else {
                plain.into()
            };
            let limit = state.config.transcription.max_wait_s.to_string();
            let mut body = fill(s.problem_behind_body, &[&limit]);
            if state.queue.dropped > 0 {
                body.push(' ');
                body += &fill(s.problem_behind_lost, &[&state.queue.dropped.to_string()]);
            }
            red(
                IconName::ClockAlert,
                &title,
                body,
                choose_model(s.choose_model),
            )
        }
        ProblemKind::ModelOnProcessor | ProblemKind::Model => yellow(
            IconName::Cpu,
            s.problem_processor_title,
            s.problem_processor_body,
            choose_model(s.choose_model),
        ),
        ProblemKind::Socket => yellow(
            IconName::Unplug,
            s.problem_socket_title,
            s.problem_socket_body,
            None,
        ),
        ProblemKind::Clips => yellow(
            IconName::TriangleAlert,
            s.problem_clips_title,
            s.problem_clips_body,
            None,
        ),
        ProblemKind::Sound => yellow(
            IconName::BellOff,
            s.problem_sound_title,
            s.problem_sound_body,
            action(s.sound_output, Tone::Neutral, |state, cx| {
                state.open(Sheet::Settings(Tab::Alerts), cx)
            }),
        ),
        ProblemKind::Download => yellow(
            IconName::Download,
            s.problem_download_title,
            s.problem_download_body,
            choose_model(s.settings),
        ),
    };
    let now = match kind {
        ProblemKind::AudioDriver => s.problem_driver_now,
        ProblemKind::InputDevice
        | ProblemKind::Capture
        | ProblemKind::NoInputDevice
        | ProblemKind::NoChannels => s.problem_capture_now,
        ProblemKind::Log => s.problem_log_now,
        ProblemKind::TextFiles => s.problem_text_files_now,
        ProblemKind::TranscriptionBehind => s.problem_behind_now,
        ProblemKind::ModelOnProcessor | ProblemKind::Model => s.problem_processor_now,
        ProblemKind::Socket => s.problem_socket_now,
        ProblemKind::Clips => s.problem_clips_now,
        ProblemKind::Sound => s.problem_sound_now,
        ProblemKind::Download => s.problem_download_now,
    };
    // The exact text of the app, in English, is left out where the body says everything.
    let reason = match kind {
        ProblemKind::Capture => state.capture.reason.as_deref(),
        _ => None,
    };
    let error = reason.or_else(|| state.problem(kind).map(|p| p.error.message.as_str()));
    let work = match kind {
        ProblemKind::Download | ProblemKind::Model => Work::Download,
        _ => Work::Other,
    };
    let cause = error.and_then(|e| i18n::cause(e, work, s));
    let body = match cause {
        Some(cause) => format!("{cause} {body}"),
        None => body,
    };
    let exact = !matches!(
        kind,
        ProblemKind::TranscriptionBehind | ProblemKind::ModelOnProcessor | ProblemKind::Log
    );
    Content {
        icon: name,
        tint,
        title,
        now: Some(now.into()),
        body: Some(body.into()),
        detail: error.filter(|_| exact).map(|e| e.to_owned().into()),
        progress: None,
        action: act,
        other: Notice::Problem(kind)
            .can_hide()
            .then(|| {
                action(s.hide, Tone::Neutral, move |state, cx| {
                    state.hide_problem(kind, cx)
                })
            })
            .flatten(),
    }
}

/// The title alone, for a list of several.
pub fn title(notice: Notice, state: &AppState, cx: &App) -> SharedString {
    content(notice, state, cx).title
}

/// Everything that a notice says.
#[cfg(test)]
pub fn words(notice: Notice, state: &AppState, cx: &App) -> String {
    let c = content(notice, state, cx);
    let all = [Some(c.title), c.now, c.body, c.detail];
    let all: Vec<_> = all.into_iter().flatten().map(String::from).collect();
    all.join(" ")
}

/// What the bar of the floating window says.
#[derive(Debug)]
pub struct Headline {
    pub tint: u32,
    pub text: SharedString,
    /// A notice took the place of the capture state.
    pub wrong: bool,
    /// The title of the most urgent notice that did not. It has only a mark.
    pub mark: Option<SharedString>,
}

/// The capture state, or the most urgent notice that takes its place: see [`Notice::weight`]. `short`
/// is for a window with room for two or three words.
pub fn headline(state: &AppState, short: bool, cx: &App) -> Headline {
    let s = t(cx);
    let notices = state.notices();
    if let Some(first) = notices.iter().find(|n| state.replaces_state(**n)) {
        let c = content(*first, state, cx);
        let text = short_title(*first, state, s)
            .filter(|_| short)
            .map_or(c.title, Into::into);
        return Headline {
            // A next step of the setup is green. Here it means that no text comes, and from a
            // distance green looks like "Listening".
            tint: if c.tint == theme::ACCENT {
                theme::WARNING
            } else {
                c.tint
            },
            text,
            wrong: true,
            mark: None,
        };
    }
    let (tint, _, label) = capture_state(state, s);
    let seconds = state.queue.oldest_wait_ms / 1000;
    let late = state.capture.state == CaptureState::Running && state.is_behind();
    let text = match (late && seconds > 0, short) {
        (true, true) => fill(s.short_behind, &[&seconds.to_string()]).into(),
        (true, false) => fill(s.state_late_by, &[&seconds.to_string()]).into(),
        (false, _) => label.into(),
    };
    // The state itself says that the text is late.
    let told = |n: &&Notice| !(late && **n == Notice::Problem(ProblemKind::TranscriptionBehind));
    let mark = notices.iter().find(told);
    Headline {
        tint,
        text,
        wrong: false,
        mark: mark.map(|n| content(*n, state, cx).title),
    }
}

/// In two or three words, for the smallest overlay. Only what can take the place of the capture state
/// has such a text.
fn short_title(notice: Notice, state: &AppState, s: &'static Strings) -> Option<&'static str> {
    Some(match notice {
        Notice::MicrophoneDenied | Notice::MicrophoneRestricted => s.short_microphone,
        Notice::NoInput => s.short_input,
        Notice::DeviceLost => match state.capture.failure {
            Some(DeviceFailure::Ambiguous) => s.short_ambiguous,
            Some(DeviceFailure::InUse) => s.short_in_use,
            Some(DeviceFailure::CannotOpen) => s.short_capture,
            Some(DeviceFailure::NoAudio) => s.short_silent,
            Some(DeviceFailure::DriverStuck) => s.short_driver,
            Some(DeviceFailure::NotConnected) | None => s.short_input_lost,
        },
        Notice::NoChannelOn => s.short_no_channel,
        Notice::ModelMissing => s.short_model,
        Notice::ModelDownloading => s.short_downloading,
        Notice::ModelFailed | Notice::Problem(ProblemKind::Model) => s.short_model_failed,
        Notice::Problem(ProblemKind::AudioDriver) => s.short_driver,
        Notice::Problem(ProblemKind::Capture) => s.short_capture,
        Notice::Problem(ProblemKind::Log) => s.short_log,
        Notice::Problem(ProblemKind::TranscriptionBehind) => s.short_losing,
        _ => return None,
    })
}

/// What the input does now, for the bars of both windows.
pub fn capture_state(state: &AppState, s: &'static Strings) -> (u32, IconName, &'static str) {
    let capture = &state.capture;
    match capture.state {
        CaptureState::Stopped => (theme::MUTED_TEXT, IconName::MicOff, s.state_stopped),
        // Some devices need long. Nothing is wrong, so nothing looks urgent.
        CaptureState::Starting if capture.slow => (theme::SOFT_TEXT, IconName::Mic, s.state_slow),
        CaptureState::Starting => (theme::WARNING, IconName::Mic, s.state_starting),
        // It listens to nothing, which must not look like everything is well.
        CaptureState::Running if state.is_deaf() => {
            (theme::WARNING, IconName::TriangleAlert, s.state_no_channel)
        }
        CaptureState::Running if state.is_behind() => {
            (theme::WARNING, IconName::ClockAlert, s.state_behind)
        }
        CaptureState::Running => (theme::ACCENT, IconName::Mic, s.state_running),
        CaptureState::Reconnecting => (theme::WARNING, IconName::Unplug, s.state_reconnecting),
    }
}

/// The end of the ids of its targets.
pub fn name(notice: Notice) -> String {
    match notice {
        Notice::Problem(kind) => format!("{kind:?}"),
        kind => format!("{kind:?}"),
    }
}

/// How much of a notice there is room for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// A card with everything.
    Large,
    /// The same card in a low window: the buttons come before the words, so that nobody has to
    /// scroll to find them.
    LowCard,
    /// A band above the log: the title, one sentence and the buttons.
    Band,
    /// The band without its buttons, which would push the words into so many lines that no room is
    /// left for the log. A tap opens the card, which has them. Two lines at most.
    Words,
}

/// `more` is the number of other notices that only this band tells about.
pub fn notice(
    kind: Notice,
    size: Size,
    more: usize,
    state: &Entity<AppState>,
    cx: &App,
) -> impl IntoElement + use<> {
    let large = matches!(size, Size::Large | Size::LowCard);
    let c = content(kind, state.read(cx), cx);
    let name = name(kind);
    let button = |id: &str, action: Option<(SharedString, Tone, Act)>| {
        action.map(|(label, tone, act)| {
            let state = state.clone();
            Btn::new(format!("{id}-{name}"))
                .label(label)
                .tone(tone)
                .big()
                .on_tap(move |_, _, cx| state.update(cx, |state, cx| act(state, cx)))
        })
    };
    let mut buttons: Vec<_> = [button("other", c.other), button("notice", c.action)]
        .into_iter()
        .flatten()
        .collect();
    let first = if size == Size::LowCard {
        std::mem::take(&mut buttons)
    } else {
        Vec::new()
    };
    let text_of_card = if large {
        c.body.or(c.now)
    } else {
        c.now.or(c.body)
    };
    let title = c.title.clone();
    // The title and the sentence share their lines where each line is one less of the log.
    let packed = (size == Size::Words).then(|| {
        let all = match &text_of_card {
            Some(now) => format!("{}. {now}", title.trim_end_matches('.')),
            None => title.to_string(),
        };
        let bold = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        div()
            .line_clamp(2)
            .text_ellipsis()
            .text_size(text(17., cx))
            .line_height(relative(1.25))
            .child(StyledText::new(all).with_highlights([(0..title.len(), bold)]))
    });
    let words = kit::column()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_size(text(if large { 24. } else { 18. }, cx))
                .line_height(relative(1.25))
                .font_weight(FontWeight::BOLD)
                .child(c.title),
        )
        .when(!first.is_empty(), |el| {
            el.child(row().py_2().flex_wrap().gap(kit::GAP).children(first))
        })
        .children(text_of_card.map(|body| {
            div()
                .text_size(text(if large { 18. } else { 17. }, cx))
                .line_height(relative(if large { 1.4 } else { 1.25 }))
                .text_color(color(if large { theme::SOFT_TEXT } else { theme::TEXT }))
                .child(body)
        }))
        .children(
            c.detail
                .filter(|_| large)
                .map(|detail| kit::muted(detail, cx)),
        );
    let words = match packed {
        Some(packed) => kit::column().flex_1().min_w_0().child(packed),
        None => words,
    }
    .children(
        c.progress
            .map(|part| div().pt_2().child(kit::progress(part))),
    );
    let count = (more > 0).then(|| fill(t(cx).more_count, &[&more.to_string()]));
    let tint = color(c.tint);
    if large {
        kit::column()
            .w_full()
            .max_w(px(680.))
            .p_5()
            .gap_4()
            .rounded(px(14.))
            .bg(color(theme::CARD))
            .border_1()
            .border_color(color(theme::BORDER))
            .child(
                row()
                    .items_start()
                    .gap_4()
                    .child(icon(
                        c.icon,
                        if size == Size::LowCard { 32. } else { 40. },
                        tint,
                    ))
                    .child(words),
            )
            .when(!buttons.is_empty(), |el| {
                el.child(row().justify_end().gap(kit::GAP).children(buttons))
            })
    } else {
        row()
            .w_full()
            .flex_shrink_0()
            .gap_4()
            .px_4()
            .py(kit::GAP)
            .bg(color(theme::SURFACE))
            .border_l_4()
            .border_color(tint)
            .child(
                // The words open everything that is known about it.
                kit::target(format!("details-{name}"), kit::TARGET)
                    .role(Role::Button)
                    .aria_label(match &count {
                        Some(count) => format!("{title}. {count}. {}", t(cx).details),
                        None => format!("{title}. {}", t(cx).details),
                    })
                    .flex_1()
                    .min_w_0()
                    .gap_4()
                    .active(|s| s.bg(color(theme::PRESSED)))
                    .child(icon(c.icon, 28., tint))
                    .child(words)
                    .children(count.map(|count| {
                        div()
                            .debug_selector(|| "more-count".into())
                            .flex_shrink_0()
                            .px_2()
                            .rounded_full()
                            .bg(color(theme::CARD))
                            .text_size(text(16., cx))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(count)
                    }))
                    .child(icon(IconName::ChevronRight, 24., color(theme::SOFT_TEXT)))
                    .on_click({
                        let state = state.clone();
                        move |_, _, cx| {
                            state.update(cx, |state, cx| state.show_all_notices(true, cx))
                        }
                    }),
            )
            .when(size == Size::Band, |el| el.children(buttons))
    }
}
