//! The chat log on screen: a virtual list over [`ChatLog`].

use super::{
    i18n::{self, Strings, fill, t},
    kit::{self, Btn, Tone, icon, row},
    log::{Change, ChatLog, Phase, Row},
    pan::{PanState, pannable},
    state::{AppState, UiEvent},
    theme::{self, Look, channel_color, color},
};
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, Entity, FontWeight,
    HighlightStyle, Hsla, IntoElement, ParentElement as _, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, StyledText, Subscription,
    WeakEntity, Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit_assets::IconName;
use opencomm_core::{
    config::Config,
    model::{ChannelIndex, KeywordHit, Language, Message, MessageId, SystemMarker},
};
use std::{
    collections::HashMap,
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

/// A new message is tinted for this long, then fades.
const PULSE: Duration = Duration::from_millis(1_500);
const FADE_MS: f32 = 300.;
/// Below this width, for text of normal size, time and name go above the text.
const WIDE: f32 = 860.;

pub struct ChatView {
    state: Entity<AppState>,
    log: Entity<ChatLog>,
    pub scroller: Entity<MessageScrollerState>,
    pan: PanState,
    /// The message with its actions open.
    open: Option<MessageId>,
    /// Arrived while the user was reading older messages.
    missed: usize,
    missed_keyword: bool,
    arrivals: HashMap<MessageId, Instant>,
    look: Look,
    wide: bool,
    /// How often this view was drawn: levels must never add to it.
    #[cfg(test)]
    pub renders: usize,
    _subscriptions: Vec<Subscription>,
}

/// What a row needs, captured once for each render.
struct RowContext {
    view: WeakEntity<ChatView>,
    config: Arc<Config>,
    strings: &'static Strings,
    look: Look,
    wide: bool,
    open: Option<MessageId>,
    filter: Option<ChannelIndex>,
    arrivals: HashMap<MessageId, Instant>,
}

impl ChatView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let log = state.read(cx).log.clone();
        let count = log.read(cx).len();
        let scroller = cx.new(|cx| {
            // Only sizes the scrollbar for rows that were never shown.
            MessageScrollerState::new(count, cx).with_uniform_item_height(px(66.))
        });
        let subscriptions = vec![
            cx.subscribe_in(&log, window, |this, _, change, _, cx| {
                this.follow(change, cx);
            }),
            cx.subscribe(&state, |this, _, event, cx| {
                if *event == UiEvent::ConfigChanged {
                    let look = Look::get(cx);
                    if this.look != look {
                        this.look = look;
                        this.scroller.update(cx, |s, cx| s.remeasure(cx));
                    }
                    cx.notify();
                }
            }),
            cx.observe_in(&state, window, |this, _, window, cx| {
                this.acknowledge(window, cx)
            }),
            cx.observe_in(&scroller, window, |this, scroller, window, cx| {
                if !scroller.read(cx).is_scrolled_up() {
                    this.missed = 0;
                    this.missed_keyword = false;
                    this.acknowledge(window, cx);
                }
                cx.notify();
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.acknowledge(window, cx);
            }),
        ];
        Self {
            log,
            state,
            scroller,
            pan: PanState::default(),
            open: None,
            missed: 0,
            missed_keyword: false,
            arrivals: HashMap::new(),
            look: Look::get(cx),
            wide: true,
            #[cfg(test)]
            renders: 0,
            _subscriptions: subscriptions,
        }
    }

    /// Repeats a change of the log in the list.
    fn follow(&mut self, change: &Change, cx: &mut Context<Self>) {
        let scrolled_up = self.scroller.read(cx).is_scrolled_up();
        match change {
            Change::Splice(range, count) => {
                self.scroller.update(cx, |s, cx| {
                    s.splice(range.clone(), *count, cx);
                });
            }
            Change::Touch(ix) => {
                self.scroller.update(cx, |s, cx| {
                    s.remeasure_items(*ix..*ix + 1, cx);
                });
            }
            Change::Reset => {
                let count = self.log.read(cx).len();
                self.scroller.update(cx, |s, cx| s.reset(count, cx));
                self.missed = 0;
                self.missed_keyword = false;
                self.open = None;
            }
            Change::Arrived { id, visible: true } => {
                let now = cx.background_executor().now();
                self.arrivals
                    .retain(|_, at| now.duration_since(*at) < PULSE);
                self.arrivals.insert(*id, now);
                if cx.reduce_motion() {
                    // No animation runs, so the tint needs a redraw to go away.
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(PULSE).await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
                let log = self.log.read(cx);
                let Some(message) = log.message(*id) else {
                    return;
                };
                if scrolled_up && message.channel.is_some() {
                    self.missed += 1;
                    self.missed_keyword |= has_keyword(message);
                }
            }
            Change::Arrived { visible: false, .. } => {}
        }
        cx.notify();
    }

    /// The unread count falls to zero while the user sees the newest message.
    fn acknowledge(&self, window: &Window, cx: &mut Context<Self>) {
        let looking = window.is_window_active() && !self.scroller.read(cx).is_scrolled_up();
        if looking && self.state.read(cx).unread > 0 {
            self.state.update(cx, |state, cx| state.seen(cx));
        }
    }

    #[cfg(test)]
    pub fn missed(&self) -> usize {
        self.missed
    }

    #[cfg(test)]
    pub fn opened(&self) -> Option<MessageId> {
        self.open
    }

    pub fn jump(&mut self, cx: &mut Context<Self>) {
        self.missed = 0;
        self.missed_keyword = false;
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        cx.notify();
    }

    fn toggle(&mut self, id: MessageId, cx: &mut Context<Self>) {
        let before = self.open.take();
        self.open = (before != Some(id)).then_some(id);
        let rows: Vec<_> = [before, Some(id)]
            .into_iter()
            .flatten()
            .filter_map(|id| self.log.read(cx).position(id))
            .collect();
        self.scroller.update(cx, |s, cx| {
            for ix in rows {
                s.remeasure_items(ix..ix + 1, cx);
            }
        });
        cx.notify();
    }

    fn filter_bar(&self, channel: ChannelIndex, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let config = &self.state.read(cx).config;
        let name = config
            .channel(channel)
            .map_or_else(|| channel.to_string(), |c| c.name.clone());
        let hidden = self.log.read(cx).hidden();
        row()
            .flex_shrink_0()
            .gap_3()
            .px_3()
            .py_2()
            .bg(color(theme::CARD))
            .border_b_2()
            .border_color(channel_color(config, channel))
            .child(
                kit::column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text(18., cx))
                            .font_weight(FontWeight::BOLD)
                            .text_color(channel_color(config, channel))
                            .child(fill(s.only_channel, &[&name])),
                    )
                    .when(hidden > 0, |el| {
                        el.child(
                            div()
                                .text_size(theme::text(15., cx))
                                .text_color(color(theme::SOFT_TEXT))
                                .child(fill(s.hidden_messages, &[&hidden.to_string()])),
                        )
                    }),
            )
            .child(
                Btn::new("show-all")
                    .label(s.show_all)
                    .big()
                    .on_tap(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |state, cx| state.set_filter(None, cx));
                    })),
            )
    }

    fn jump_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let count = self.missed.to_string();
        let label = match (self.missed, self.missed_keyword) {
            (0, _) => s.jump_latest.to_owned(),
            (_, false) => fill(s.jump_unread, &[&count]),
            (_, true) => fill(s.jump_keyword, &[&count]),
        };
        div()
            .absolute()
            .bottom(px(16.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div().rounded(kit::RADIUS).shadow_lg().child(
                    Btn::new("jump")
                        .icon(IconName::ArrowDown)
                        .label(label)
                        .big()
                        .tone(if self.missed_keyword {
                            Tone::Warning
                        } else {
                            Tone::Primary
                        })
                        .on_tap(cx.listener(|this, _, _, cx| this.jump(cx))),
                ),
            )
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let look = Look::get(cx);
        let wide = window.viewport_size().width >= px(WIDE * look.log);
        if wide != self.wide {
            self.wide = wide;
            self.scroller.update(cx, |s, cx| s.remeasure(cx));
        }
        let filter = self.log.read(cx).filter();
        let context = Rc::new(RowContext {
            view: cx.weak_entity(),
            config: self.state.read(cx).config.clone(),
            strings: t(cx),
            look,
            wide,
            open: self.open,
            filter,
            arrivals: self.arrivals.clone(),
        });
        let log = self.log.clone();
        let scroller = MessageScroller::new("chat", self.scroller.clone(), move |ix, _, cx| {
            match log.read(cx).row(ix) {
                Some(Row::Message(message)) if message.channel.is_some() => {
                    message_row(&message, &context, cx)
                }
                Some(Row::Message(message)) => marker_row(&message, &context),
                Some(Row::Pending(pending)) => {
                    let label = match pending.phase {
                        Phase::Speaking => context.strings.speaking,
                        Phase::Transcribing => context.strings.transcribing,
                    };
                    let cells = Cells {
                        time: i18n::clock(pending.started_at, context.look.time),
                        channel: pending.channel,
                        name: name_of(&context.config, pending.channel, None),
                        body: pending_body(pending.phase, label, &context),
                        end: None,
                    };
                    card(div().px(px(12.)).child(cells.render(&context)), &context)
                        .into_any_element()
                }
                None => div().into_any_element(),
            }
        })
        // Rows bring their own distance.
        .with_row_style(StyleRefinement::default().pb_0())
        .jump_button(false);

        let empty = self.log.read(cx).len() == 0;
        let state = self.state.read(cx);
        let hint = if state.capture.state.is_active() {
            t(cx).empty_running
        } else {
            t(cx).empty_stopped
        };
        let ready = state.ready;
        let scrolled_up = self.scroller.read(cx).is_scrolled_up();
        kit::column()
            .size_full()
            .bg(color(theme::BACKGROUND))
            .children(filter.map(|channel| self.filter_bar(channel, cx)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .map(|el| {
                        if empty {
                            el.flex()
                                .items_center()
                                .justify_center()
                                .p_6()
                                .text_center()
                                .text_size(look.log_text(20.))
                                .text_color(color(theme::MUTED_TEXT))
                                .when(ready, |el| el.child(hint))
                        } else {
                            el.child(pannable(&self.pan, scroller))
                        }
                    })
                    .when(scrolled_up, |el| el.child(self.jump_button(cx))),
            )
    }
}

