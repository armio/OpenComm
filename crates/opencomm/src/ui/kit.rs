//! Touch-sized building blocks. Everything that can be tapped is made here, so the size of the
//! targets is decided, and measured, in one place.

use super::theme::{self, color, text};
use gpui::{
    App, Bounds, ClickEvent, CursorStyle, Div, ElementId, Entity, Focusable as _, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, RenderOnce, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Svg, Window, canvas, div,
    prelude::FluentBuilder as _, px, relative, svg,
};
use gpui_component::input::{Input, InputState};
use gpui_kit_assets::IconName;
use std::{cell::Cell, rc::Rc};

/// Smallest hit area of any control.
pub const TARGET: f32 = 44.;
/// Smallest height of the actions that matter during a show.
pub const PRIMARY_TARGET: f32 = 56.;
/// Smallest distance between two targets.
pub const GAP: Pixels = px(8.);
pub const RADIUS: Pixels = px(10.);

pub type Tapped = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub fn icon(name: IconName, size: f32, tint: impl Into<Hsla>) -> Svg {
    svg()
        .path(name.path())
        .size(px(size))
        .flex_shrink_0()
        .text_color(tint.into())
}

pub fn row() -> Div {
    div().flex().flex_row().items_center()
}

pub fn column() -> Div {
    div().flex().flex_col()
}

/// Measures the targets for the tests.
#[cfg(test)]
pub mod audit {
    use super::*;
    use std::{cell::RefCell, collections::BTreeMap};

    #[derive(Clone, Debug)]
    pub struct Target {
        pub bounds: Bounds<Pixels>,
        /// The part that no scroll container cuts off.
        pub visible: Bounds<Pixels>,
        pub min_height: f32,
    }

    thread_local! {
        static TARGETS: RefCell<BTreeMap<String, Target>> = const { RefCell::new(BTreeMap::new()) };
    }

    pub fn clear() {
        TARGETS.with(|t| t.borrow_mut().clear());
    }

    pub fn record(id: &str, bounds: Bounds<Pixels>, min_height: f32, window: &Window) {
        let target = Target {
            bounds,
            visible: bounds.intersect(&window.content_mask().bounds),
            min_height,
        };
        TARGETS.with(|t| t.borrow_mut().insert(id.to_owned(), target));
    }

    pub fn targets() -> BTreeMap<String, Target> {
        TARGETS.with(|t| t.borrow().clone())
    }
}

