//! One chip for each channel, with its live level. Its own entity: levels change twenty times a
//! second, and nothing else may render because of them.

use super::{
    i18n::t,
    kit::{self, icon, row},
    pan::{PanState, pannable},
    state::{AppState, Sheet, Tab},
    theme::{self, channel_color, color, text},
};
use gpui::{
    Context, Div, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_kit_assets::IconName;
use opencomm_core::{
    config::ChannelConfig,
    levels::{Level, Meters},
};
use std::{sync::Arc, time::Duration};

const TICK: Duration = Duration::from_millis(50);
const CHIP_HEIGHT: f32 = 76.;
/// While a problem needs the room in a low window: the name and a thin meter.
const TIGHT_CHIP_HEIGHT: f32 = 48.;
const TIGHT_PADDING: f32 = 8.;
const MIN_CHIP_WIDTH: f32 = 176.;
const PADDING: f32 = 12.;
/// The meter covers this many dB below full scale.
const RANGE_DB: f32 = 60.;

/// A level as it is drawn, in steps, so that noise below one pixel draws nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    rms: u8,
    hold: u8,
    speaking: bool,
    /// The open device has this channel, or no device is open.
    available: bool,
}

fn part(dbfs: f32) -> u8 {
    let part = (1. + dbfs / RANGE_DB).clamp(0., 1.);
    (part * 200.) as u8
}

impl Reading {
    pub fn new(level: Option<Level>, speaking: bool, device_open: bool) -> Self {
        Self {
            rms: level.map_or(0, |l| part(l.rms_dbfs)),
            hold: level.map_or(0, |l| part(l.hold_dbfs)),
            speaking,
            available: level.is_some() || !device_open,
        }
    }
}

/// The level bar, with the highest recent level as a line.
pub fn meter(reading: Reading, height: f32) -> Div {
    let (rms, hold) = (
        f32::from(reading.rms) / 200.,
        f32::from(reading.hold) / 200.,
    );
    // 6 dB below full scale is close to clipping for a talkback signal.
    let fill = if hold > 0.9 {
        theme::DANGER
    } else {
        theme::ACCENT
    };
    div()
        .relative()
        .w_full()
        .h(px(height))
        .rounded(px(3.))
        .overflow_hidden()
        .bg(color(theme::BACKGROUND))
        .child(div().h_full().w(relative(rms)).bg(color(fill)))
        .when(hold > 0., |el| {
            el.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(hold.min(0.985)))
                    .w(px(3.))
                    .bg(color(theme::TEXT)),
            )
        })
}

pub struct Strip {
    state: Entity<AppState>,
    meters: Arc<Meters>,
    readings: Vec<Reading>,
    pan: PanState,
    _tick: Task<()>,
    _subscription: Subscription,
}

/// Columns and rows for this many chips.
fn grid(chips: usize, width: Pixels) -> (usize, usize) {
    let gap = kit::GAP.as_f32();
    let free = width.as_f32() - 2. * PADDING + gap;
    let columns = ((free / (MIN_CHIP_WIDTH + gap)) as usize).clamp(1, chips.max(1));
    (columns, chips.max(1).div_ceil(columns))
}