fn name_of(config: &Config, channel: ChannelIndex, message: Option<&Message>) -> SharedString {
    config
        .channel(channel)
        .map(|c| c.name.clone())
        .or_else(|| message.map(|m| m.sender.clone()))
        .unwrap_or_else(|| channel.to_string())
        .into()
}

/// The shared look of messages and utterances in progress.
fn card(content: impl IntoElement, _: &RowContext) -> gpui::Div {
    div().w_full().py(px(4.)).child(
        div()
            .w_full()
            .rounded(kit::RADIUS)
            .bg(color(theme::CARD))
            .child(content),
    )
}

struct Cells {
    time: String,
    channel: ChannelIndex,
    name: SharedString,
    body: AnyElement,
    /// Language tag and flag.
    end: Option<AnyElement>,
}

impl Cells {
    fn render(self, context: &RowContext) -> gpui::Div {
        let look = context.look;
        let tint = channel_color(&context.config, self.channel);
        let time = div()
            .flex_shrink_0()
            .text_size(look.log_text(16.))
            .text_color(color(theme::MUTED_TEXT))
            .font_features(theme::tabular())
            .child(self.time);
        let chip = row()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(6.))
                    .h(look.log_text(22.))
                    .rounded_full()
                    .bg(tint),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(look.log_text(17.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(tint)
                    .child(self.name),
            );
        let body = div()
            .text_size(look.log_text(20.))
            .line_height(relative(1.4))
            .child(self.body);
        let twelve_hours = context.look.time == opencomm_core::config::TimeFormat::H12;
        let column = |base: f32| -> Pixels { px(base * look.log) };
        if context.wide {
            let line = look.log_text(20.) * 1.4;
            let cell = |el: gpui::Div| el.min_h(line).flex().items_center();
            div()
                .flex()
                .flex_row()
                .w_full()
                .min_h(px(52.))
                .py(px(10.))
                .gap_4()
                .items_start()
                .child(cell(time).w(column(if twelve_hours { 104. } else { 72. })))
                .child(cell(chip).flex_shrink_0().w(column(172.)))
                .child(body.flex_1().min_w_0())
                .children(self.end.map(|end| cell(row()).flex_shrink_0().child(end)))
        } else {
            kit::column()
                .w_full()
                .min_h(px(52.))
                .py_2()
                .gap_1()
                .child(
                    row()
                        .w_full()
                        .gap_3()
                        .child(time)
                        .child(chip.flex_1())
                        .children(self.end),
                )
                .child(body)
        }
    }
}

