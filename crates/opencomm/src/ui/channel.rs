//! Everything about one channel, in a sheet.

use super::{
    i18n::{fill, t},
    kit::{self, Btn, GAP, SliderDrag, Stepper, SwitchRow, Tone, heading, icon, muted, row},
    pan::{PanState, pannable},
    state::{AppState, Confirm},
    strip::{Reading, meter},
    theme::{self, color, text},
};
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_kit_assets::IconName;
use opencomm_core::{
    api::ChannelPatch, config::MAX_CHANNEL_NAME_CHARS, levels::Meters, model::ChannelIndex,
};
use std::{sync::Arc, time::Duration};

const GATE_MIN: f64 = -100.;
const GATE_MAX: f64 = -10.;
/// Where a fixed gate starts, between the noise of a dynamic microphone and speech.
const GATE_START: f64 = -45.;

/// The live level under the gate slider.
struct LevelView {
    meters: Arc<Meters>,
    channel: ChannelIndex,
    reading: Reading,
    dbfs: Option<i32>,
    _tick: Task<()>,
}

impl LevelView {
    fn new(meters: Arc<Meters>, channel: ChannelIndex, cx: &mut Context<Self>) -> Self {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(66))
                    .await;
                if this.update(cx, Self::tick).is_err() {
                    break;
                }
            }
        });
        Self {
            meters,
            channel,
            reading: Reading::default(),
            dbfs: None,
            _tick: tick,
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let level = self.meters.level(self.channel);
        let open = self.meters.channels() > 0;
        let reading = Reading::new(level, false, open);
        let dbfs = level
            .filter(|l| l.rms_dbfs > -100.)
            .map(|l| l.rms_dbfs.round() as i32);
        if (reading, dbfs) != (self.reading, self.dbfs) {
            self.reading = reading;
            self.dbfs = dbfs;
            cx.notify();
        }
    }
}

impl Render for LevelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let label = match self.dbfs {
            Some(dbfs) => fill(s.level_now, &[&dbfs.to_string()]),
            None => s.level_none.into(),
        };
        row()
            .w_full()
            .gap_4()
            .child(meter(self.reading, 20.).flex_1().bg(color(theme::SURFACE)))
            .child(
                div()
                    .w(px(130.))
                    .text_size(text(16., cx))
                    .font_features(theme::tabular())
                    .child(label),
            )
    }
}

pub struct ChannelView {
    state: Entity<AppState>,
    channel: ChannelIndex,
    name: Entity<InputState>,
    /// What the app wrote into the field. Only another text is what the user typed.
    filled: String,
    level: Entity<LevelView>,
    gate: SliderDrag,
    pan: PanState,
    /// Its name must not be saved any more: that would add the channel again.
    removed: bool,
    _subscriptions: Vec<Subscription>,
}

impl ChannelView {
    pub fn new(
        state: Entity<AppState>,
        channel: ChannelIndex,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app = state.read(cx);
        let name = app
            .config
            .channel(channel)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let meters = app.backend.meters();
        let filled = name.clone();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
        Self {
            level: cx.new(|cx| LevelView::new(meters, channel, cx)),
            _subscriptions: vec![
                cx.observe_in(&state, window, |this, _, window, cx| {
                    this.follow_name(window, cx);
                    cx.notify();
                }),
                cx.subscribe(&name, |this, _, event, cx| match event {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => this.save_name(cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }),
            ],
            state,
            channel,
            name,
            filled,
            gate: SliderDrag::default(),
            pan: PanState::default(),
            removed: false,
        }
    }

    /// Shows a name that an agent or the file changed, unless the user typed another one.
    fn follow_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = &self.state.read(cx).config;
        let Some(saved) = config.channel(self.channel).map(|c| c.name.clone()) else {
            return;
        };
        if saved == self.filled {
            return;
        }
        let shown = self.name.read(cx).value();
        if shown.trim() == saved {
            self.filled = saved;
        } else if shown == self.filled {
            self.filled = saved.clone();
            self.name
                .update(cx, |name, cx| name.set_value(saved, window, cx));
        }
    }

