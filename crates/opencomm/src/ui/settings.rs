//! The settings sheet. It keeps only what is being typed or dragged; everything else is the
//! configuration of the backend.

use super::{
    i18n::{fill, kilohertz, megabytes, model_note, t},
    kit::{
        self, Btn, GAP, SliderDrag, Stepper, SwitchRow, Tone, choice, heading, icon, label_block,
        muted, row,
    },
    pan::{PanState, pannable},
    state::{AppState, Confirm, Sheet, Tab},
    strip::{Reading, meter},
    theme::{self, Look, channel_color, color, text},
};
use gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_kit_assets::IconName;
use opencomm_core::{
    MAX_CHANNELS,
    api::{ChannelPatch, ExportFormat, Folder, ModelInfo, Request, SetInput},
    config::{AUTO_OUTPUT, Keyword, McpAccess, TimeFormat, UiLanguage},
    levels::Meters,
    model::ChannelIndex,
    status::{McpHttpState, ModelState, PermissionState},
};
use serde_json::{Value, json};
use std::{collections::HashMap, rc::Rc, sync::Arc, time::Duration};

const VOLUME_STEP: f64 = 0.05;
/// The lowest and highest port that the configuration accepts.
const PORTS: (u16, u16) = (1024, 65535);

pub struct SettingsView {
    state: Entity<AppState>,
    pans: HashMap<Tab, PanState>,
    vocabulary: Entity<InputState>,
    keyword: Entity<InputState>,
    title: Entity<InputState>,
    volume: SliderDrag,
    sensitivity: SliderDrag,
    /// Chosen but not applied: applying it disconnects the agents.
    port: Option<u16>,
    levels: Entity<ChannelGrid>,
    _subscriptions: Vec<Subscription>,
}

impl std::hash::Hash for Tab {
    fn hash<H: std::hash::Hasher>(&self, hasher: &mut H) {
        (*self as u8).hash(hasher);
    }
}

/// The value as the user sees it: 0.1 + 0.2 must not reach the file as 0.30000000000000004.
fn hundredths(value: f64) -> f64 {
    (value * 100.).round() / 100.
}