/// The base of every control: at least `min_height` high and [`TARGET`] wide, with focus ring. The
/// caller adds the pressed look with `.active(..)`.
pub fn target(id: impl Into<SharedString>, min_height: f32) -> Stateful<Div> {
    let id: SharedString = id.into();
    let base = div()
        .id(ElementId::Name(id.clone()))
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .min_w(px(TARGET))
        .min_h(px(min_height))
        .rounded(RADIUS)
        .border_2()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .tab_index(0)
        .focus_visible(|s| s.border_color(color(theme::TEXT)));
    #[cfg(test)]
    let base = base.child(
        canvas(
            // The absolute child covers the inside of the border.
            move |bounds, window, _| audit::record(&id, bounds.dilate(px(2.)), min_height, window),
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    );
    base
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Gray fill.
    Neutral,
    /// The one thing to do next.
    Primary,
    Danger,
    /// Something is switched to an unusual state, for example muted.
    Warning,
    /// A chosen option.
    Selected,
}

impl Tone {
    /// Fill, pressed fill, text, border.
    fn colors(self) -> (u32, u32, u32, u32) {
        match self {
            Self::Neutral => (theme::SURFACE, theme::PRESSED, theme::TEXT, theme::BORDER),
            Self::Primary => (
                theme::ACCENT,
                theme::ACCENT_PRESSED,
                theme::ON_FILL,
                theme::ACCENT,
            ),
            Self::Danger => (
                theme::DANGER,
                theme::DANGER_PRESSED,
                theme::ON_FILL,
                theme::DANGER,
            ),
            Self::Warning => (
                theme::WARNING,
                theme::WARNING_PRESSED,
                theme::ON_FILL,
                theme::WARNING,
            ),
            Self::Selected => (
                theme::CHOSEN,
                theme::CHOSEN_PRESSED,
                theme::TEXT,
                theme::ACCENT,
            ),
        }
    }
}

/// A button with a label, an icon, or both.
#[derive(IntoElement)]
pub struct Btn {
    id: SharedString,
    label: Option<SharedString>,
    icon: Option<IconName>,
    /// Name for assistive technology when there is no label.
    name: Option<SharedString>,
    tone: Tone,
    height: f32,
    width: Option<Pixels>,
    stacked: bool,
    grow: bool,
    disabled: bool,
    tapped: Option<Tapped>,
}

impl Btn {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: None,
            icon: None,
            name: None,
            tone: Tone::Neutral,
            height: 48.,
            width: None,
            stacked: false,
            grow: false,
            disabled: false,
            tapped: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// One of several options side by side. The check tells the choice without the color.
    pub fn option(self, chosen: bool) -> Self {
        if chosen {
            self.icon(IconName::Check).selected(true)
        } else {
            self
        }
    }

    pub fn selected(self, selected: bool) -> Self {
        if selected {
            self.tone(Tone::Selected)
        } else {
            self
        }
    }

    /// Full height for actions that matter during a show.
    pub fn big(mut self) -> Self {
        self.height = PRIMARY_TARGET;
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    /// Icon above the label, for bars.
    pub fn stacked(mut self) -> Self {
        self.stacked = true;
        self.big()
    }

    /// Shares the width of the row with its neighbors.
    pub fn grow(mut self) -> Self {
        self.grow = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_tap(mut self, tapped: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.tapped = Some(Rc::new(tapped));
        self
    }
}

impl RenderOnce for Btn {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (fill, pressed, foreground, border) = self.tone.colors();
        let icon_only = self.label.is_none();
        let size = if self.stacked { 14. } else { 17. };
        let accessible = self.name.or_else(|| self.label.clone());
        target(self.id, self.height)
            .role(Role::Button)
            .when_some(accessible, |el, name| el.aria_label(name))
            .justify_center()
            .flex_shrink_0()
            .when(self.stacked, |el| el.flex_col().gap_1().px_2().py_1())
            .when(!self.stacked, |el| el.gap_2().px_4())
            .when(icon_only, |el| el.px_0().w(px(self.height)))
            .when_some(self.width, |el, width| el.w(width))
            .when(self.grow, |el| el.flex_1().min_w_0())
            .bg(color(fill))
            .border_color(color(border))
            .text_color(color(foreground))
            .text_size(text(size, cx))
            .font_weight(FontWeight::SEMIBOLD)
            .text_center()
            .line_height(relative(1.2))
            .children(self.icon.map(|name| {
                icon(
                    name,
                    if self.stacked { 22. } else { 24. },
                    color(foreground),
                )
            }))
            .children(self.label.map(|label| div().min_w_0().child(label)))
            .map(|el| {
                if self.disabled {
                    el.opacity(0.45).cursor(CursorStyle::OperationNotAllowed)
                } else {
                    el.active(move |s| s.bg(color(pressed)))
                }
            })
            .when_some(self.tapped.filter(|_| !self.disabled), |el, tapped| {
                el.on_click(move |event, window, cx| tapped(event, window, cx))
            })
    }
}

/// A full-width row that switches something. The whole row is the target.
#[derive(IntoElement)]
pub struct SwitchRow {
    id: SharedString,
    label: SharedString,
    help: Option<SharedString>,
    on: bool,
    tapped: Tapped,
}

impl SwitchRow {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        on: bool,
        tapped: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            help: None,
            on,
            tapped: Rc::new(tapped),
        }
    }

    pub fn help(mut self, help: impl Into<SharedString>) -> Self {
        self.help = Some(help.into());
        self
    }
}

/// The picture of a switch. The control around it takes the tap.
pub fn switch_mark(on: bool) -> Div {
    row()
        .flex_shrink_0()
        .w(px(64.))
        .h(px(36.))
        .p(px(4.))
        .rounded_full()
        .border_2()
        .border_color(color(if on { theme::ACCENT } else { theme::MUTED_TEXT }))
        .bg(color(if on { theme::ACCENT } else { theme::BACKGROUND }))
        .when(on, |el| el.justify_end())
        .child(
            row()
                .justify_center()
                .size(px(24.))
                .rounded_full()
                .bg(color(if on {
                    theme::ON_FILL
                } else {
                    theme::MUTED_TEXT
                }))
                // Not only the color tells the state.
                .when(on, |el| {
                    el.child(icon(IconName::Check, 18., color(theme::ACCENT)))
                }),
        )
}

