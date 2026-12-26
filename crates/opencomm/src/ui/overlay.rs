//! A small window above every other app with the newest messages.

use super::{
    chat::{has_keyword, is_marker, is_problem, marker_line, name_of, styled_text},
    i18n::{fill, t},
    kit::{self, Btn, Tone, icon, row},
    log::{Phase, Row},
    notices,
    pan::SLOP,
    state::{AppState, UiEvent},
    theme::{self, channel_color, color, text},
};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement as _, Pixels, Point, Render, Role, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, WindowBounds, WindowKind, WindowOptions, div, point,
    prelude::FluentBuilder as _, px, relative, size,
};
use gpui_component::Root;
use gpui_kit_assets::IconName;
use opencomm_core::{events::AlertLevel, model::Message, traits::AppWindow};
use serde_json::json;
use std::time::Duration;

const NAME_SIZE: f32 = 15.;
const TEXT_SIZE: f32 = 22.;
/// Rows that can be visible at the smallest text size in a tall window.
const ROWS: usize = 8;
/// The frame stays colored for this long after an alert.
const ALERT: Duration = Duration::from_secs(3);

pub struct Overlay {
    state: Entity<AppState>,
    alert: Option<(AlertLevel, Task<()>)>,
    /// Where the finger is on the bar, until it moves the window.
    held: Option<Point<Pixels>>,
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
                        // The next plain message must not cut a keyword alert short.
                        && (alert.level == AlertLevel::Keyword
                            || !matches!(this.alert, Some((AlertLevel::Keyword, _))))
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
            held: None,
        }
    }

    #[cfg(test)]
    pub fn level(&self) -> Option<AlertLevel> {
        self.alert.as_ref().map(|(level, _)| *level)
    }

    fn message(&self, message: &Message, lines: usize, cx: &App) -> gpui::Div {
        let s = t(cx);
        let config = &self.state.read(cx).config;
        let channel = match message.channel {
            Some(channel) if !is_marker(message) => channel,
            _ => {
                let problem = is_problem(message);
                return row()
                    .items_start()
                    .gap_2()
                    .text_size(theme::log_text(16., cx))
                    .text_color(color(if problem {
                        theme::WARNING
                    } else {
                        theme::SOFT_TEXT
                    }))
                    .children(
                        problem.then(|| icon(IconName::TriangleAlert, 20., color(theme::WARNING))),
                    )
                    .child(div().min_w_0().child(marker_line(message, config, s)));
            }
        };
        let keyword = has_keyword(message);
        let tint = channel_color(config, channel);
        let not_understood = message.not_understood();
        let tag = |label: &'static str, tint: u32| {
            div()
                .flex_shrink_0()
                .px_1p5()
                .rounded(px(4.))
                .bg(color(theme::SURFACE))
                .text_size(theme::log_text(14., cx))
                .text_color(color(tint))
                .child(label)
        };
        div()
            .pl_2()
            .border_l_4()
            .border_color(if keyword { color(theme::WARNING) } else { tint })
            .child(
                row()
                    .w_full()
                    .gap_2()
                    .text_size(theme::log_text(NAME_SIZE, cx))
                    .font_weight(FontWeight::BOLD)
                    .text_color(tint)
                    .child(div().min_w_0().truncate().child(name_of(
                        config,
                        channel,
                        Some(message),
                    )))
                    .when(keyword, |el| {
                        el.child(icon(IconName::Bell, 18., color(theme::WARNING)))
                    })
                    .when(message.is_late(), |el| {
                        el.child(tag(s.late, theme::WARNING))
                    })
                    .when(message.unclear && !not_understood, |el| {
                        el.child(tag(s.unclear, theme::SOFT_TEXT))
                    }),
            )
            .child(
                div()
                    .text_size(theme::log_text(TEXT_SIZE, cx))
                    .line_clamp(lines)
                    .text_ellipsis()
                    .line_height(relative(1.3))
                    .when(message.unclear || not_understood, |el| {
                        el.text_color(color(theme::MUTED_TEXT))
                    })
                    .child(styled_text(message, s)),
            )
    }
}

/// Size of the capture state. The longest single word, "Escuchando", must fit beside the buttons in the
/// narrowest window.
pub fn state_size(window: Pixels, cx: &App) -> Pixels {
    let size = text(16., cx);
    if window < px(420.) {
        size.min(px(17.))
    } else {
        size
    }
}

/// Something is wrong that does not stop the text.
fn warning_mark(size: f32) -> impl IntoElement {
    div()
        .debug_selector(|| "overlay-mark".into())
        .flex_shrink_0()
        .child(icon(IconName::TriangleAlert, size, color(theme::WARNING)))
}