    /// The typed name when it is valid and differs from the saved one.
    fn typed_name(&self, cx: &Context<Self>) -> Option<String> {
        let typed = self.name.read(cx).value();
        if typed == self.filled {
            return None;
        }
        let name: String = typed.trim().chars().take(MAX_CHANNEL_NAME_CHARS).collect();
        let saved = self.state.read(cx).config.channel(self.channel)?;
        (!name.is_empty() && name != saved.name).then_some(name)
    }

    pub fn save_name(&mut self, cx: &mut Context<Self>) {
        if !self.removed
            && let Some(name) = self.typed_name(cx)
        {
            self.change(cx, |patch| patch.name = Some(name));
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut ChannelPatch)) {
        let mut patch = ChannelPatch::new(self.channel);
        edit(&mut patch);
        self.state
            .update(cx, |state, cx| state.patch_channel(patch, cx));
    }

    fn set_gate(&mut self, gate: Option<f64>, cx: &mut Context<Self>) {
        let gate = gate.map(|db| db.round().clamp(GATE_MIN, GATE_MAX));
        self.change(cx, |patch| patch.gate_dbfs = Some(gate));
    }

    fn colors(&self, current: u32, automatic: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let swatches: Vec<_> = theme::CHANNEL_COLORS
            .iter()
            .enumerate()
            .map(|(ix, hex)| {
                let hex = *hex;
                let chosen = hex == current && !automatic;
                kit::target(format!("color-{ix}"), kit::PRIMARY_TARGET)
                    .role(Role::RadioButton)
                    .aria_label(fill(s.color_n, &[&(ix + 1).to_string()]))
                    .aria_selected(chosen)
                    .w(px(kit::PRIMARY_TARGET))
                    .justify_center()
                    .border_color(color(if chosen { theme::TEXT } else { hex }))
                    .bg(color(hex))
                    .active(|s| s.opacity(0.6))
                    .when(chosen, |el| {
                        el.child(icon(IconName::Check, 30., color(theme::ON_FILL)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change(cx, |patch| patch.color = Some(theme::hex(hex)));
                    }))
            })
            .collect();
        let channel = self.channel;
        let auto = Btn::new("color-auto")
            .label(s.color_auto)
            .big()
            .option(automatic)
            .on_tap(cx.listener(move |this, _, _, cx| {
                this.state.update(cx, |state, cx| {
                    state.edit_channels(cx, |channels| {
                        if let Some(c) = channels.iter_mut().find(|c| c.index == channel) {
                            c.color = None;
                        }
                    });
                });
            }));
        row().flex_wrap().gap(GAP).child(auto).children(swatches)
    }

    fn gate_controls(&self, gate: Option<f64>, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let modes = row()
            .gap(GAP)
            .child(
                Btn::new("gate-auto")
                    .label(s.gate_auto)
                    .big()
                    .grow()
                    .option(gate.is_none())
                    .on_tap(cx.listener(|this, _, _, cx| this.set_gate(None, cx))),
            )
            .child(
                Btn::new("gate-manual")
                    .label(s.gate_manual)
                    .big()
                    .grow()
                    .option(gate.is_some())
                    .on_tap(cx.listener(move |this, _, _, cx| {
                        this.set_gate(Some(gate.unwrap_or(GATE_START)), cx);
                    })),
            );
        let range = GATE_MAX - GATE_MIN;
        kit::column()
            .gap_4()
            .child(modes)
            .when_some(gate, |el, db| {
                let view = cx.weak_entity();
                let step = {
                    let view = view.clone();
                    move |direction: f64, _: &mut Window, cx: &mut gpui::App| {
                        let _ = view.update(cx, |this, cx| this.set_gate(Some(db + direction), cx));
                    }
                };
                el.child(
                    row()
                        .gap_3()
                        .child(kit::slider(
                            "gate",
                            ((db - GATE_MIN) / range) as f32,
                            &self.gate,
                            move |value, _, cx| {
                                let db = GATE_MIN + f64::from(value) * range;
                                let _ = view.update(cx, |this, cx| this.set_gate(Some(db), cx));
                            },
                        ))
                        .child(
                            Stepper {
                                id: "gate-step",
                                value: format!("{db:.0} dB").into(),
                                minus: s.decrease.into(),
                                plus: s.increase.into(),
                                can_minus: db > GATE_MIN,
                                can_plus: db < GATE_MAX,
                            }
                            .render(step, cx),
                        ),
                )
            })
            .child(self.level.clone())
    }
}

impl Render for ChannelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let state = self.state.read(cx);
        let position = state
            .config
            .channels
            .iter()
            .position(|c| c.index == self.channel);
        let Some((position, channel)) =
            position.and_then(|ix| Some((ix, state.config.channels.get(ix)?.clone())))
        else {
            // Removed here or by an agent.
            return div()
                .p_5()
                .child(muted(s.error_not_found, cx))
                .into_any_element();
        };
        let only = state.log.read(cx).filter() == Some(self.channel);
        let automatic = theme::configured_color(&channel).is_none();
        let current =
            theme::configured_color(&channel).unwrap_or_else(|| theme::automatic_color(position));
        let remove = Confirm::RemoveChannel(self.channel);
        let armed = state.is_armed(&remove);
        let changed = self.typed_name(cx).is_some();
        let index = self.channel;
        let number: SharedString = fill(s.channel_n, &[&index.to_string()]).into();