impl RenderOnce for SwitchRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let tapped = self.tapped;
        target(self.id, 64.)
            .role(Role::Switch)
            .aria_label(self.label.clone())
            .aria_toggled(if self.on {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .w_full()
            .gap_4()
            .px_4()
            .py_2()
            .bg(color(theme::CARD))
            .active(|s| s.bg(color(theme::PRESSED)))
            .child(label_block(self.label, self.help, cx))
            .child(switch_mark(self.on))
            .on_click(move |event, window, cx| tapped(event, window, cx))
    }
}

/// A label with an explanation under it, taking the free width of a row.
pub fn label_block(label: impl Into<SharedString>, help: Option<SharedString>, cx: &App) -> Div {
    column()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_size(text(18., cx))
                .text_color(color(theme::TEXT))
                .child(label.into()),
        )
        .children(help.map(|help| muted(help, cx)))
}

pub fn muted(content: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(text(15., cx))
        .line_height(relative(1.35))
        .text_color(color(theme::MUTED_TEXT))
        .child(content.into())
}

pub fn heading(content: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .pt_2()
        .text_size(text(20., cx))
        .font_weight(FontWeight::BOLD)
        .child(content.into())
}

/// A row to choose one of several things. The whole row is the target.
pub fn choice(id: impl Into<SharedString>, chosen: bool, tapped: Option<Tapped>) -> Stateful<Div> {
    target(id, 64.)
        .role(Role::RadioButton)
        .aria_selected(chosen)
        .w_full()
        .gap_4()
        .px_4()
        .py_2()
        .bg(color(theme::CARD))
        .border_color(color(if chosen { theme::ACCENT } else { theme::CARD }))
        .child(
            row()
                .justify_center()
                .flex_shrink_0()
                .size(px(28.))
                .rounded_full()
                .border_2()
                .border_color(color(if chosen {
                    theme::ACCENT
                } else {
                    theme::MUTED_TEXT
                }))
                .when(chosen, |el| {
                    el.bg(color(theme::ACCENT)).child(icon(
                        IconName::Check,
                        20.,
                        color(theme::ON_FILL),
                    ))
                }),
        )
        .when_some(tapped, |el, tapped| {
            el.active(|s| s.bg(color(theme::PRESSED)))
                .on_click(move |event, window, cx| tapped(event, window, cx))
        })
}

/// Minus, value, plus.
pub struct Stepper {
    pub id: &'static str,
    pub value: SharedString,
    pub minus: SharedString,
    pub plus: SharedString,
    pub can_minus: bool,
    pub can_plus: bool,
}