impl Render for Overlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let size = window.viewport_size();
        let low = size.height < theme::log_text(230., cx);
        let state = self.state.read(cx);
        let muted = state.config.alerts.muted;
        let small = size.width < text(460., cx);
        // The user may see nothing but this window: the state stays readable, unless nothing is heard
        // or text is lost.
        let notices::Headline {
            tint,
            text: status,
            wrong,
            mark,
        } = notices::headline(state, small, cx);
        let solvable = wrong || mark.is_some();
        // The mark needs room beside a state such as "Escuchando".
        let tight = small && mark.is_some();
        // The words are short in a small window, and a mark has none.
        let spoken = match &mark {
            Some(mark) => format!("{status}. {mark}. {}", s.show_main),
            None => format!("{status}. {}", s.show_main),
        };
        // A long state needs the place of the label.
        let narrow = small || state.is_behind() || solvable;
        // The lines of text that fit under one name. A longer message ends with an ellipsis.
        let bars = px(kit::PRIMARY_TARGET + 12. + 8. + 16.);
        let tail_height = if low {
            px(0.)
        } else {
            theme::log_text(38., cx)
        };
        let name_height = theme::log_text(NAME_SIZE * 1.7, cx);
        let text_height = size.height - bars - tail_height - name_height;
        let lines = (text_height / theme::log_text(TEXT_SIZE * 1.3, cx)).max(1.) as usize;
        let mut messages = Vec::new();
        // One line for everything that is not text yet, so that it never takes the place of text.
        let mut tail = Vec::new();
        for entry in state.log.read(cx).latest(ROWS) {
            match entry {
                Row::Message(message) => messages.push(self.message(&message, lines, cx)),
                Row::Pending(pending) => {
                    let name = state
                        .config
                        .channel(pending.channel)
                        .map_or_else(|| pending.channel.to_string(), |c| c.name.clone());
                    let label = match pending.phase {
                        Phase::Speaking => s.speaking,
                        Phase::Transcribing => s.transcribing,
                    };
                    let tint = channel_color(&state.config, pending.channel);
                    tail.push(
                        row()
                            .min_w_0()
                            .gap_2()
                            .text_color(tint)
                            .child(icon(IconName::AudioLines, 20., tint))
                            .child(div().min_w_0().truncate().child(format!("{name}: {label}"))),
                    );
                }
                Row::Waiting(count) => tail.push(
                    row()
                        .flex_shrink_0()
                        .text_color(color(theme::SOFT_TEXT))
                        .child(fill(s.more_waiting, &[&count.to_string()])),
                ),
            }
        }
        let rows: Vec<_> = messages
            .into_iter()
            .rev()
            .enumerate()
            .map(|(ix, el)| {
                let el = el
                    .w_full()
                    .debug_selector(|| format!("overlay-message-{ix}"));
                if ix == 0 {
                    // Always there. One that is higher than the window loses its end, not its name.
                    el.max_h_full().overflow_hidden()
                } else {
                    el.flex_shrink_0()
                }
            })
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
                        // The window has no title bar: this part of the bar moves it. While something
                        // is wrong, a tap shows the main window, where the way out is.
                        kit::target("overlay-drag", kit::PRIMARY_TARGET)
                            .flex_1()
                            .min_w_0()
                            .h(px(kit::PRIMARY_TARGET))
                            .px_2()
                            .gap_2()
                            .when(tight, |el| el.px_1().gap_1())
                            .when(solvable, |el| {
                                el.role(Role::Button)
                                    .aria_label(spoken)
                                    .active(|s| s.bg(color(theme::PRESSED)))
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, _| {
                                    this.held = Some(event.position);
                                }),
                            )
                            // Not at once: the system takes over the mouse, and a tap would end there.
                            .on_mouse_move(cx.listener(
                                |this, event: &MouseMoveEvent, window, _| {
                                    let Some(start) = this.held else {
                                        return;
                                    };
                                    if event.pressed_button != Some(MouseButton::Left) {
                                        this.held = None;
                                    } else if (event.position - start).magnitude()
                                        > f64::from(SLOP.as_f32())
                                    {
                                        this.held = None;
                                        window.start_window_move();
                                    }
                                },
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                // Without it the finger moved the window.
                                if this.held.take().is_some() && solvable {
                                    cx.defer(super::show_main_window);
                                }
                            }))
                            // There the mark takes the place of the dot, because the state must be
                            // readable whole, also with the largest text.
                            .child(if tight {
                                warning_mark(20.).into_any_element()
                            } else {
                                div()
                                    .flex_shrink_0()
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(color(tint))
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .debug_selector(move || {
                                        let name = if wrong { "notice" } else { "state" };
                                        format!("overlay-{name}")
                                    })
                                    .flex_1()
                                    .min_w_0()
                                    // Two lines fit into the bar, so that no state is cut.
                                    .line_clamp(2)
                                    .text_ellipsis()
                                    .line_height(relative(1.2))
                                    .map(|el| {
                                        if wrong || tight {
                                            el.text_size(text(if tight { 14. } else { 15. }, cx))
                                                .text_color(color(tint))
                                        } else {
                                            el.text_size(state_size(size.width, cx))
                                        }
                                    })
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(status),
                            )
                            .when(!small && mark.is_some(), |el| el.child(warning_mark(22.))),
                    )
                    .child(
                        Btn::new("overlay-mute")
                            .icon(if muted {
                                IconName::BellOff
                            } else {
                                IconName::Bell
                            })
                            .name(if muted { s.alerts_muted } else { s.mute_alerts })
                            .when(!narrow, |el| {
                                el.label(if muted { s.alerts_muted } else { s.mute_alerts })
                            })
                            .tone(if muted { Tone::Warning } else { Tone::Neutral })
                            .big()
                            .on_tap(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |state, cx| state.toggle_muted(cx));
                            })),
                    )
                    .child(
                        Btn::new("overlay-main")
                            .icon(IconName::AppWindow)
                            .name(s.show_main)
                            .big()
                            .on_tap(|_, _, cx| cx.defer(super::show_main_window)),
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
                // From the bottom up, newest first. A message that does not fit whole goes into a
                // second column, which is outside of the window, so no name is ever cut in half.
                div()
                    .id("overlay-log")
                    .role(Role::Log)
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col_reverse()
                    .flex_wrap()
                    .content_start()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |state, cx| state.seen(cx));
                    }))
                    .m_2()
                    .gap_2()
                    .children(rows),
            )
            .when(!tail.is_empty() && !low, |el| {
                el.child(
                    row()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .px_2()
                        .pb_1()
                        .gap_4()
                        .text_size(theme::log_text(16., cx))
                        .children(tail),
                )
            })
    }
}