fn pending_body(phase: Phase, label: &'static str, context: &RowContext) -> AnyElement {
    let (name, tint) = match phase {
        Phase::Speaking => (IconName::AudioLines, theme::ACCENT),
        Phase::Transcribing => (IconName::Ellipsis, theme::MUTED_TEXT),
    };
    row()
        .gap_2()
        .text_color(color(theme::SOFT_TEXT))
        .child(icon(name, 22. * context.look.log, color(tint)))
        .child(label)
        .into_any_element()
}

fn marker_row(message: &Message, context: &RowContext) -> AnyElement {
    let problem = matches!(
        message.marker,
        Some(
            SystemMarker::DeviceLost
                | SystemMarker::AudioMissed
                | SystemMarker::TranscriptionFailed
        )
    );
    let text = match message.marker {
        Some(marker) => i18n::marker_text(marker, message.duration_ms, context.strings),
        None => message.text.clone(),
    };
    let tint = color(if problem {
        theme::WARNING
    } else {
        theme::MUTED_TEXT
    });
    row()
        .w_full()
        .px_3()
        .py_2()
        .gap_2()
        .justify_center()
        .text_center()
        .text_size(context.look.log_text(16.))
        .text_color(tint)
        .font_features(theme::tabular())
        .when(problem, |el| {
            el.child(icon(IconName::TriangleAlert, 20., tint))
        })
        .child(format!(
            "{}  {text}",
            i18n::clock(message.time, context.look.time)
        ))
        .into_any_element()
}