impl SettingsView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = t(cx);
        let mut field = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let vocabulary = field(s.vocabulary_placeholder);
        let keyword = field(s.keyword_placeholder);
        let title = field(s.session_title_placeholder);
        let subscriptions = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.subscribe_in(&vocabulary, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_word(window, cx);
                }
            }),
            cx.subscribe_in(&keyword, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_keyword(window, cx);
                }
            }),
        ];
        Self {
            pans: Tab::ALL
                .into_iter()
                .map(|tab| (tab, PanState::default()))
                .collect(),
            vocabulary,
            keyword,
            title,
            volume: SliderDrag::default(),
            sensitivity: SliderDrag::default(),
            port: None,
            levels: cx.new(|cx| ChannelGrid::new(state.clone(), cx)),
            state,
            _subscriptions: subscriptions,
        }
    }

    fn act(&self, cx: &mut Context<Self>, act: impl FnOnce(&mut AppState, &mut Context<AppState>)) {
        self.state.update(cx, act);
    }

    fn patch(&self, patch: Value, cx: &mut Context<Self>) {
        self.act(cx, |state, cx| state.patch(patch, cx));
    }

    /// Reads and empties a field.
    fn take(
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let typed = field.read(cx).value().trim().to_owned();
        if typed.is_empty() {
            return None;
        }
        field.update(cx, |field, cx| field.set_value("", window, cx));
        Some(typed)
    }

    fn add_word(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(word) = Self::take(&self.vocabulary, window, cx) {
            let mut words = self.state.read(cx).config.transcription.vocabulary.clone();
            if !words.contains(&word) {
                words.push(word);
                self.act(cx, |state, cx| state.set_vocabulary(words, cx));
            }
        }
    }

    fn add_keyword(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(word) = Self::take(&self.keyword, window, cx) {
            let mut keywords = self.state.read(cx).config.alerts.keywords.clone();
            if keywords.iter().all(|k| k.word != word) {
                keywords.push(Keyword::new(word));
                self.act(cx, |state, cx| state.set_keywords(json!(keywords), cx));
            }
        }
    }

    /// A row that switches one boolean of the configuration.
    fn toggle(
        &self,
        id: &'static str,
        label: &'static str,
        help: Option<&'static str>,
        on: bool,
        patch: fn(bool) -> Value,
        cx: &mut Context<Self>,
    ) -> SwitchRow {
        let row = SwitchRow::new(
            id,
            label,
            on,
            cx.listener(move |this, _, _, cx| this.patch(patch(!on), cx)),
        );
        match help {
            Some(help) => row.help(help),
            None => row,
        }
    }

    /// A few options side by side, each with the patch that chooses it.
    fn segments<const N: usize>(
        &self,
        id: &'static str,
        options: [(&'static str, bool, Value); N],
        cx: &mut Context<Self>,
    ) -> Div {
        let buttons: Vec<_> = options
            .into_iter()
            .enumerate()
            .map(|(ix, (label, chosen, patch))| {
                Btn::new(format!("{id}-{ix}"))
                    .label(label)
                    .big()
                    .grow()
                    .option(chosen)
                    .on_tap(cx.listener(move |this, _, _, cx| {
                        if !chosen {
                            this.patch(patch.clone(), cx);
                        }
                    }))
            })
            .collect();
        row().w_full().gap(GAP).children(buttons)
    }

    /// Words with a remove button. Removing takes two taps.
    fn chips(
        &self,
        id: &'static str,
        words: Vec<String>,
        action: fn(String) -> Confirm,
        remove: fn(&mut AppState, &str, &mut Context<AppState>),
        cx: &mut Context<Self>,
    ) -> Div {
        let s = t(cx);
        let state = self.state.read(cx);
        let chips: Vec<_> = words
            .into_iter()
            .enumerate()
            .map(|(ix, word)| {
                let armed = state.is_armed(&action(word.clone()));
                Btn::new(format!("{id}-{ix}"))
                    .icon(if armed { IconName::Trash } else { IconName::X })
                    .label(if armed {
                        fill(s.remove_item_confirm, &[&word])
                    } else {
                        word.clone()
                    })
                    .name(fill(s.remove_item, &[&word]))
                    .tone(if armed { Tone::Danger } else { Tone::Neutral })
                    .on_tap(cx.listener(move |this, _, _, cx| {
                        this.act(cx, |state, cx| {
                            if state.confirm(action(word.clone()), cx) {
                                remove(state, &word, cx);
                            }
                        });
                    }))
            })
            .collect();
        row().flex_wrap().gap(GAP).children(chips)
    }

    fn tabs(&self, current: Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let tabs: Vec<_> = Tab::ALL
            .into_iter()
            .map(|tab| {
                let (name, label) = match tab {
                    Tab::Input => (IconName::Cable, s.tab_input),
                    Tab::Transcription => (IconName::AudioLines, s.tab_transcription),
                    Tab::Alerts => (IconName::Bell, s.tab_alerts),
                    Tab::Display => (IconName::Monitor, s.tab_display),
                    Tab::Agents => (IconName::Bot, s.tab_agents),
                    Tab::Session => (IconName::FileText, s.tab_session),
                };
                Btn::new(format!("tab-{}", tab as u8))
                    .icon(name)
                    .label(label)
                    .stacked()
                    .grow()
                    .selected(tab == current)
                    .on_tap(cx.listener(move |this, _, _, cx| {
                        this.act(cx, |state, cx| state.open(Sheet::Settings(tab), cx));
                    }))
            })
            .collect();
        row()
            .flex_shrink_0()
            .p_3()
            .gap(GAP)
            .bg(color(theme::CARD))
            .border_b_1()
            .border_color(color(theme::BORDER))
            .children(tabs)
    }

    // ---- Input ----

    fn input_tab(&self, cx: &mut Context<Self>) -> Div {
        let s = t(cx);
        let state = self.state.read(cx);
        let config = state.config.clone();
        let wanted = config.input.device.clone();
        let chosen = wanted
            .as_deref()
            .and_then(|wanted| state.devices.find_input(wanted).ok())
            .map(|d| d.id.clone());
        let running = state.capture.state.is_active();
        let mut devices: Vec<AnyElement> = Vec::new();
        for (ix, device) in state.devices.inputs.iter().enumerate() {
            let selected = chosen.as_ref() == Some(&device.id);
            let id = device.id.clone();
            let armed = state.is_armed(&Confirm::SwitchDevice(id.clone()));
            let details = fill(
                if device.channels == 1 {
                    s.device_details_one
                } else {
                    s.device_details
                },
                &[
                    &device.channels.to_string(),
                    &kilohertz(device.sample_rate_hz),
                ],
            );
            let tapped = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                if selected {
                    return;
                }
                this.act(cx, |state, cx| {
                    // Changing the input of a running show interrupts it.
                    if !running || state.confirm(Confirm::SwitchDevice(id.clone()), cx) {
                        let request = SetInput {
                            device: Some(id.clone()),
                            ..Default::default()
                        };
                        state.send(Request::SetInput(request), cx);
                    }
                });
            });
            let help = if armed {
                s.switch_device_confirm.into()
            } else {
                details.into()
            };
            devices.push(
                choice(format!("device-{ix}"), selected, Some(Rc::new(tapped)))
                    .when(armed, |el| el.border_color(color(theme::WARNING)))
                    .child(label_block(device.name.clone(), Some(help), cx))
                    .into_any_element(),
            );
        }
        let nothing = devices.is_empty();
        if let Some(missing) = wanted.filter(|_| chosen.is_none()) {
            let name = state.capture.device_name.clone().unwrap_or(missing);
            devices.insert(
                0,
                row()
                    .w_full()
                    .min_h(px(64.))
                    .px_4()
                    .gap_4()
                    .rounded(kit::RADIUS)
                    .border_2()
                    .border_color(color(theme::WARNING))
                    .bg(color(theme::CARD))
                    .child(icon(IconName::Unplug, 28., color(theme::WARNING)))
                    .child(label_block(name, Some(s.device_missing.into()), cx))
                    .into_any_element(),
            );
        }
        let channels: Vec<_> = config
            .channels
            .iter()
            .map(|channel| {
                let index = channel.index;
                let on = channel.enabled;
                let details = fill(s.channel_n, &[&index.to_string()]);
                row()
                    .w_full()
                    .gap(GAP)
                    .child(
                        kit::target(format!("edit-{index}"), 64.)
                            .flex_1()
                            .min_w_0()
                            .gap_4()
                            .px_4()
                            .bg(color(theme::CARD))
                            .active(|s| s.bg(color(theme::PRESSED)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(22.))
                                    .rounded_full()
                                    .bg(channel_color(&config, index)),
                            )
                            .child(label_block(channel.name.clone(), Some(details.into()), cx))
                            .child(
                                row()
                                    .gap_1()
                                    .text_size(text(16., cx))
                                    .text_color(color(theme::SOFT_TEXT))
                                    .child(s.edit)
                                    .child(icon(
                                        IconName::ChevronRight,
                                        24.,
                                        color(theme::SOFT_TEXT),
                                    )),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.act(cx, |state, cx| {
                                    state.open(Sheet::Channel(index, Some(Tab::Input)), cx)
                                });
                            })),
                    )
                    .child(
                        kit::target(format!("listen-{index}"), 64.)
                            .role(gpui::Role::Switch)
                            .aria_label(format!("{}: {}", channel.name, s.listen))
                            .flex_shrink_0()
                            .justify_center()
                            .px_4()
                            .bg(color(theme::CARD))
                            .active(|s| s.bg(color(theme::PRESSED)))
                            .child(kit::switch_mark(on))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.act(cx, |state, cx| {
                                    let mut patch = ChannelPatch::new(index);
                                    patch.enabled = Some(!on);
                                    state.patch_channel(patch, cx);
                                });
                            })),
                    )
            })
            .collect();
        kit::column()
            .gap_3()
            .child(
                row().child(heading(s.input_device, cx).flex_1()).child(
                    Btn::new("devices-refresh")
                        .icon(IconName::RefreshCw)
                        .label(s.refresh)
                        .on_tap(cx.listener(|this, _, _, cx| {
                            this.act(cx, |state, cx| state.refresh_devices(cx));
                        })),
                ),
            )
            .when(nothing, |el| el.child(muted(s.no_devices, cx)))
            .children(devices)
            .child(self.toggle(
                "auto-start",
                s.auto_start,
                None,
                config.input.auto_start,
                |on| json!({ "input": { "auto_start": on } }),
                cx,
            ))
            .child(heading(s.channels, cx))
            .children(channels)
            .child(heading(s.add_channel, cx))
            .child(self.levels.clone())
    }

    // ---- Transcription ----

    fn model_card(&self, ix: usize, model: &ModelInfo, cx: &mut Context<Self>) -> AnyElement {
        let s = t(cx);
        let part = model.progress.unwrap_or_default();
        let percent = format!("{:.0}", part * 100.);
        let state_text = match model.state {
            ModelState::NotDownloaded if part > 0. => fill(s.model_partial, &[&percent]),
            ModelState::NotDownloaded => s.model_not_downloaded.into(),
            ModelState::Downloading => fill(s.model_downloading, &[&percent]),
            ModelState::Downloaded => s.model_downloaded.into(),
            ModelState::Loading => s.model_loading.into(),
            ModelState::Ready => s.model_ready.into(),
            ModelState::Failed => s.model_failed.into(),
        };
        let size = megabytes(model.size_bytes);
        let details = fill(
            s.model_memory,
            &[
                &size,
                &megabytes(u64::from(model.memory_mb) * 1_000_000),
                &state_text,
            ],
        );
        let note = model_note(model, Look::get(cx).lang).to_owned();
        let id = model.id.clone();
        let button = |name: &str, label: SharedString, tone| {
            Btn::new(format!("{name}-{ix}"))
                .label(label)
                .tone(tone)
                .big()
        };
        let transfer = match model.state {
            ModelState::NotDownloaded => {
                let id = id.clone();
                let tone = if model.active {
                    Tone::Primary
                } else {
                    Tone::Neutral
                };
                Some(
                    button("download", fill(s.download_size, &[&size]).into(), tone)
                        .icon(IconName::Download)
                        .on_tap(cx.listener(move |this, _, _, cx| {
                            this.act(cx, |state, cx| state.download(id.clone(), cx));
                        })),
                )
            }
            ModelState::Downloading => {
                let id = id.clone();
                Some(
                    button("cancel", s.cancel.into(), Tone::Neutral)
                        .icon(IconName::X)
                        .on_tap(cx.listener(move |this, _, _, cx| {
                            this.act(cx, |state, cx| state.cancel_download(id.clone(), cx));
                        })),
                )
            }
            ModelState::Failed => {
                let id = id.clone();
                Some(
                    button("retry", s.try_again.into(), Tone::Neutral)
                        .icon(IconName::RefreshCw)
                        .on_tap(cx.listener(move |this, _, _, cx| {
                            this.act(cx, |state, cx| state.download(id.clone(), cx));
                        })),
                )
            }
            _ => None,
        };
        let usable = !model.active
            && matches!(
                model.state,
                ModelState::Downloaded | ModelState::Ready | ModelState::Failed
            );
        kit::column()
            .w_full()
            .p_4()
            .gap_3()
            .rounded(kit::RADIUS)
            .border_2()
            .border_color(color(if model.active {
                theme::ACCENT
            } else {
                theme::CARD
            }))
            .bg(color(theme::CARD))
            .child(
                row()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(text(19., cx))
                            .font_weight(FontWeight::BOLD)
                            .child(model.name.clone()),
                    )
                    .when(model.active, |el| {
                        el.child(
                            row()
                                .gap_1()
                                .text_size(text(16., cx))
                                .text_color(color(theme::ACCENT))
                                .child(icon(IconName::Check, 22., color(theme::ACCENT)))
                                .child(s.in_use),
                        )
                    }),
            )
            .when(model.recommended, |el| {
                el.child(
                    row()
                        .gap_2()
                        .text_size(text(16., cx))
                        .child(icon(IconName::Star, 20., color(theme::WARNING)))
                        .child(s.recommended),
                )
            })
            .child(muted(details, cx))
            .children((!note.is_empty()).then(|| muted(note, cx)))
            .children(
                model
                    .error
                    .clone()
                    .map(|error| muted(error, cx).text_color(color(theme::DANGER_PRESSED))),
            )
            .when(model.state == ModelState::Downloading, |el| {
                el.child(kit::progress(part))
            })
            .when(transfer.is_some() || usable, |el| {
                el.child(row().gap(GAP).children(transfer).when(usable, |el| {
                    el.child(
                        button("use", s.use_model.into(), Tone::Neutral).on_tap(cx.listener(
                            move |this, _, _, cx| {
                                this.patch(json!({ "transcription": { "model": id } }), cx);
                            },
                        )),
                    )
                }))
            })
            .child(muted(
                if model.attribution.is_empty() {
                    model.license.clone()
                } else {
                    model.attribution.clone()
                },
                cx,
            ))
            .into_any_element()
    }

    fn transcription_tab(&self, cx: &mut Context<Self>) -> Div {
        let s = t(cx);
        let models = self.state.read(cx).models.clone();
        let vocabulary_models: Vec<_> = models
            .iter()
            .filter(|model| model.uses_vocabulary)
            .map(|model| model.name.as_str())
            .collect();
        let vocabulary_models = vocabulary_models.join(", ");
        let models: Vec<_> = models
            .iter()
            .enumerate()
            .map(|(ix, model)| self.model_card(ix, model, cx))
            .collect();
        let config = self.state.read(cx).config.clone();
        let sensitivity = config.vad.sensitivity;
        let set = |value: f64, cx: &mut Context<Self>, this: &mut Self| {
            let value = value.round().clamp(0., 100.) as u8;
            this.patch(json!({ "vad": { "sensitivity": value } }), cx);
        };
        let (view, stepped) = (cx.weak_entity(), cx.weak_entity());
        kit::column()
            .gap_3()
            .child(heading(s.model, cx))
            .child(muted(s.model_help, cx))
            .children(models)
            .child(heading(s.sensitivity, cx))
            .child(muted(s.sensitivity_help, cx))
            .child(
                row()
                    .gap_3()
                    .child(kit::slider(
                        "sensitivity",
                        f32::from(sensitivity) / 100.,
                        &self.sensitivity,
                        move |value, _, cx| {
                            let _ =
                                view.update(cx, |this, cx| set(f64::from(value) * 100., cx, this));
                        },
                    ))
                    .child(
                        Stepper {
                            id: "sensitivity-step",
                            value: format!("{sensitivity} %").into(),
                            minus: s.decrease.into(),
                            plus: s.increase.into(),
                            can_minus: sensitivity > 0,
                            can_plus: sensitivity < 100,
                        }
                        .render(
                            move |direction, _, cx| {
                                let next = f64::from(sensitivity) + direction * 5.;
                                let _ = stepped.update(cx, |this, cx| set(next, cx, this));
                            },
                            cx,
                        ),
                    ),
            )
            .child(heading(s.vocabulary, cx))
            .child(muted(fill(s.vocabulary_help, &[&vocabulary_models]), cx))
            .child(
                row()
                    .gap(GAP)
                    .child(kit::field("vocabulary-field", &self.vocabulary, cx))
                    .child(
                        Btn::new("vocabulary-add")
                            .icon(IconName::Plus)
                            .label(s.add)
                            .big()
                            .on_tap(cx.listener(|this, _, window, cx| this.add_word(window, cx))),
                    ),
            )
            .child(self.chips(
                "word",
                config.transcription.vocabulary.clone(),
                Confirm::RemoveWord,
                |state, word, cx| {
                    let mut words = state.config.transcription.vocabulary.clone();
                    words.retain(|w| w != word);
                    state.set_vocabulary(words, cx);
                },
                cx,
            ))
    }

    // ---- Alerts ----

    fn outputs(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let s = t(cx);
        let state = self.state.read(cx);
        let chosen = state.config.alerts.sound.device.clone();
        let option = |ix: usize,
                      id: String,
                      name: SharedString,
                      help: SharedString,
                      risky: bool,
                      cx: &mut Context<Self>| {
            let selected = chosen == id || (id != AUTO_OUTPUT && *name == *chosen);
            let armed = self
                .state
                .read(cx)
                .is_armed(&Confirm::UseOutput(id.clone()));
            let tapped = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                if selected {
                    return;
                }
                this.act(cx, |state, cx| {
                    // A sound in the PA during a show is the one thing that must never happen.
                    if !risky || state.confirm(Confirm::UseOutput(id.clone()), cx) {
                        state.patch(json!({ "alerts": { "sound": { "device": id } } }), cx);
                    }
                });
            });
            let help = if armed { s.output_confirm.into() } else { help };
            choice(format!("output-{ix}"), selected, Some(Rc::new(tapped)))
                .when(armed, |el| el.border_color(color(theme::WARNING)))
                .child(label_block(name, Some(help), cx))
                .when(risky, |el| {
                    el.child(icon(IconName::TriangleAlert, 26., color(theme::WARNING)))
                })
                .into_any_element()
        };
        let outputs = state.devices.outputs.clone();
        let mut rows = vec![option(
            0,
            AUTO_OUTPUT.into(),
            s.output_auto.into(),
            s.output_auto_help.into(),
            false,
            cx,
        )];
        for (ix, output) in outputs.into_iter().enumerate() {
            // The internal speakers are the first option already.
            if output.is_internal_speaker {
                continue;
            }
            let help = if output.is_default {
                s.output_default_warning
            } else {
                s.output_external_warning
            };
            rows.push(option(
                ix + 1,
                output.id,
                output.name.into(),
                help.into(),
                true,
                cx,
            ));
        }
        rows
    }

    fn alerts_tab(&self, cx: &mut Context<Self>) -> Div {
        let s = t(cx);
        let state = self.state.read(cx);
        let alerts = state.config.alerts.clone();
        let denied = matches!(
            state.permissions.notifications,
            PermissionState::Denied | PermissionState::Restricted
        );
        let volume = alerts.sound.volume;
        let (view, stepped) = (cx.weak_entity(), cx.weak_entity());
        let set = |value: f64, cx: &mut Context<Self>, this: &mut Self| {
            let value = hundredths(value.clamp(0., 1.));
            this.patch(json!({ "alerts": { "sound": { "volume": value } } }), cx);
        };
        let words = alerts.keywords.iter().map(|k| k.word.clone()).collect();
        let test =
            |id: &'static str, label: &'static str, keyword: bool, cx: &mut Context<Self>| {
                Btn::new(id)
                    .label(label)
                    .big()
                    .grow()
                    .on_tap(cx.listener(move |this, _, _, cx| {
                        this.act(cx, |state, cx| state.test_alert(keyword, cx));
                    }))
            };
        kit::column()
            .gap_3()
            .child(
                row()
                    .gap(GAP)
                    .child(test("test-alert", s.test_alert, false, cx))
                    .child(test("test-keyword", s.test_keyword, true, cx)),
            )
            .child(self.toggle(
                "alert-visual",
                s.alert_visual,
                Some(s.alert_visual_help),
                alerts.visual,
                |on| json!({ "alerts": { "visual": on } }),
                cx,
            ))
            .child(self.toggle(
                "alert-notification",
                s.alert_notification,
                Some(if denied {
                    s.notifications_denied
                } else {
                    s.alert_notification_help
                }),
                alerts.notification,
                |on| json!({ "alerts": { "notification": on } }),
                cx,
            ))
            .child(self.toggle(
                "alert-dock",
                s.alert_dock,
                Some(s.alert_dock_help),
                alerts.dock,
                |on| json!({ "alerts": { "dock": on } }),
                cx,
            ))
            .child(self.toggle(
                "alert-sound",
                s.alert_sound,
                Some(s.alert_sound_help),
                alerts.sound.enabled,
                |on| json!({ "alerts": { "sound": { "enabled": on } } }),
                cx,
            ))
            .when(alerts.sound.enabled, |el| {
                el.child(heading(s.sound_output, cx))
                    .child(muted(s.sound_output_help, cx))
                    .children(self.outputs(cx))
                    .child(heading(s.volume, cx))
                    .child(
                        row()
                            .gap_3()
                            .child(kit::slider(
                                "volume",
                                volume as f32,
                                &self.volume,
                                move |value, _, cx| {
                                    let _ =
                                        view.update(cx, |this, cx| set(f64::from(value), cx, this));
                                },
                            ))
                            .child(
                                Stepper {
                                    id: "volume-step",
                                    value: format!("{:.0} %", volume * 100.).into(),
                                    minus: s.decrease.into(),
                                    plus: s.increase.into(),
                                    can_minus: volume > 0.,
                                    can_plus: volume < 1.,
                                }
                                .render(
                                    move |direction, _, cx| {
                                        let next = volume + direction * VOLUME_STEP;
                                        let _ = stepped.update(cx, |this, cx| set(next, cx, this));
                                    },
                                    cx,
                                ),
                            ),
                    )
            })
            .child(heading(s.keywords, cx))
            .child(muted(s.keywords_help, cx))
            .child(
                row()
                    .gap(GAP)
                    .child(kit::field("keyword-field", &self.keyword, cx))
                    .child(
                        Btn::new("keyword-add")
                            .icon(IconName::Plus)
                            .label(s.add)
                            .big()
                            .on_tap(
                                cx.listener(|this, _, window, cx| this.add_keyword(window, cx)),
                            ),
                    ),
            )
            .child(self.chips(
                "keyword",
                words,
                Confirm::RemoveKeyword,
                |state, word, cx| {
                    let mut keywords = state.config.alerts.keywords.clone();
                    keywords.retain(|k| k.word != word);
                    state.set_keywords(json!(keywords), cx);
                },
                cx,
            ))
    }

    // ---- Display ----

    fn display_tab(&self, cx: &mut Context<Self>) -> Div {
        let s = t(cx);
        let ui = self.state.read(cx).config.ui.clone();
        let scale = theme::clamp_scale(ui.font_scale);
        let state = self.state.clone();
        kit::column()
            .gap_3()
            .child(heading(s.text_size, cx))
            .child(
                row()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::log_text(20., cx))
                            .line_height(relative(1.4))
                            .child(s.text_sample),
                    )
                    .child(
                        Stepper {
                            id: "size",
                            value: format!("{:.0} %", scale * 100.).into(),
                            minus: s.text_smaller.into(),
                            plus: s.text_bigger.into(),
                            can_minus: scale > theme::MIN_SCALE,
                            can_plus: scale < theme::MAX_SCALE,
                        }
                        .render(
                            move |direction, _, cx| {
                                state.update(cx, |state, cx| state.change_text_size(direction, cx));
                            },
                            cx,
                        ),
                    ),
            )
            .child(heading(s.time_format, cx))
            .child(self.segments(
                "time",
                [
                    (
                        s.hours_24,
                        ui.time_format == TimeFormat::H24,
                        json!({ "ui": { "time_format": TimeFormat::H24 } }),
                    ),
                    (
                        s.hours_12,
                        ui.time_format == TimeFormat::H12,
                        json!({ "ui": { "time_format": TimeFormat::H12 } }),
                    ),
                ],
                cx,
            ))
            .child(heading(s.language, cx))
            .child(self.segments(
                "language",
                [
                    (
                        s.language_auto,
                        ui.language == UiLanguage::Auto,
                        json!({ "ui": { "language": UiLanguage::Auto } }),
                    ),
                    (
                        // Each language in its own words, so that it can be found again.
                        "English",
                        ui.language == UiLanguage::En,
                        json!({ "ui": { "language": UiLanguage::En } }),
                    ),
                    (
                        "Español",
                        ui.language == UiLanguage::Es,
                        json!({ "ui": { "language": UiLanguage::Es } }),
                    ),
                ],
                cx,
            ))
            .child(self.toggle(
                "overlay-switch",
                s.overlay,
                Some(s.overlay_help),
                ui.compact_overlay,
                |on| json!({ "ui": { "compact_overlay": on } }),
                cx,
            ))
            .child(self.toggle(
                "on-top",
                s.on_top,
                Some(s.on_top_help),
                ui.always_on_top,
                |on| json!({ "ui": { "always_on_top": on } }),
                cx,
            ))
    }

    // ---- Agents ----

    fn agents_tab(&self, cx: &mut Context<Self>) -> Div {
        let s = t(cx);
        let state = self.state.read(cx);
        let mcp = state.config.mcp.clone();
        let status = state.mcp.clone();
        let port = self.port.unwrap_or(mcp.port);
        let (tint, line) = match status.state {
            McpHttpState::Disabled => (theme::MUTED_TEXT, s.agents_disabled.to_owned()),
            McpHttpState::Listening => (theme::ACCENT, status.url.unwrap_or_default()),
            McpHttpState::PortBusy => (
                theme::DANGER,
                status.detail.unwrap_or_else(|| s.status_agents_busy.into()),
            ),
            McpHttpState::Error => (
                theme::DANGER,
                status
                    .detail
                    .unwrap_or_else(|| s.status_agents_error.into()),
            ),
        };
        let view = cx.weak_entity();
        kit::column()
            .gap_3()
            .child(self.toggle(
                "agents",
                s.agents_enable,
                Some(s.agents_enable_help),
                mcp.enabled,
                |on| json!({ "mcp": { "enabled": on } }),
                cx,
            ))
            .child(
                row()
                    .px_4()
                    .gap_3()
                    .text_size(text(17., cx))
                    .child(
                        div()
                            .size(px(12.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(color(tint)),
                    )
                    .child(div().min_w_0().child(format!("{}: {line}", s.agents_state))),
            )
            .child(heading(s.access, cx))
            .child(muted(s.access_help, cx))
            .child(self.segments(
                "access",
                [
                    (
                        s.access_full,
                        mcp.access == McpAccess::Full,
                        json!({ "mcp": { "access": McpAccess::Full } }),
                    ),
                    (
                        s.access_read,
                        mcp.access == McpAccess::ReadOnly,
                        json!({ "mcp": { "access": McpAccess::ReadOnly } }),
                    ),
                ],
                cx,
            ))
            .child(heading(s.port, cx))
            .child(
                row()
                    .gap_3()
                    .child(
                        Stepper {
                            id: "port",
                            value: port.to_string().into(),
                            minus: s.decrease.into(),
                            plus: s.increase.into(),
                            can_minus: port > PORTS.0,
                            can_plus: port < PORTS.1,
                        }
                        .render(
                            move |direction, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    let next = i32::from(port) + direction as i32;
                                    this.port = u16::try_from(next).ok();
                                    cx.notify();
                                });
                            },
                            cx,
                        ),
                    )
                    .when(port != mcp.port, |el| {
                        el.child(
                            Btn::new("port-apply")
                                .label(s.apply)
                                .tone(Tone::Primary)
                                .big()
                                .on_tap(cx.listener(move |this, _, _, cx| {
                                    this.port = None;
                                    this.patch(json!({ "mcp": { "port": port } }), cx);
                                })),
                        )
                    }),
            )
            .child(heading(s.connect_agent, cx))
            .child(muted(s.copy_help, cx))
            .child(
                row()
                    .flex_wrap()
                    .gap(GAP)
                    .child(
                        Btn::new("copy-command")
                            .icon(IconName::Terminal)
                            .label(s.copy_command)
                            .big()
                            .on_tap(cx.listener(|this, _, _, cx| {
                                this.act(cx, |state, cx| state.copy_command(cx));
                            })),
                    )
                    .child(
                        Btn::new("copy-token")
                            .icon(IconName::KeyRound)
                            .label(s.copy_token)
                            .big()
                            .on_tap(cx.listener(|this, _, _, cx| {
                                this.act(cx, |state, cx| state.copy_token(cx));
                            })),
                    ),
            )
    }

    // ---- Session ----

    fn session_tab(&self, cx: &mut Context<Self>) -> Div {
        let s = t(cx);
        let state = self.state.read(cx);
        let save_audio = state.config.logging.save_audio_clips;
        let armed = state.is_armed(&Confirm::NewSession);
        let session = state.session.as_ref().map(|session| {
            let started = session
                .started_at
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string();
            let name = if session.title.is_empty() {
                started.clone()
            } else {
                session.title.clone()
            };
            let details = fill(
                s.session_details,
                &[&session.message_count.to_string(), &started],
            );
            label_block(name, Some(details.into()), cx).px_4()
        });
        let formats = [
            ("TXT", ExportFormat::Txt),
            ("CSV", ExportFormat::Csv),
            ("SRT", ExportFormat::Srt),
            ("JSON", ExportFormat::Json),
        ];
        let exports: Vec<_> = formats
            .into_iter()
            .map(|(label, format)| {
                Btn::new(format!("export-{label}"))
                    .label(label)
                    .big()
                    .grow()
                    .on_tap(cx.listener(move |this, _, _, cx| {
                        this.act(cx, |state, cx| state.export(format, cx));
                    }))
            })
            .collect();
        kit::column()
            .gap_3()
            .child(heading(s.session_current, cx))
            .children(session)
            .child(heading(s.export, cx))
            .child(muted(s.export_help, cx))
            .child(row().w_full().gap(GAP).children(exports))
            .child(
                row().child(
                    Btn::new("open-folder")
                        .icon(IconName::FolderOpen)
                        .label(s.open_folder)
                        .big()
                        .on_tap(cx.listener(|this, _, _, cx| {
                            this.act(cx, |state, cx| state.open_folder(Folder::Sessions, cx));
                        })),
                ),
            )
            .child(heading(s.session_new, cx))
            .child(muted(s.session_new_help, cx))
            .child(muted(s.session_title, cx))
            .child(
                row()
                    .gap(GAP)
                    .child(kit::field("session-title", &self.title, cx))
                    .child(
                        Btn::new("session-new")
                            .icon(IconName::Plus)
                            .label(if armed {
                                s.session_new_confirm
                            } else {
                                s.session_new
                            })
                            .big()
                            .tone(if armed { Tone::Danger } else { Tone::Neutral })
                            .on_tap(cx.listener(|this, _, window, cx| {
                                let confirmed = this
                                    .state
                                    .update(cx, |state, cx| state.confirm(Confirm::NewSession, cx));
                                if confirmed {
                                    let title = Self::take(&this.title, window, cx);
                                    this.act(cx, |state, cx| state.new_session(title, cx));
                                }
                            })),
                    ),
            )
            .child(self.toggle(
                "save-audio",
                s.save_audio,
                Some(s.save_audio_help),
                save_audio,
                |on| json!({ "logging": { "save_audio_clips": on } }),
                cx,
            ))
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = match self.state.read(cx).sheet {
            Some(Sheet::Settings(tab)) => tab,
            _ => Tab::Input,
        };
        let content = match tab {
            Tab::Input => self.input_tab(cx),
            Tab::Transcription => self.transcription_tab(cx),
            Tab::Alerts => self.alerts_tab(cx),
            Tab::Display => self.display_tab(cx),
            Tab::Agents => self.agents_tab(cx),
            Tab::Session => self.session_tab(cx),
        };
        let pan = self.pans.get(&tab).cloned().unwrap_or_default();
        kit::column().size_full().child(self.tabs(tab, cx)).child(
            div().flex_1().min_h_0().child(pannable(
                &pan,
                // The id holds the scroll position, one for each tab.
                div()
                    .id(("settings", tab as usize))
                    .size_full()
                    .overflow_y_scroll()
                    .child(content.w_full().p_4().pb_8()),
            )),
        )
    }
}

