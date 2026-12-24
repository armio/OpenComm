//! Scrolling by dragging the content.
//!
//! macOS reports a finger on a touchscreen as a mouse: down, move, up. This wrapper turns such a
//! drag into scroll events, so it works with every scroll container, and keeps the row under the
//! finger from being clicked when the finger lifts.

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Hitbox, HitboxBehavior, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, PlatformInput, Point,
    ScrollDelta, ScrollEvent, Styled as _, Task, TouchPhase, Window, canvas, div, point, px,
};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

/// A finger moves this far before a tap becomes a drag.
pub const SLOP: Pixels = px(8.);
const FRAME: Duration = Duration::from_millis(16);
/// Part of the speed that is left after each frame of the glide.
const FRICTION: f32 = 0.94;
const MIN_FLING: f32 = 120.;
const MAX_FLING: f32 = 4_000.;
/// A finger that rested this long before it lifted does not throw the list.
const REST: Duration = Duration::from_millis(80);

#[derive(Default)]
struct Pan {
    start: Option<Point<Pixels>>,
    last_y: Pixels,
    last_move: Option<Instant>,
    /// Pixels per second.
    speed: f32,
    dragging: bool,
    /// The finger stopped a glide; lifting it is not a tap.
    caught: bool,
    glide: Option<Task<()>>,
}

/// Keep one for each scroll container, in the view that renders it.
#[derive(Clone, Default)]
pub struct PanState(Rc<RefCell<Pan>>);

impl PanState {
    fn down(&self, event: &MouseDownEvent) {
        let mut pan = self.0.borrow_mut();
        pan.start = Some(event.position);
        pan.last_y = event.position.y;
        pan.last_move = None;
        pan.speed = 0.;
        pan.dragging = false;
    }

    /// Distance to scroll for this movement.
    fn moved(&self, event: &MouseMoveEvent, now: Instant) -> Option<(Point<Pixels>, Pixels)> {
        let mut pan = self.0.borrow_mut();
        let start = pan.start?;
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released outside the window.
            pan.start = None;
            pan.dragging = false;
            return None;
        }
        let travel = event.position.y - start.y;
        if !pan.dragging {
            if travel.abs() < SLOP {
                return None;
            }
            pan.dragging = true;
            pan.last_y = start.y + if travel > px(0.) { SLOP } else { -SLOP };
        }
        let delta = event.position.y - pan.last_y;
        if let Some(last) = pan.last_move {
            let seconds = now.duration_since(last).as_secs_f32().max(0.004);
            pan.speed = pan.speed * 0.4 + delta.as_f32() / seconds * 0.6;
        }
        pan.last_y = event.position.y;
        pan.last_move = Some(now);
        Some((start, delta))
    }

    /// True when the release must not click anything.
    fn up(&self, now: Instant) -> (bool, Option<(Point<Pixels>, f32)>) {
        let mut pan = self.0.borrow_mut();
        let start = pan.start.take();
        let dragged = std::mem::take(&mut pan.dragging);
        let caught = std::mem::take(&mut pan.caught);
        let recent = pan
            .last_move
            .is_some_and(|last| now.duration_since(last) < REST);
        let speed = pan.speed.clamp(-MAX_FLING, MAX_FLING);
        let fling = start.filter(|_| dragged && recent && speed.abs() > MIN_FLING);
        (dragged || caught, fling.map(|start| (start, speed)))
    }

    fn glide(&self, at: Point<Pixels>, mut speed: f32, window: &mut Window, cx: &mut App) {
        let task = window.spawn(cx, async move |cx| {
            while speed.abs() > 30. {
                cx.background_executor().timer(FRAME).await;
                let delta = px(speed * FRAME.as_secs_f32());
                speed *= FRICTION;
                let alive = cx.update(|window, cx| scroll(at, delta, window, cx));
                if alive.is_err() {
                    break;
                }
            }
        });
        self.0.borrow_mut().glide = Some(task);
    }
}

fn scroll(position: Point<Pixels>, delta: Pixels, window: &mut Window, cx: &mut App) {
    window.dispatch_event(
        PlatformInput::Scroll(ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), delta)),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        }),
        cx,
    );
}

/// Makes the vertical scroll container in `content` follow a dragging finger. A child that handles
/// the press itself, such as a slider or a text field, keeps it.
pub fn pannable(state: &PanState, content: impl IntoElement) -> AnyElement {
    let (before, after) = (state.clone(), state.clone());
    div()
        .relative()
        .flex()
        .flex_col()
        .size_full()
        .min_h_0()
        .overflow_hidden()
        // Mouse listeners bubble in reverse paint order: painted first, this one sees a press only
        // when no child took it.
        .child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |_: Bounds<Pixels>, hitbox: Hitbox, window, _| {
                    let down = before.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
                        if event.button != MouseButton::Left || !hitbox.is_hovered(window) {
                            return;
                        }
                        match phase {
                            DispatchPhase::Capture => {
                                let mut pan = down.0.borrow_mut();
                                pan.caught = pan.glide.take().is_some_and(|task| !task.is_ready());
                            }
                            DispatchPhase::Bubble => down.down(event),
                        }
                    });
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let now = cx.background_executor().now();
                        if let Some((at, delta)) = before.moved(event, now) {
                            cx.stop_propagation();
                            // The listeners are borrowed during a dispatch.
                            window.defer(cx, move |window, cx| scroll(at, delta, window, cx));
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(content)
        // Painted last: in the capture phase the children have already forgotten the press, so
        // stopping here cancels the click without leaving one behind.
        .child(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                            return;
                        }
                        let now = cx.background_executor().now();
                        let (swallow, fling) = after.up(now);
                        if swallow {
                            cx.stop_propagation();
                        }
                        if let Some((at, speed)) = fling
                            && !cx.reduce_motion()
                        {
                            after.glide(at, speed, window, cx);
                        }
                    });
                },
            )
            .absolute()
            .size_0(),
        )
        .into_any_element()
}