impl Strip {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, Self::tick).is_err() {
                    break;
                }
            }
        });
        Self {
            meters: state.read(cx).backend.meters(),
            readings: Vec::new(),
            pan: PanState::default(),
            _tick: tick,
            _subscription: cx.observe(&state, |_, _, cx| cx.notify()),
            state,
        }
    }

    pub fn rows(chips: usize, width: Pixels) -> usize {
        grid(chips, width).1
    }

    /// The strip shows two rows, or one when something else needs the room, and a part of the next,
    /// which tells that it scrolls.
    pub fn height(chips: usize, width: Pixels, tight: bool) -> Pixels {
        let (_, rows) = grid(chips, width);
        let gap = kit::GAP.as_f32();
        let most = if tight { 1 } else { 2 };
        let (chip, padding) = if tight {
            (TIGHT_CHIP_HEIGHT, TIGHT_PADDING)
        } else {
            (CHIP_HEIGHT, PADDING)
        };
        let shown = if rows <= most {
            rows as f32
        } else {
            most as f32 + 0.25
        };
        px(shown * chip + (shown.ceil() - 1.) * gap + 2. * padding)
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let open = self.meters.channels() > 0;
        let readings: Vec<_> = self
            .state
            .read(cx)
            .config
            .channels
            .iter()
            .map(|c| {
                Reading::new(
                    self.meters.level(c.index),
                    self.meters.is_speaking(c.index),
                    open,
                )
            })
            .collect();
        if readings != self.readings {
            self.readings = readings;
            cx.notify();
        }
    }

    fn chip(
        &self,
        channel: &ChannelConfig,
        reading: Reading,
        width: Pixels,
        tight: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let s = t(cx);
        let state = self.state.read(cx);
        let tint = channel_color(&state.config, channel.index);
        let index = channel.index;
        let speaking = reading.speaking && channel.enabled;
        let only = state.log.read(cx).filter() == Some(index);
        let note = if !channel.enabled {
            Some(s.channel_off)
        } else if !reading.available {
            Some(s.channel_missing)
        } else {
            None
        };
        // About how many letters of the normal size fit beside the mark and the number.
        let letters = (width - px(78.)) / (text(17., cx) * 0.68);
        let long = channel.name.chars().count() as f32 > letters;
        let label = if speaking {
            SharedString::from(format!("{}, {}", channel.name, s.speaking))
        } else {
            channel.name.clone().into()
        };
        let height = if tight {
            TIGHT_CHIP_HEIGHT
        } else {
            CHIP_HEIGHT
        };
        // Without a meter there is a word, and the name has one line less.
        let one_line = tight && note.is_some();
        kit::target(format!("channel-{index}"), height)
            .role(Role::Button)
            .aria_label(label)
            .w(width)
            .h(px(height))
            .px_3()
            .bg(if speaking {
                color(theme::CARD).blend(tint.opacity(0.28))
            } else {
                color(theme::CARD)
            })
            .border_color(if only || speaking {
                tint
            } else {
                color(theme::CARD)
            })
            .active(|s| s.bg(color(theme::PRESSED)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state
                    .update(cx, |state, cx| state.open(Sheet::Channel(index, None), cx));
            }))
            .child(
                kit::column()
                    .w_full()
                    .when(!tight, |el| el.gap_1p5())
                    .child(
                        row()
                            .w_full()
                            .h(px(if one_line { 24. } else { 34. }))
                            .gap_2()
                            .child(if speaking {
                                icon(IconName::AudioLines, 22., tint).into_any_element()
                            } else {
                                row()
                                    .size(px(22.))
                                    .flex_shrink_0()
                                    .justify_center()
                                    .child(div().size(px(14.)).rounded_full().bg(tint))
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .map(|el| {
                                        if one_line {
                                            el.truncate()
                                                .text_size(px(theme::MIN_TEXT_PX))
                                                .line_height(px(17.))
                                        } else if long {
                                            el.line_clamp(2)
                                                .text_ellipsis()
                                                .text_size(px(theme::MIN_TEXT_PX))
                                                .line_height(px(17.))
                                        } else {
                                            el.truncate()
                                                .text_size(text(17., cx))
                                                .line_height(relative(1.3))
                                        }
                                    })
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if channel.enabled {
                                        color(theme::TEXT)
                                    } else {
                                        color(theme::MUTED_TEXT)
                                    })
                                    .child(channel.name.clone()),
                            )
                            // Names can start alike; the number on the device cannot.
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(theme::MIN_TEXT_PX))
                                    .font_features(theme::tabular())
                                    .text_color(color(theme::SOFT_TEXT))
                                    .child(index.to_string()),
                            )
                            .when(!channel.alerts && channel.enabled, |el| {
                                el.child(icon(IconName::BellOff, 20., color(theme::MUTED_TEXT)))
                            }),
                    )
                    .child(match note {
                        Some(note) => div()
                            .truncate()
                            .text_size(px(theme::MIN_TEXT_PX))
                            .line_height(px(16.))
                            .text_color(color(theme::MUTED_TEXT))
                            .child(note),
                        None => meter(reading, if tight { 6. } else { 12. }),
                    }),
            )
    }
}

impl Render for Strip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = self.state.read(cx).config.clone();
        let base = div()
            .size_full()
            .bg(color(theme::BACKGROUND))
            .border_b_1()
            .border_color(color(theme::BORDER));
        if config.channels.is_empty() {
            let s = t(cx);
            return base.child(
                row()
                    .size_full()
                    .px(px(PADDING))
                    .gap_3()
                    .child(kit::muted(s.no_channels, cx).flex_1())
                    .child(
                        kit::Btn::new("strip-add")
                            .icon(IconName::Plus)
                            .label(s.add_channels)
                            .big()
                            .on_tap(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |state, cx| {
                                    state.open(Sheet::Settings(Tab::Input), cx)
                                });
                            })),
                    ),
            );
        }
        let width = window.viewport_size().width;
        let tight = self.state.read(cx).needs_room(window.viewport_size(), cx);
        let padding = if tight { TIGHT_PADDING } else { PADDING };
        let (columns, rows) = grid(config.channels.len(), width);
        let gap = kit::GAP;
        let free = width - px(2. * padding) - gap * (columns as f32 - 1.);
        let chip_width = (free / columns as f32).floor();
        let chips: Vec<_> = config
            .channels
            .iter()
            .enumerate()
            .map(|(ix, channel)| {
                let reading = self.readings.get(ix).copied().unwrap_or(Reading {
                    available: true,
                    ..Default::default()
                });
                self.chip(channel, reading, chip_width, tight, cx)
                    .into_any_element()
            })
            .collect();
        let chips = div()
            .id("strip")
            .size_full()
            .p(px(padding))
            .pb(px(padding) - kit::GAP)
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(gap)
            .content_start()
            .children(chips);
        // Outside of what scrolls, so that a chip cut in half keeps its distance from the log.
        let base = base.pb(kit::GAP);
        // Two rows can be higher than the place they get.
        if rows > 1 {
            base.child(pannable(&self.pan, chips.overflow_y_scroll()))
        } else {
            base.child(chips)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_cover_the_meter_range() {
        assert_eq!(part(-120.), 0);
        assert_eq!(part(-60.), 0);
        assert_eq!(part(-30.), 100);
        assert_eq!(part(3.), 200);
        let missing = Reading::new(None, false, true);
        assert!(!missing.available);
        assert!(Reading::new(None, false, false).available);
    }

    #[test]
    fn chips_wrap_and_the_height_stays_limited() {
        assert_eq!(grid(5, px(1280.)), (5, 1));
        assert_eq!(grid(5, px(760.)), (4, 2));
        assert_eq!(grid(0, px(760.)), (1, 1));
        assert_eq!(grid(3, px(100.)), (1, 3));
        assert_eq!(Strip::height(5, px(1280.), false), px(100.));
        assert!(Strip::height(64, px(760.), false) < px(232.));
    }
}
