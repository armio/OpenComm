//! What is missing or broken, and the one tap that helps. Shown inside the main window: large while
//! the log is empty or when the user asks for it, as a short band above the log otherwise.

use super::{
    i18n::{self, Strings, Work, fill, megabytes, t},
    kit::{self, Btn, Tone, icon, row},
    state::{AppState, Confirm, Notice, Sheet, Tab},
    theme::{self, color, text},
};
use gpui::{
    App, Entity, FontWeight, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_kit_assets::IconName;
use opencomm_core::{
    api::{Folder, PermissionKind},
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
            let mut body = String::new();
            if let Some(issue) = state.issues.first() {
                body = match issue.line {
                    Some(line) => fill(
                        s.config_invalid_line,
                        &[&line.to_string(), issue.path.as_str()],
                    ),
                    None => fill(s.config_invalid_key, &[issue.path.as_str()]),
                };
            }
            if state.issues.len() > 1 {
                body.push(' ');
                body += &fill(
                    s.config_invalid_more,
                    &[&(state.issues.len() - 1).to_string()],
                );
            }
            for more in [s.config_invalid_body, s.config_restore_help] {
                body.push(' ');
                body += more;
            }
            let armed = state.is_armed(&Confirm::RestoreConfig);
            Content {
                icon: IconName::TriangleAlert,
                tint: theme::WARNING,
                title: s.config_invalid_title.into(),
                now: Some(s.config_invalid_now.into()),
                body: Some(body.into()),
                detail: state.issues.first().map(|i| i.message.clone().into()),
                progress: None,
                action: action(s.open_config_folder, Tone::Neutral, |state, cx| {
                    state.open_folder(Folder::Config, cx)
                }),
                // It replaces a file, so it takes two taps.
                other: if armed {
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
        Notice::DeviceLost => {
            let device = state
                .capture
                .device_name
                .clone()
                .or_else(|| state.config.input.device_name.clone())
                .unwrap_or_else(|| s.the_input.into());
            // Only one of them is about a cable, so the others must not send anybody to look for it.
            let (title, now) = match state.capture.failure {
                Some(DeviceFailure::NotConnected) => (s.device_gone_title, s.device_gone_now),
                Some(DeviceFailure::CannotOpen) => (s.device_closed_title, s.device_closed_now),
                Some(DeviceFailure::NoAudio) => (s.device_silent_title, s.device_silent_now),
                Some(DeviceFailure::DriverStuck) => (s.problem_driver_title, s.problem_driver_now),
                None => (s.device_lost_title, s.device_lost_now),
            };
            Content {
                icon: IconName::Unplug,
                tint: theme::WARNING,
                title: fill(title, &[&device]).into(),
                now: Some(now.into()),
                body: Some(format!("{now} {}", s.device_lost_body).into()),
                detail: reason(),
                progress: None,
                action: action(s.setup_input_action, Tone::Neutral, |state, cx| {
                    state.open(Sheet::Settings(Tab::Input), cx)
                }),
                other: None,
            }
        }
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
            let title = if wait >= 1000 {
                fill(s.problem_behind_title, &[&(wait / 1000).to_string()])
            } else {
                s.problem_behind_plain.into()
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

/// The most urgent notice in one line, with its color.
pub fn headline(state: &AppState, cx: &App) -> Option<(u32, SharedString)> {
    let first = state.notices().into_iter().next()?;
    let c = content(first, state, cx);
    Some((c.tint, c.title))
}

/// The most urgent notice in two or three words, for the smallest overlay.
pub fn short_headline(state: &AppState, cx: &App) -> Option<SharedString> {
    let s = t(cx);
    let short = match state.notices().into_iter().next()? {
        Notice::MicrophoneDenied | Notice::MicrophoneRestricted => s.short_microphone,
        Notice::ConfigInvalid => s.short_config,
        Notice::ChooseInput => s.short_input,
        Notice::DeviceLost => s.short_input_lost,
        Notice::ChooseChannels => s.short_channels,
        Notice::ModelMissing => s.short_model,
        Notice::ModelDownloading => s.short_downloading,
        Notice::ModelLoading => s.short_loading,
        Notice::ModelFailed => s.short_model_failed,
        Notice::Problem(kind) => match kind {
            ProblemKind::AudioDriver => s.short_driver,
            ProblemKind::InputDevice => s.short_input_lost,
            ProblemKind::Capture | ProblemKind::NoInputDevice | ProblemKind::NoChannels => {
                s.short_capture
            }
            ProblemKind::Log => s.short_log,
            ProblemKind::TranscriptionBehind if state.queue.oldest_wait_ms < 1000 => s.state_behind,
            ProblemKind::TranscriptionBehind => {
                let seconds = (state.queue.oldest_wait_ms / 1000).to_string();
                return Some(fill(s.short_behind, &[&seconds]).into());
            }
            ProblemKind::Model => s.short_model_failed,
            ProblemKind::ModelOnProcessor => s.short_slow_model,
            ProblemKind::Socket => s.short_socket,
            ProblemKind::Clips => s.short_clips,
            ProblemKind::TextFiles => s.short_text_files,
            ProblemKind::Sound => s.short_sound,
            ProblemKind::Download => s.short_download,
        },
    };
    Some(short.into())
}

/// What the input does now, for the bars of both windows.
pub fn capture_state(state: &AppState, s: &'static Strings) -> (u32, IconName, &'static str) {
    let capture = &state.capture;
    match capture.state {
        CaptureState::Stopped => (theme::MUTED_TEXT, IconName::MicOff, s.state_stopped),
        // Some devices need long. Nothing is wrong, so nothing looks urgent.
        CaptureState::Starting if capture.slow => (theme::SOFT_TEXT, IconName::Mic, s.state_slow),
        CaptureState::Starting => (theme::WARNING, IconName::Mic, s.state_starting),
        CaptureState::Running if state.is_behind() => {
            (theme::WARNING, IconName::ClockAlert, s.state_behind)
        }
        CaptureState::Running => (theme::ACCENT, IconName::Mic, s.state_running),
        CaptureState::Reconnecting => (theme::WARNING, IconName::Unplug, s.state_reconnecting),
    }
}

/// How much of a notice there is room for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    /// A card with everything.
    Large,
    /// A band above the log: the title, one sentence and the buttons.
    Band,
    /// The band without its buttons, which would push the words into so many lines that no room is
    /// left for the log. A tap opens the card, which has them.
    Words,
}

pub fn notice(
    kind: Notice,
    size: Size,
    state: &Entity<AppState>,
    cx: &App,
) -> impl IntoElement + use<> {
    let large = size == Size::Large;
    let c = content(kind, state.read(cx), cx);
    let name = match kind {
        Notice::Problem(kind) => format!("{kind:?}"),
        kind => format!("{kind:?}"),
    };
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
    let buttons: Vec<_> = [button("other", c.other), button("notice", c.action)]
        .into_iter()
        .flatten()
        .collect();
    let text_of_card = if large {
        c.body.or(c.now)
    } else {
        c.now.or(c.body)
    };
    let title = c.title.clone();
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
        )
        .children(
            c.progress
                .map(|part| div().pt_2().child(kit::progress(part))),
        );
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
                    .child(icon(c.icon, 40., tint))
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
                    .aria_label(format!("{title}. {}", t(cx).details))
                    .flex_1()
                    .min_w_0()
                    .gap_4()
                    .active(|s| s.bg(color(theme::PRESSED)))
                    .child(icon(c.icon, 28., tint))
                    .child(words)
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