fn message_row(message: &Arc<Message>, context: &Rc<RowContext>, cx: &App) -> AnyElement {
    let Some(channel) = message.channel else {
        return div().into_any_element();
    };
    let id = message.id;
    let tint = channel_color(&context.config, channel);
    let open = context.open == Some(id);
    let hits = if has_keyword(message) {
        highlight_ranges(&message.text, &message.keywords)
    } else {
        Vec::new()
    };
    let keyword = !hits.is_empty();
    let highlight = HighlightStyle {
        color: Some(color(theme::ON_FILL)),
        background_color: Some(color(theme::WARNING)),
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    let body = StyledText::new(message.text.clone())
        .with_highlights(hits.into_iter().map(|range| (range, highlight)));
    let cells = Cells {
        time: i18n::clock(message.time, context.look.time),
        channel,
        name: name_of(&context.config, channel, Some(message)),
        body: div()
            .when(message.unclear, |el| {
                el.text_color(color(theme::MUTED_TEXT))
            })
            .child(body)
            .into_any_element(),
        end: Some(end_cell(message, context)),
    };
    let view = context.view.clone();
    let header = kit::target(format!("message-{id}"), kit::PRIMARY_TARGET)
        .role(Role::Button)
        .aria_label(if message.unclear {
            format!(
                "{} ({}): {}",
                cells.name, context.strings.unclear, message.text
            )
        } else {
            format!("{}: {}", cells.name, message.text)
        })
        .w_full()
        .px(px(10.))
        // The colored edge marks a keyword even when its word is far down in a long text.
        .when(keyword, |el| {
            el.border_color(color(theme::WARNING).opacity(0.7))
        })
        .active(|s| s.bg(color(theme::PRESSED)))
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |view, cx| view.toggle(id, cx));
        })
        .child(cells.render(context));
    let content = kit::column()
        .w_full()
        .child(header)
        .when(open, |el| el.child(actions(message, channel, context, cx)));

    let row = card(content, context);
    let now = cx.background_executor().now();
    let arrived = context
        .arrivals
        .get(&id)
        .map(|at| now.duration_since(*at))
        .filter(|age| *age < PULSE);
    match arrived {
        // Tinted at once, then a short fade: one pulse, no blinking.
        Some(_) => div()
            .w_full()
            .relative()
            .child(row)
            .child(
                div()
                    .absolute()
                    .top(px(4.))
                    .bottom(px(4.))
                    .left_0()
                    .right_0()
                    .rounded(kit::RADIUS)
                    .map(|el| {
                        if cx.reduce_motion() {
                            return el.bg(pulse_tint(tint, 1.)).into_any_element();
                        }
                        el.with_animation(
                            SharedString::from(format!("pulse-{id}")),
                            Animation::new(PULSE).with_max_fps(20.),
                            move |el, done| {
                                let left = (1. - done) * PULSE.as_millis() as f32 / FADE_MS;
                                el.bg(pulse_tint(tint, left.min(1.)))
                            },
                        )
                        .into_any_element()
                    }),
            )
            .into_any_element(),
        None => row.into_any_element(),
    }
}