impl Stepper {
    pub fn render(self, step: impl Fn(f64, &mut Window, &mut App) + 'static, cx: &App) -> Div {
        let step = Rc::new(step);
        let button = |suffix, icon, name, enabled: bool, direction: f64| {
            let step = step.clone();
            Btn::new(format!("{}-{suffix}", self.id))
                .icon(icon)
                .name(name)
                .big()
                .disabled(!enabled)
                .on_tap(move |_, window, cx| step(direction, window, cx))
        };
        row()
            .flex_shrink_0()
            .gap_2()
            .child(button(
                "minus",
                IconName::Minus,
                self.minus,
                self.can_minus,
                -1.,
            ))
            .child(
                div()
                    .min_w(px(96.))
                    .text_center()
                    .text_size(text(20., cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .font_features(theme::tabular())
                    .child(self.value),
            )
            .child(button("plus", IconName::Plus, self.plus, self.can_plus, 1.))
    }
}

/// Where a slider is being dragged. Keep one for each slider in the view.
#[derive(Clone, Default)]
pub struct SliderDrag(Rc<Cell<Option<f32>>>);

fn slider_value(position: Pixels, bounds: Bounds<Pixels>) -> f32 {
    // The knob stays inside the track, so its center travels over a shorter way.
    let margin = px(24.);
    let way = (bounds.size.width - margin * 2.).max(px(1.));
    ((position - bounds.left() - margin) / way).clamp(0., 1.)
}

/// A slider that follows the finger anywhere on its 56 px high track. `commit` runs once, when the
/// finger lifts.
pub fn slider(
    id: impl Into<SharedString>,
    value: f32,
    drag: &SliderDrag,
    commit: impl Fn(f32, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let shown = drag.0.get().unwrap_or(value).clamp(0., 1.);
    let held = drag.0.get().is_some();
    let commit = Rc::new(commit);
    let drag = drag.0.clone();
    target(id, PRIMARY_TARGET)
        .role(Role::Slider)
        .flex_1()
        .child(
            div()
                .absolute()
                .left(px(24.))
                .right(px(24.))
                .top(relative(0.5))
                .mt(px(-6.))
                .h(px(12.))
                .rounded_full()
                .bg(color(theme::PRESSED))
                .child(
                    div()
                        .h_full()
                        .w(relative(shown))
                        .rounded_full()
                        .bg(color(theme::ACCENT)),
                )
                .child(
                    div()
                        .absolute()
                        .left(relative(shown))
                        .top(px(-14.))
                        .ml(px(-20.))
                        .size(px(40.))
                        .rounded_full()
                        .border_4()
                        .border_color(color(theme::ACCENT))
                        .bg(color(if held { theme::ACCENT } else { theme::TEXT })),
                ),
        )
        .child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                move |bounds, hitbox, window, _| {
                    let down = drag.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if phase.bubble()
                            && event.button == MouseButton::Left
                            && hitbox.is_hovered(window)
                        {
                            down.set(Some(slider_value(event.position.x, bounds)));
                            // Otherwise the sheet scrolls along with the finger.
                            cx.stop_propagation();
                            window.refresh();
                        }
                    });
                    let moving = drag.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                        if phase.capture() && moving.get().is_some() {
                            moving.set(Some(slider_value(event.position.x, bounds)));
                            window.refresh();
                        }
                    });
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                        if phase.capture()
                            && let Some(value) = drag.take()
                        {
                            commit(value, window, cx);
                            window.refresh();
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
}

/// A text field. Until a tap gives it the focus it is only a picture of the text, so that a finger
/// can scroll the sheet from there. With the focus it takes the drag itself, for selecting text.
#[derive(IntoElement)]
pub struct Field {
    id: &'static str,
    state: Entity<InputState>,
    /// Shown while the field is empty.
    placeholder: &'static str,
}

pub fn field(id: &'static str, state: &Entity<InputState>, placeholder: &'static str) -> Field {
    Field {
        id,
        state: state.clone(),
        placeholder,
    }
}

impl RenderOnce for Field {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let base = target(self.id, PRIMARY_TARGET).flex_1().min_w_0();
        if self.state.focus_handle(cx).contains_focused(window, cx) {
            return base
                .cursor_text()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    // `Input::h` counts only for fields of several lines.
                    gpui::Styled::h(Input::new(&self.state), px(PRIMARY_TARGET - 4.))
                        .px_4()
                        .bg(color(theme::CARD))
                        .text_size(text(18., cx)),
                );
        }
        let value = self.state.read(cx).value();
        let empty = value.is_empty();
        let state = self.state;
        base.role(Role::TextInput)
            .aria_label(if empty {
                SharedString::from(self.placeholder)
            } else {
                value.clone()
            })
            .cursor_text()
            .px_4()
            .bg(color(theme::CARD))
            .border_color(color(theme::BORDER))
            .text_size(text(18., cx))
            .text_color(color(if empty {
                theme::MUTED_TEXT
            } else {
                theme::TEXT
            }))
            .child(div().min_w_0().truncate().child(if empty {
                self.placeholder.into()
            } else {
                value
            }))
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.focus(window, cx));
                window.refresh();
            })
    }
}

/// A progress bar.
pub fn progress(part: f32) -> Div {
    div()
        .w_full()
        .h(px(12.))
        .rounded_full()
        .overflow_hidden()
        .bg(color(theme::PRESSED))
        .child(
            div()
                .h_full()
                .rounded_full()
                .w(relative(part.clamp(0., 1.)))
                .bg(color(theme::ACCENT)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn a_slider_reaches_both_ends_under_the_finger() {
        let bounds = Bounds::new(point(px(100.), px(0.)), size(px(248.), px(56.)));
        assert_eq!(slider_value(px(0.), bounds), 0.);
        assert_eq!(slider_value(px(124.), bounds), 0.);
        assert_eq!(slider_value(px(224.), bounds), 0.5);
        assert_eq!(slider_value(px(400.), bounds), 1.);
    }
}