/// Buttons to add a channel, with the level of each input, so that the user sees which inputs carry
/// a signal.
struct ChannelGrid {
    state: Entity<AppState>,
    meters: Arc<Meters>,
    readings: Vec<Reading>,
    _tick: Task<()>,
    _subscription: Subscription,
}

impl ChannelGrid {
    fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, Self::tick).is_err() {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        });
        Self {
            meters: state.read(cx).backend.meters(),
            readings: Vec::new(),
            _tick: tick,
            _subscription: cx.observe(&state, |_, _, cx| cx.notify()),
            state,
        }
    }

    /// Inputs of the chosen device, also while it is closed.
    fn inputs(&self, cx: &Context<Self>) -> u16 {
        let state = self.state.read(cx);
        let listed = state
            .config
            .input
            .device
            .as_deref()
            .and_then(|id| state.devices.find_input(id).ok())
            .map(|d| d.channels);
        listed
            .unwrap_or_else(|| self.meters.channels())
            .min(MAX_CHANNELS)
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let open = self.meters.channels() > 0;
        let readings: Vec<_> = (1..=self.inputs(cx))
            .filter_map(ChannelIndex::new)
            .map(|index| Reading::new(self.meters.level(index), false, open))
            .collect();
        if readings != self.readings {
            self.readings = readings;
            cx.notify();
        }
    }
}

