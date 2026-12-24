//! A small window above every other app with the newest messages.

use super::{
    chat::has_keyword,
    i18n::{self, t},
    kit::{self, Btn, Tone, icon, row},
    log::{Phase, Row},
    state::{AppState, UiEvent},
    theme::{self, channel_color, color, text},
};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, WindowBounds,
    WindowKind, WindowOptions, div, point, prelude::FluentBuilder as _, px, relative, size,
};
use gpui_component::Root;
use gpui_kit_assets::IconName;
use opencomm_core::{events::AlertLevel, model::Message, status::CaptureState, traits::AppWindow};
use serde_json::json;
use std::time::Duration;

/// Rows that can be visible at the smallest text size in a tall window.
const ROWS: usize = 8;
/// The frame stays colored for this long after an alert.
const ALERT: Duration = Duration::from_secs(3);

pub struct Overlay {
    state: Entity<AppState>,
    alert: Option<(AlertLevel, Task<()>)>,
    _subscriptions: Vec<Subscription>,
}

pub fn open(state: Entity<AppState>, cx: &mut App) -> Task<anyhow::Result<AnyWindowHandle>> {
    let extent = size(px(520.), px(260.));
    // Top right, away from the menus of the app below.
    let origin = cx
        .primary_display()
        .map_or(point(px(40.), px(60.)), |display| {
            let screen = display.bounds();
            point(
                (screen.right() - extent.width - px(24.)).max(screen.left()),
                screen.top() + px(60.),
            )
        });
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, extent))),
            titlebar: None,
            // On macOS a panel that floats over full-screen apps on every Space.
            kind: WindowKind::PopUp,
            focus: false,
            is_movable: true,
            is_resizable: true,
            window_min_size: Some(size(px(380.), px(180.))),
            ..Default::default()
        },
        move |window, cx| {
            // The platform code finds windows by title, also when no title bar shows it.
            window.set_window_title(AppWindow::Overlay.title());
            let view = cx.new(|cx| Overlay::new(state, cx));
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    cx.spawn(async move |_| Ok(opening.await?.into()))
}

