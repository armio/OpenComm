//! What is missing or broken, and the one tap that helps. Shown inside the main window: large while
//! the log is empty, as a band above the log otherwise.

use super::{
    i18n::{self, Strings, fill, megabytes, t},
    kit::{self, Btn, Tone, icon, row},
    state::{AppState, Notice, Sheet, Tab},
    theme::{self, color, text},
};
use gpui::{
    App, Entity, FontWeight, IntoElement, ParentElement as _, SharedString, Styled as _, div,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_kit_assets::IconName;
use opencomm_core::{
    api::{Folder, PermissionKind},
    status::ProblemKind,
};

type Act = Box<dyn Fn(&mut AppState, &mut gpui::Context<AppState>)>;

struct Content {
    icon: IconName,
    /// Color of the icon and the edge.
    tint: u32,
    title: SharedString,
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
    match notice {
        Notice::MicrophoneDenied => Content {
            icon: IconName::MicOff,
            tint: theme::DANGER,
            title: s.mic_denied_title.into(),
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
            body.push(' ');
            body += s.config_invalid_body;
            Content {
                icon: IconName::TriangleAlert,
                tint: theme::WARNING,
                title: s.config_invalid_title.into(),
                body: Some(body.into()),
                detail: state.issues.first().map(|i| i.message.clone().into()),
                progress: None,
                action: action(s.open_config_folder, Tone::Neutral, |state, cx| {
                    state.open_folder(Folder::Config, cx)
                }),
                other: None,
            }
        }
        Notice::ChooseInput => Content {
            icon: IconName::Cable,
            tint: theme::ACCENT,
            title: s.setup_input_title.into(),
            body: Some(s.setup_input_body.into()),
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
            Content {
                icon: IconName::Unplug,
                tint: theme::WARNING,
                title: fill(s.device_lost_title, &[&device]).into(),
                body: Some(s.device_lost_body.into()),
                detail: None,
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
            body: Some(s.setup_channels_body.into()),
            detail: None,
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
                body: error
                    .as_deref()
                    .and_then(|e| i18n::cause(e, s))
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
        ProblemKind::InputDevice | ProblemKind::Capture => red(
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
    // The exact text of the app, in English, is left out where the body says everything.
    let error = state.problem(kind).map(|p| p.error.message.as_str());
    let cause = error.and_then(|e| i18n::cause(e, s));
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

pub fn notice(
    kind: Notice,
    large: bool,
    state: &Entity<AppState>,
    cx: &App,
) -> impl IntoElement + use<> {
    let c = content(kind, state.read(cx), cx);
    let button = |id: &str, action: Option<(SharedString, Tone, Act)>| {
        action.map(|(label, tone, act)| {
            let state = state.clone();
            let name = match kind {
                Notice::Problem(kind) => format!("{kind:?}"),
                kind => format!("{kind:?}"),
            };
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
        .children(c.body.map(|body| {
            div()
                .text_size(text(if large { 18. } else { 15. }, cx))
                .line_height(relative(1.4))
                .text_color(color(theme::SOFT_TEXT))
                .child(body)
        }))
        .children(c.detail.map(|detail| {
            kit::muted(detail, cx).when(!large, |el| el.line_clamp(2).text_ellipsis())
        }))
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
            .py(px(10.))
            .bg(color(theme::SURFACE))
            .border_l_4()
            .border_color(tint)
            .child(icon(c.icon, 28., tint))
            .child(words)
            .children(buttons)
    }
}