impl Render for ChannelGrid {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = t(cx);
        let config = self.state.read(cx).config.clone();
        let inputs = self.inputs(cx);
        if inputs == 0 {
            return muted(s.add_channel_no_device, cx);
        }
        let buttons: Vec<_> = (1..=inputs)
            .filter_map(ChannelIndex::new)
            .filter(|index| config.channel(*index).is_none())
            .map(|index| {
                let reading = self
                    .readings
                    .get(index.buffer_index())
                    .copied()
                    .unwrap_or_default();
                kit::target(format!("add-{index}"), kit::PRIMARY_TARGET)
                    .role(gpui::Role::Button)
                    .aria_label(format!(
                        "{}: {}",
                        s.add_channel,
                        fill(s.channel_n, &[&index.to_string()])
                    ))
                    .w(px(72.))
                    .flex_col()
                    .justify_center()
                    .gap_1()
                    .px_2()
                    .bg(color(theme::SURFACE))
                    .border_color(color(theme::BORDER))
                    .active(|s| s.bg(color(theme::PRESSED)))
                    .text_size(text(18., cx))
                    .line_height(relative(1.2))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(index.to_string())
                    .child(meter(reading, 8.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |state, cx| state.add_channel(index, cx));
                    }))
            })
            .collect();
        kit::column()
            .gap_3()
            .child(muted(s.add_channel_help, cx))
            .child(row().flex_wrap().gap(GAP).children(buttons))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_do_not_collect_rounding_errors() {
        let mut volume = 0.1;
        for _ in 0..4 {
            volume = hundredths(volume + VOLUME_STEP);
        }
        assert_eq!(volume, 0.3);
    }
}