impl Overlay {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let log = state.read(cx).log.clone();
        Self {
            _subscriptions: vec![
                cx.observe(&state, |_, _, cx| cx.notify()),
                cx.observe(&log, |_, _, cx| cx.notify()),
                cx.subscribe(&state, |this, _, event, cx| {
                    if let UiEvent::Alert(alert) = event
                        && this.state.read(cx).config.alerts.visual
                    {
                        let clear = cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(ALERT).await;
                            let _ = this.update(cx, |this, cx| {
                                this.alert = None;
                                cx.notify();
                            });
                        });
                        this.alert = Some((alert.level, clear));
                        cx.notify();
                    }
                }),
            ],
            state,
            alert: None,
        }
    }

    fn message(&self, message: &Message, cx: &App) -> gpui::Div {
        let state = self.state.read(cx);
        let Some(channel) = message.channel else {
            let text = match message.marker {
                Some(marker) => i18n::marker_text(marker, message.duration_ms, t(cx)),
                None => message.text.clone(),
            };
            return div()
                .text_size(theme::log_text(16., cx))
                .text_color(color(theme::MUTED_TEXT))
                .child(text);
        };
        let name = state
            .config
            .channel(channel)
            .map_or_else(|| message.sender.clone(), |c| c.name.clone());
        let keyword = has_keyword(message);
        div()
            .pl_2()
            .border_l_4()
            .border_color(channel_color(&state.config, channel))
            .child(
                row()
                    .gap_2()
                    .text_size(theme::log_text(15., cx))
                    .font_weight(FontWeight::BOLD)
                    .text_color(channel_color(&state.config, channel))
                    .child(name)
                    .when(keyword, |el| {
                        el.child(icon(IconName::Bell, 18., color(theme::WARNING)))
                    })
                    .when(message.unclear, |el| {
                        el.child(
                            div()
                                .px_1p5()
                                .rounded(px(4.))
                                .bg(color(theme::SURFACE))
                                .text_size(theme::log_text(14., cx))
                                .text_color(color(theme::SOFT_TEXT))
                                .child(t(cx).unclear),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(theme::log_text(22., cx))
                    .line_height(relative(1.3))
                    .when(message.unclear, |el| {
                        el.text_color(color(theme::MUTED_TEXT))
                    })
                    .child(message.text.clone()),
            )
    }
}

impl Render for Overlay {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let state = self.state.read(cx);
        let muted = state.config.alerts.muted;
        let (tint, status) = match state.capture.state {
            CaptureState::Stopped => (theme::MUTED_TEXT, s.state_stopped),
            CaptureState::Starting => (theme::WARNING, s.state_starting),
            CaptureState::Running => (theme::ACCENT, s.state_running),
            CaptureState::Reconnecting => (theme::WARNING, s.state_reconnecting),
        };
        let rows: Vec<_> = state
            .log
            .read(cx)
            .latest(ROWS)
            .iter()
            .map(|entry| match entry {
                Row::Message(message) => self.message(message, cx),
                Row::Pending(pending) => {
                    let name = state
                        .config
                        .channel(pending.channel)
                        .map_or_else(|| pending.channel.to_string(), |c| c.name.clone());
                    let label = match pending.phase {
                        Phase::Speaking => s.speaking,
                        Phase::Transcribing => s.transcribing,
                    };
                    row()
                        .gap_2()
                        .text_size(theme::log_text(16., cx))
                        .text_color(channel_color(&state.config, pending.channel))
                        .child(icon(
                            IconName::AudioLines,
                            20.,
                            channel_color(&state.config, pending.channel),
                        ))
                        .child(format!("{name}: {label}"))
                }
            })
            .map(|el| el.flex_shrink_0().w_full())
            .collect();
        let frame = match self.alert {
            Some((AlertLevel::Keyword, _)) => theme::WARNING,
            Some((AlertLevel::Normal, _)) => theme::ACCENT,
            None => theme::BORDER,
        };
        kit::column()
            .size_full()
            .bg(color(theme::BACKGROUND))
            .text_color(color(theme::TEXT))
            .border_4()
            .border_color(color(frame))
            .child(
                row()
                    .flex_shrink_0()
                    .gap(kit::GAP)
                    .p(px(6.))
                    .bg(color(theme::CARD))
                    .child(
                        // The window has no title bar: this part of the bar moves it.
                        row()
                            .id("overlay-drag")
                            .flex_1()
                            .min_w_0()
                            .h(px(kit::PRIMARY_TARGET))
                            .px_2()
                            .gap_2()
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.start_window_move();
                            })
                            .child(div().size(px(12.)).rounded_full().bg(color(tint)))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(text(16., cx))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(status),
                            ),
                    )
                    .child(
                        Btn::new("overlay-mute")
                            .icon(if muted {
                                IconName::BellOff
                            } else {
                                IconName::Bell
                            })
                            .label(if muted { s.alerts_muted } else { s.mute_alerts })
                            .tone(if muted { Tone::Warning } else { Tone::Neutral })
                            .big()
                            .on_tap(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |state, cx| state.toggle_muted(cx));
                            })),
                    )
                    .child(
                        Btn::new("overlay-close")
                            .icon(IconName::X)
                            .name(s.close)
                            .big()
                            .on_tap(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |state, cx| {
                                    state.patch(json!({ "ui": { "compact_overlay": false } }), cx)
                                });
                            })),
                    ),
            )
            .child(
                // The newest message is at the bottom; older ones leave at the top.
                kit::column()
                    .id("overlay-log")
                    .role(Role::Log)
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .justify_end()
                    .p_3()
                    .gap_3()
                    .children(rows),
            )
    }
}