fn pulse_tint(tint: Hsla, strength: f32) -> Hsla {
    tint.opacity(0.22 * strength)
}

fn end_cell(message: &Message, context: &RowContext) -> AnyElement {
    let language = match message.language {
        Language::Es => Some("ES"),
        Language::En => Some("EN"),
        Language::Mixed => Some(context.strings.lang_mixed),
        Language::Unknown => None,
    };
    let tag = |text: &'static str| {
        div()
            .px_1p5()
            .rounded(px(4.))
            .bg(color(theme::SURFACE))
            .text_size(context.look.log_text(14.))
            .text_color(color(theme::SOFT_TEXT))
            .child(text)
    };
    row()
        .flex_shrink_0()
        .gap_2()
        .when(message.flagged, |el| {
            el.child(icon(
                IconName::Flag,
                20. * context.look.log,
                color(theme::WARNING),
            ))
        })
        .when(message.unclear, |el| el.child(tag(context.strings.unclear)))
        .children(language.map(tag))
        .into_any_element()
}

fn actions(
    message: &Arc<Message>,
    channel: ChannelIndex,
    context: &RowContext,
    _: &App,
) -> impl IntoElement {
    let s = context.strings;
    let (id, flagged) = (message.id, message.flagged);
    let button = |name: &str| Btn::new(format!("{name}-{id}")).big();
    let state = |action: fn(&mut AppState, &Message, &mut Context<AppState>)| {
        let (view, message) = (context.view.clone(), message.clone());
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| {
                view.state
                    .update(cx, |state, cx| action(state, &message, cx));
            });
        }
    };
    let filtered = context.filter.is_some();
    let name = name_of(&context.config, channel, Some(message));
    row()
        .flex_wrap()
        .gap(kit::GAP)
        .px_3()
        .pt_2()
        .pb_3()
        .child(
            button("copy")
                .icon(IconName::Copy)
                .label(s.copy)
                .on_tap(state(|state, message, cx| {
                    state.copy_text(message.text.clone(), cx)
                })),
        )
        .child(
            button("flag")
                .icon(IconName::Flag)
                .label(if flagged { s.unflag } else { s.flag })
                .selected(flagged)
                .on_tap(state(|state, message, cx| {
                    state.flag(message.id, !message.flagged, cx)
                })),
        )
        .child(
            button("only")
                .icon(IconName::Funnel)
                .label(if filtered {
                    s.show_all.to_owned()
                } else {
                    fill(s.only_channel, &[&name])
                })
                .on_tap(state(|state, message, cx| {
                    let on = state.log.read(cx).filter().is_none();
                    state.set_filter(message.channel.filter(|_| on), cx);
                })),
        )
}

/// A word in a text that the model guessed is no reason for the strong look.
pub fn has_keyword(message: &Message) -> bool {
    !message.unclear && !message.keywords.is_empty()
}

/// Ranges that are safe to draw: in the text, on character boundaries, sorted, without overlap.
fn highlight_ranges(text: &str, hits: &[KeywordHit]) -> Vec<Range<usize>> {
    let mut ranges: Vec<_> = hits
        .iter()
        .map(|hit| hit.start..hit.end)
        .filter(|range| !range.is_empty() && text.get(range.clone()).is_some())
        .collect();
    ranges.sort_by_key(|range| range.start);
    let mut end = 0;
    ranges.retain(|range| {
        let free = range.start >= end;
        if free {
            end = range.end;
        }
        free
    });
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_keyword_positions_never_reach_the_text_layout() {
        let hit = |start, end| KeywordHit {
            keyword: "x".into(),
            start,
            end,
        };
        let text = "¿Señal en FOH?";
        assert_eq!(
            highlight_ranges(text, &[hit(12, 15)]).as_slice(),
            std::slice::from_ref(&(12..15))
        );
        let bad = [hit(1, 3), hit(90, 95), hit(5, 5), hit(9, 4)];
        assert!(highlight_ranges(text, &bad).is_empty());
        let overlapping = [hit(12, 15), hit(2, 8), hit(13, 15)];
        assert_eq!(highlight_ranges(text, &overlapping), [2..8, 12..15]);
    }
}