        let list = div()
            .id("channel-sheet")
            .size_full()
            .overflow_y_scroll()
            .child(
                kit::column()
                    .w_full()
                    .p_4()
                    .gap_3()
                    .child(muted(number, cx))
                    .child(
                        SwitchRow::new(
                            "channel-listen",
                            s.listen,
                            channel.enabled,
                            cx.listener({
                                let on = channel.enabled;
                                move |this, _, _, cx| this.change(cx, |p| p.enabled = Some(!on))
                            }),
                        )
                        .help(s.listen_help),
                    )
                    .child(
                        SwitchRow::new(
                            "channel-alerts",
                            s.channel_alerts,
                            channel.alerts,
                            cx.listener({
                                let on = channel.alerts;
                                move |this, _, _, cx| this.change(cx, |p| p.alerts = Some(!on))
                            }),
                        )
                        .help(s.channel_alerts_help),
                    )
                    .child(
                        SwitchRow::new(
                            "channel-only",
                            s.only_this,
                            only,
                            cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |state, cx| {
                                    state.set_filter((!only).then_some(index), cx)
                                });
                            }),
                        )
                        .help(s.only_this_help),
                    )
                    .child(heading(s.name, cx))
                    .child(
                        row()
                            .gap(GAP)
                            .child(kit::field("channel-name", &self.name, s.name))
                            .when(changed, |el| {
                                el.child(
                                    Btn::new("channel-save")
                                        .label(s.save)
                                        .tone(Tone::Primary)
                                        .big()
                                        .on_tap(cx.listener(|this, _, _, cx| this.save_name(cx))),
                                )
                            }),
                    )
                    .child(heading(s.color, cx))
                    .child(self.colors(current, automatic, cx))
                    .child(heading(s.gate, cx))
                    .child(muted(s.gate_help, cx))
                    .child(self.gate_controls(channel.gate_dbfs, cx))
                    .child(
                        div().pt_5().child(
                            Btn::new("channel-remove")
                                .icon(IconName::Trash)
                                .label(if armed {
                                    s.remove_channel_confirm
                                } else {
                                    s.remove_channel
                                })
                                .big()
                                .tone(if armed { Tone::Danger } else { Tone::Neutral })
                                .on_tap(cx.listener(move |this, _, _, cx| {
                                    let remove = Confirm::RemoveChannel(index);
                                    this.removed = this
                                        .state
                                        .update(cx, |state, cx| state.confirm(remove, cx));
                                    if !this.removed {
                                        return;
                                    }
                                    this.state.update(cx, |state, cx| {
                                        state.edit_channels(cx, |channels| {
                                            channels.retain(|c| c.index != index);
                                        });
                                        if state.log.read(cx).filter() == Some(index) {
                                            state.set_filter(None, cx);
                                        }
                                        state.close_sheet(cx);
                                    });
                                })),
                        ),
                    ),
            );
        pannable(&self.pan, list)
    }
}
