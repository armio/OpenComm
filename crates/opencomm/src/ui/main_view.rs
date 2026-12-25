//! The main window: bar, channel strip, log, status line, and the sheets over them.

use super::{
    channel::ChannelView,
    chat::ChatView,
    i18n::{self, fill, t},
    kit::{self, Btn, Tone, icon, row},
    notices::{self, notice},
    pan::{PanState, pannable},
    settings::SettingsView,
    state::{AppState, Confirm, MAX_BANDS, Notice, Sheet, UiEvent},
    strip::Strip,
    theme::{self, color, text},
};
use gpui::{
    Animation, AnimationExt as _, AnyElement, AnyView, AppContext as _, Context, Entity,
    FocusHandle, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Role, StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription, Task,
    Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_kit_assets::IconName;
use opencomm_core::{
    config::McpAccess,
    events::AlertLevel,
    status::{CaptureState, McpHttpState, ModelState, ProblemKind},
};
use std::time::Duration;

const FLASH_FADE: f32 = 300.;
/// A status line as wide as this, at the normal text size, has room for the session.
const ROOMY: f32 = 740.;

/// The colored frame around the window on an alert. Its own entity, so that its animation renders
/// nothing else.
#[derive(Default)]
pub struct Flash {
    number: u64,
    pub current: Option<AlertLevel>,
    clear: Option<Task<()>>,
}

impl Flash {
    fn hold(level: AlertLevel) -> u64 {
        match level {
            AlertLevel::Normal => 900,
            AlertLevel::Keyword => 3_000,
        }
    }

    fn show(&mut self, level: AlertLevel, cx: &mut Context<Self>) {
        // The next plain message must not cut a keyword alert short.
        if level == AlertLevel::Normal && self.current == Some(AlertLevel::Keyword) {
            return;
        }
        // A new number is a new element, which starts the animation again.
        self.number += 1;
        self.current = Some(level);
        self.clear = Some(cx.spawn(async move |this, cx| {
            let hold = Duration::from_millis(Self::hold(level));
            cx.background_executor().timer(hold).await;
            let _ = this.update(cx, |this, cx| {
                this.current = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for Flash {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let number = self.number;
        // Animations end at once when the system asks for less motion. The alert must still show.
        let still = cx.reduce_motion();
        div().size_full().children(self.current.map(|level| {
            let hold = Self::hold(level);
            let tint = match level {
                AlertLevel::Normal => theme::ACCENT,
                AlertLevel::Keyword => theme::WARNING,
            };
            let frame = div().size_full();
            let frame = match level {
                AlertLevel::Normal => frame.border_4(),
                AlertLevel::Keyword => frame.border_8(),
            };
            if still {
                return frame.border_color(color(tint)).into_any_element();
            }
            frame
                .with_animation(
                    ("flash", number),
                    Animation::new(Duration::from_millis(hold)).with_max_fps(20.),
                    move |el, done| {
                        let left = (1. - done) * hold as f32 / FLASH_FADE;
                        el.border_color(color(tint).opacity(left.min(1.)))
                    },
                )
                .into_any_element()
        }))
    }
}

/// Seconds of delay for the status line. While text waits, the last message tells nothing: then it is
/// the number of the band.
pub fn shown_delay(behind: bool, latency_ms: Option<u32>, oldest_wait_ms: u32) -> Option<String> {
    if behind {
        (oldest_wait_ms >= 1000).then(|| (oldest_wait_ms / 1000).to_string())
    } else {
        latency_ms.map(|ms| format!("{:.1}", f64::from(ms) / 1000.))
    }
}

/// Model, queue, session and agents. Its own entity because of the running clock.
struct StatusLine {
    state: Entity<AppState>,
    _tick: Task<()>,
    _subscription: Subscription,
}

impl StatusLine {
    fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            _tick: tick,
            _subscription: cx.observe(&state, |_, _, cx| cx.notify()),
            state,
        }
    }
}

impl Render for StatusLine {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let state = self.state.read(cx);
        let wide = window.viewport_size().width > theme::text(1000., cx);
        let part = |tint: u32, content: String| {
            row()
                .flex_shrink_0()
                .gap_2()
                .child(div().size(px(10.)).rounded_full().bg(color(tint)))
                .child(content)
        };
        let behind = state.is_behind();
        // Only a Mac with Apple Silicon expects the graphics processor.
        let slow = state.problem(ProblemKind::ModelOnProcessor).is_some();
        let model = state.model.as_ref().map(|model| {
            let percent = format!("{:.0}", model.progress.unwrap_or_default() * 100.);
            let (tint, label) = match model.state {
                ModelState::Ready if behind || slow => (theme::WARNING, s.model_ready.to_owned()),
                ModelState::Ready => (theme::ACCENT, s.model_ready.to_owned()),
                ModelState::Loading => (theme::WARNING, s.model_loading.into()),
                ModelState::Downloading => (theme::WARNING, fill(s.model_downloading, &[&percent])),
                ModelState::Downloaded => (theme::MUTED_TEXT, s.model_downloaded.into()),
                ModelState::NotDownloaded => (theme::DANGER, s.model_not_downloaded.into()),
                ModelState::Failed => (theme::DANGER, s.model_failed.into()),
            };
            part(tint, fill(s.status_model, &[&label]))
        });
        // Another model downloading matters too, because it takes network and disk.
        let other = state
            .models
            .iter()
            .find(|m| !m.active && m.state == ModelState::Downloading)
            .map(|m| {
                let percent = format!("{:.0}", m.progress.unwrap_or_default() * 100.);
                format!("{}: {}", m.name, fill(s.model_downloading, &[&percent]))
            });
        let mut work = fill(s.status_queue, &[&state.queue.depth.to_string()]);
        let wait = state.queue.oldest_wait_ms;
        if let Some(seconds) = shown_delay(behind, state.latency_ms, wait) {
            work += "  ·  ";
            work += &fill(s.status_latency, &[&seconds]);
        }
        // A narrow window has no room for all of it. The session is in the settings too.
        let roomy = window.viewport_size().width > theme::text(ROOMY, cx);
        let session = state.session.as_ref().filter(|_| roomy).map(|session| {
            let elapsed = i18n::elapsed(session.started_at);
            let title = (!session.title.is_empty()).then(|| format!("{}  ·", session.title));
            (title, elapsed)
        });
        let (tint, agents) = match state.mcp.state {
            McpHttpState::Disabled => (theme::MUTED_TEXT, s.status_agents_off),
            McpHttpState::PortBusy => (theme::DANGER, s.status_agents_busy),
            McpHttpState::Error => (theme::DANGER, s.status_agents_error),
            McpHttpState::Listening => match state.config.mcp.access {
                McpAccess::Full => (theme::WARNING, s.status_agents_on),
                McpAccess::ReadOnly => (theme::ACCENT, s.status_agents_read),
            },
        };
        row()
            .size_full()
            .px_4()
            .gap_5()
            .bg(color(theme::CARD))
            .border_t_1()
            .border_color(color(theme::BORDER))
            .text_size(text(15., cx))
            .text_color(color(theme::SOFT_TEXT))
            .font_features(theme::tabular())
            .whitespace_nowrap()
            .overflow_hidden()
            .children(model)
            .child(
                div()
                    .flex_shrink_0()
                    .when(behind, |el| {
                        el.font_weight(FontWeight::BOLD)
                            .text_color(color(theme::WARNING))
                    })
                    .child(work),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color(theme::MUTED_TEXT))
                    .children(other.filter(|_| wide)),
            )
            .children(session.map(|(title, elapsed)| {
                // The time stays whole when the title has to give way.
                row()
                    .debug_selector(|| "status-session".into())
                    .min_w_0()
                    .gap_2()
                    .children(title.map(|title| div().min_w_0().truncate().child(title)))
                    .child(div().flex_shrink_0().child(elapsed))
            }))
            .child(part(tint, agents.into()).debug_selector(|| "status-agents".into()))
    }
}

pub struct MainView {
    state: Entity<AppState>,
    strip: Entity<Strip>,
    pub chat: Entity<ChatView>,
    status: Entity<StatusLine>,
    pub flash: Entity<Flash>,
    /// The view inside the open sheet.
    sheet: Option<(Sheet, AnyView)>,
    /// The channel inside the open sheet, which can hold a name that is not saved yet.
    channel: Option<Entity<ChannelView>>,
    /// The same for the settings.
    settings: Option<Entity<SettingsView>>,
    setup_pan: PanState,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl MainView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = this.update(cx, |this, cx| this.settle(cx));
            true
        });
        let subscriptions = vec![
            cx.observe_in(&state, window, |this, _, window, cx| {
                this.follow_sheet(window, cx);
                cx.notify();
            }),
            cx.observe(&state.read(cx).log.clone(), |_, _, cx| cx.notify()),
            cx.subscribe(&state, |this, _, event, cx| {
                if let UiEvent::Alert(alert) = event
                    && this.state.read(cx).config.alerts.visual
                {
                    let level = alert.level;
                    this.flash.update(cx, |flash, cx| flash.show(level, cx));
                }
            }),
        ];
        let mut this = Self {
            strip: cx.new(|cx| Strip::new(state.clone(), cx)),
            chat: cx.new(|cx| ChatView::new(state.clone(), window, cx)),
            status: cx.new(|cx| StatusLine::new(state.clone(), cx)),
            flash: cx.new(|_| Flash::default()),
            state,
            sheet: None,
            channel: None,
            settings: None,
            setup_pan: PanState::default(),
            focus,
            _subscriptions: subscriptions,
        };
        this.follow_sheet(window, cx);
        this
    }

    /// Saves what is typed and not saved, before the window goes away.
    pub fn settle(&mut self, cx: &mut Context<Self>) {
        if let Some(channel) = self.channel.take() {
            channel.update(cx, |channel, cx| channel.save_name(cx));
        }
        if let Some(settings) = self.settings.take() {
            settings.update(cx, |settings, cx| settings.settle(cx));
        }
    }

    /// Creates the view of a sheet when it opens and drops it when it closes.
    fn follow_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.state.read(cx).sheet;
        let current = self.sheet.as_ref().map(|(sheet, _)| *sheet);
        if wanted == current {
            return;
        }
        // However the sheet was closed: what was typed is meant. Another tab keeps it.
        if !matches!(
            (wanted, current),
            (Some(Sheet::Settings(_)), Some(Sheet::Settings(_)))
        ) {
            self.settle(cx);
        }
        let state = self.state.clone();
        self.sheet = match (wanted, self.sheet.take()) {
            (None, _) => {
                // A text field of the sheet may have had the focus.
                self.focus.focus(window, cx);
                None
            }
            // Another tab keeps the texts typed so far.
            (Some(sheet @ Sheet::Settings(_)), Some((Sheet::Settings(_), view))) => {
                Some((sheet, view))
            }
            (Some(sheet @ Sheet::Settings(_)), _) => {
                let view = cx.new(|cx| SettingsView::new(state, window, cx));
                self.settings = Some(view.clone());
                Some((sheet, view.into()))
            }
            (Some(sheet @ Sheet::Channel(channel, _)), _) => {
                let view = cx.new(|cx| ChannelView::new(state, channel, window, cx));
                self.channel = Some(view.clone());
                Some((sheet, view.into()))
            }
        };
    }

    fn capture_button(&self, narrow: bool, cx: &mut Context<Self>) -> Btn {
        let s = t(cx);
        let state = self.state.read(cx);
        let button = Btn::new("capture");
        let button = if narrow {
            button.stacked().width(theme::text(112., cx))
        } else {
            button.big().width(px(188.))
        };
        let button = if !state.capture.state.is_active() {
            // Without an input the notice below has the next step.
            let ready = state.has_input();
            button
                .tone(if ready { Tone::Primary } else { Tone::Neutral })
                .icon(IconName::Play)
                .label(s.start)
        } else if state.is_armed(&Confirm::StopCapture) {
            button
                .tone(Tone::Danger)
                .icon(IconName::Square)
                .label(s.stop_confirm)
        } else {
            button.icon(IconName::Square).label(s.stop)
        };
        button.on_tap(cx.listener(|this, _, _, cx| {
            this.state.update(cx, |state, cx| state.toggle_capture(cx));
        }))
    }

    fn bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let state = self.state.read(cx);
        let (tint, name, label) = notices::capture_state(state, s);
        let capture = &state.capture;
        let device = match (&capture.device_name, &state.config.input.device) {
            // The capture goes on naming an input that was taken away.
            _ if !state.has_input() => s.no_input_device.into(),
            (Some(name), _) | (None, Some(name)) => name.clone(),
            (None, None) if capture.device.is_some() => capture.device.clone().unwrap_or_default(),
            (None, None) => s.no_input_device.into(),
        };
        let mut format = None;
        if let (Some(rate), Some(channels)) = (capture.sample_rate_hz, capture.device_channels) {
            format = Some(fill(
                s.device_format,
                &[&i18n::kilohertz(rate), &channels.to_string()],
            ));
        } else if capture.state == CaptureState::Starting && capture.slow {
            format = Some(s.slow_help.into());
        }
        let muted = state.config.alerts.muted;
        let overlay = state.config.ui.compact_overlay;
        let scale = theme::clamp_scale(state.config.ui.font_scale);
        let narrow = window.viewport_size().width < theme::text(900., cx);
        // The Display tab has the text size too.
        let tight = window.viewport_size().width < theme::text(760., cx);
        let width = theme::text(if narrow { 98. } else { 118. }, cx);
        let button = |id: &'static str| Btn::new(id).stacked().width(width);
        row()
            .flex_shrink_0()
            .w_full()
            .items_stretch()
            .p_3()
            .when(state.needs_room(window.viewport_size(), cx), |el| el.py_2())
            .gap(kit::GAP)
            .bg(color(theme::CARD))
            .border_b_1()
            .border_color(color(theme::BORDER))
            .child(self.capture_button(narrow, cx))
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .gap_3()
                    .children((!narrow).then(|| icon(name, 28., color(tint))))
                    .child(
                        kit::column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(text(if narrow { 16. } else { 18. }, cx))
                                    .line_height(relative(1.2))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(color(tint))
                                    .child(label),
                            )
                            // The name and the format each have their line: together they are cut.
                            .children([Some(device), format].into_iter().flatten().map(|line| {
                                div()
                                    .truncate()
                                    .text_size(text(15., cx))
                                    .line_height(relative(1.2))
                                    .text_color(color(theme::SOFT_TEXT))
                                    .child(line)
                            })),
                    ),
            )
            .child(
                button("mute")
                    .icon(if muted {
                        IconName::BellOff
                    } else {
                        IconName::Bell
                    })
                    // One line in every size: a second one makes the whole bar higher.
                    .label(match (muted, narrow) {
                        (true, _) => s.alerts_muted,
                        (false, true) => s.mute_short,
                        (false, false) => s.mute_alerts,
                    })
                    .tone(if muted { Tone::Warning } else { Tone::Neutral })
                    .on_tap(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |state, cx| state.toggle_muted(cx));
                    })),
            )
            .children((!tight).then(|| {
                Btn::new("text-smaller")
                    .icon(IconName::AArrowDown)
                    .name(s.text_smaller)
                    .big()
                    .disabled(scale <= theme::MIN_SCALE)
                    .on_tap(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |state, cx| state.change_text_size(-1., cx));
                    }))
            }))
            .children((!tight).then(|| {
                Btn::new("text-bigger")
                    .icon(IconName::AArrowUp)
                    .name(s.text_bigger)
                    .big()
                    .disabled(scale >= theme::MAX_SCALE)
                    .on_tap(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |state, cx| state.change_text_size(1., cx));
                    }))
            }))
            .child(
                button("overlay")
                    .icon(IconName::PictureInPicture2)
                    .label(s.overlay)
                    .selected(overlay)
                    .on_tap(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |state, cx| state.toggle_overlay(cx));
                    })),
            )
            .child(
                button("settings")
                    .icon(IconName::Settings)
                    .label(s.settings)
                    .on_tap(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |state, cx| {
                            state.open(Sheet::Settings(super::state::Tab::Input), cx)
                        });
                    })),
            )
    }

    /// Opens and closes the list of all problems, so that several of them leave room for the log.
    fn more(&self, rest: &[Notice], all: bool, cx: &mut Context<Self>) -> AnyElement {
        let s = t(cx);
        let label = if all {
            s.fewer_problems.to_owned()
        } else {
            let state = self.state.read(cx);
            let titles: Vec<_> = rest
                .iter()
                .map(|kind| notices::title(*kind, state, cx).to_string())
                .collect();
            fill(
                s.more_problems,
                &[&rest.len().to_string(), &titles.join(" · ")],
            )
        };
        div()
            .flex_shrink_0()
            .w_full()
            .p(kit::GAP)
            // The band above has its own distance, and the row belongs to it.
            .when(!all, |el| el.pt_0().bg(color(theme::SURFACE)))
            .child(
                kit::target("more-problems", kit::TARGET)
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .w_full()
                    .px_3()
                    .gap_3()
                    .bg(color(theme::CARD))
                    .active(|s| s.bg(color(theme::PRESSED)))
                    .text_size(text(15., cx))
                    .child(icon(
                        if all {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        },
                        24.,
                        color(theme::TEXT),
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |state, cx| state.show_all_notices(!all, cx));
                    })),
            )
            .into_any_element()
    }

    fn setup(&self, notices: &[Notice], low: bool, cx: &mut Context<Self>) -> AnyElement {
        let card = if low {
            notices::Size::LowCard
        } else {
            notices::Size::Large
        };
        let cards = notices
            .iter()
            .map(|kind| notice(*kind, card, 0, &self.state, cx).into_any_element());
        let list = div().id("setup").size_full().overflow_y_scroll().child(
            kit::column()
                .w_full()
                .min_h_full()
                .items_center()
                .justify_center()
                .gap_4()
                .map(|el| if low { el.p_3() } else { el.p_5() })
                .children(cards),
        );
        div()
            .flex_1()
            .min_h_0()
            .child(pannable(&self.setup_pan, list))
            .into_any_element()
    }

    fn sheet(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (sheet, view) = self.sheet.as_ref()?;
        let s = t(cx);
        let state = self.state.read(cx);
        let (title, back) = match sheet {
            Sheet::Settings(_) => (s.settings.to_owned(), false),
            Sheet::Channel(channel, from) => (
                state.config.channel(*channel).map_or_else(
                    || fill(s.channel_n, &[&channel.to_string()]),
                    |c| c.name.clone(),
                ),
                from.is_some(),
            ),
        };
        let whole = window.viewport_size().width;
        // Wide enough for six tabs; a narrow window keeps a strip of the log visible.
        let width = theme::text(780., cx).min(whole - px(56.));
        let close =
            |this: &mut Self, _: &gpui::ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                this.state.update(cx, |state, cx| state.close_sheet(cx));
            };
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_row()
                .occlude()
                .child(
                    div()
                        .id("scrim")
                        .flex_1()
                        .h_full()
                        .bg(gpui::black().opacity(0.6))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |state, cx| {
                                state.sheet = None;
                                cx.notify();
                            });
                        })),
                )
                .child(
                    kit::column()
                        .w(width)
                        .h_full()
                        .bg(color(theme::BACKGROUND))
                        .border_l_1()
                        .border_color(color(theme::BORDER))
                        .child(
                            row()
                                .flex_shrink_0()
                                .p_3()
                                .gap_4()
                                .bg(color(theme::CARD))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .pl_2()
                                        .text_size(text(24., cx))
                                        .font_weight(FontWeight::BOLD)
                                        .child(title),
                                )
                                .child(
                                    Btn::new("sheet-close")
                                        .icon(if back {
                                            IconName::ArrowLeft
                                        } else {
                                            IconName::Check
                                        })
                                        .label(if back { s.back } else { s.done })
                                        .big()
                                        .on_tap(cx.listener(close)),
                                ),
                        )
                        .child(div().flex_1().min_h_0().child(view.clone()))
                        .children(self.toasts(window, cx)),
                )
                .into_any_element(),
        )
    }

    /// Messages about what the user did. They take their own place above the status line, because the
    /// newest text of the log is right there and must not be covered.
    fn toasts(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let state = self.state.read(cx);
        if state.toasts.is_empty() {
            return None;
        }
        // A low window keeps its room for the log.
        let low = theme::is_low(window.viewport_size().height, cx);
        let toasts: Vec<_> = state
            .toasts
            .iter()
            .skip(if low { state.toasts.len() - 1 } else { 0 })
            .map(|toast| {
                let id = toast.id;
                let (name, tint) = if toast.error {
                    (IconName::CircleAlert, theme::DANGER)
                } else {
                    (IconName::CircleCheck, theme::ACCENT)
                };
                kit::target(format!("toast-{id}"), kit::PRIMARY_TARGET)
                    .role(Role::Button)
                    .aria_label(format!("{}. {}", toast.title, t(cx).close))
                    .w_full()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .bg(color(theme::SURFACE))
                    .border_color(color(tint))
                    .shadow_lg()
                    .active(|s| s.bg(color(theme::PRESSED)))
                    .child(icon(name, 26., color(tint)))
                    .child(
                        kit::column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(text(17., cx))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(toast.title.clone()),
                            )
                            .children(toast.detail.clone().map(|detail| {
                                div()
                                    .line_clamp(3)
                                    .text_ellipsis()
                                    .text_size(text(15., cx))
                                    .text_color(color(theme::SOFT_TEXT))
                                    .child(detail)
                            })),
                    )
                    .child(icon(IconName::X, 22., color(theme::SOFT_TEXT)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |state, cx| state.dismiss_toast(id, cx));
                    }))
            })
            .collect();
        Some(
            kit::column()
                .flex_shrink_0()
                .w_full()
                .px_3()
                .py(px(10.))
                .gap(kit::GAP)
                .children(toasts),
        )
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = window.viewport_size();
        let state = self.state.read(cx);
        let notices = state.notices();
        let chips = state.config.channels.len();
        let fresh = state.log.read(cx).len() == 0;
        // The strip offers channels, which has no use before there is an input.
        let low = theme::is_low(size.height, cx);
        let most = if low { 1 } else { MAX_BANDS };
        let all = state.all_notices && !notices.is_empty();
        let large = all || (fresh && !notices.is_empty());
        let shown = if large {
            0
        } else if notices.len() > most {
            1
        } else {
            notices.len()
        };
        let band = if low && size.width < theme::text(900., cx) {
            notices::Size::Words
        } else {
            notices::Size::Band
        };
        // The strip offers channels, which has no use before there is an input.
        let strip = state.has_input();
        let tight = state.needs_room(size, cx);
        let rest = notices.get(shown..).unwrap_or_default();
        // In a low window the band itself says how many more there are, instead of another row.
        let folded = if low && !large { rest.len() } else { 0 };
        let bands: Vec<_> = notices
            .iter()
            .take(shown)
            .map(|kind| notice(*kind, band, folded, &self.state, cx).into_any_element())
            .collect();
        let row = all || (!low && !large && !rest.is_empty());
        let more = row.then(|| self.more(rest, all, cx));
        let status_height = text(15., cx) * 1.4 + px(if tight { 10. } else { 18. });
        div()
            .id("main")
            .key_context("Main")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &super::JumpToLatest, _, cx| {
                this.chat.update(cx, |chat, cx| chat.jump(cx));
            }))
            .on_action(cx.listener(|this, _: &super::CloseSheet, _, cx| {
                this.state.update(cx, |state, cx| state.close_sheet(cx));
            }))
            .relative()
            .size_full()
            .bg(color(theme::BACKGROUND))
            .text_color(color(theme::TEXT))
            .child(
                kit::column()
                    .size_full()
                    .child(self.bar(window, cx))
                    .when(strip, |el| {
                        // A cached view needs a definite size.
                        let height = if chips == 0 {
                            px(80.)
                        } else {
                            Strip::height(chips, size.width, tight)
                        };
                        el.child(
                            self.strip.clone().cached(
                                StyleRefinement::default()
                                    .w_full()
                                    .h(height)
                                    .flex_shrink_0(),
                            ),
                        )
                    })
                    .children(bands)
                    .children(more)
                    .map(|el| {
                        if large {
                            el.child(self.setup(&notices, low, cx))
                        } else {
                            el.child(
                                self.chat
                                    .clone()
                                    .cached(StyleRefinement::default().w_full().flex_1().min_h_0()),
                            )
                        }
                    })
                    .children(self.toasts(window, cx).filter(|_| self.sheet.is_none()))
                    .child(
                        self.status.clone().cached(
                            StyleRefinement::default()
                                .w_full()
                                .h(status_height)
                                .flex_shrink_0(),
                        ),
                    ),
            )
            .children(self.sheet(window, cx))
            // Last, without listeners: it is drawn over everything and lets every tap through.
            .child(
                self.flash
                    .clone()
                    .cached(StyleRefinement::default().absolute().inset_0()),
            )
    }
}
