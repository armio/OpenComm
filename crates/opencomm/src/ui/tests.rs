//! The real window over the demo backend, without a display.

use super::{
    chat::ChatView,
    kit::{self, audit},
    log::tests::{channel, message, said, started},
    main_view::MainView,
    overlay::Overlay,
    state::{AppState, CONFIRM_WINDOW, Confirm, Sheet, Tab},
    theme::Look,
};
use crate::demo::{DemoBackend, DemoPlatform, Scene};
use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseMoveEvent, Pixels, Point,
    TestAppContext, VisualTestContext, point, px, size,
};
use gpui_component::Root;
use opencomm_core::{
    api::{Request, TestAlert, UpdateConfig},
    backend::AppBackend,
    events::AlertLevel,
    status::CaptureState,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

struct Ui {
    backend: Arc<DemoBackend>,
    state: Entity<AppState>,
    main: Entity<MainView>,
    chat: Entity<ChatView>,
    cx: VisualTestContext,
}

fn start(scene: Scene, cx: &mut TestAppContext) -> (Arc<DemoBackend>, Entity<AppState>) {
    let backend = Arc::new(DemoBackend::still(scene));
    configure(&backend, json!({ "ui": { "language": "en" } }));
    let app: Arc<dyn AppBackend> = backend.clone();
    let state = cx.update(|cx| {
        gpui_component::init(cx);
        cx.new(|cx| AppState::new(app, Arc::new(DemoPlatform), cx))
    });
    (backend, state)
}

fn configure(backend: &DemoBackend, patch: Value) {
    let Value::Object(patch) = patch else {
        panic!("a patch is an object");
    };
    let request = UpdateConfig {
        patch,
        replace_invalid_file: true,
        ..Default::default()
    };
    backend
        .request(Request::UpdateConfig(request))
        .wait_blocking()
        .unwrap();
}

fn open(scene: Scene, cx: &mut TestAppContext) -> Ui {
    let (backend, state) = start(scene, cx);
    let mut main = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| MainView::new(state.clone(), window, cx));
        main = Some(view.clone());
        Root::new(view, window, cx)
    });
    let cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_resize(size(px(1180.), px(780.)));
    cx.run_until_parked();
    let main = main.unwrap();
    let chat = main.read_with(&cx, |main, _| main.chat.clone());
    Ui {
        backend,
        state,
        main,
        chat,
        cx,
    }
}

impl Ui {
    fn wait(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }

    /// Every target of the next frame.
    fn targets(&mut self) -> BTreeMap<String, audit::Target> {
        self.cx.run_until_parked();
        audit::clear();
        self.cx.update(|window, _| window.refresh());
        self.cx.run_until_parked();
        audit::targets()
    }

    fn shows(&mut self, id: &str) -> bool {
        self.targets().contains_key(id)
    }

    fn place(&mut self, id: &str) -> Bounds<Pixels> {
        let targets = self.targets();
        let target = targets.get(id);
        target
            .unwrap_or_else(|| panic!("no {id} in {:?}", targets.keys()))
            .bounds
    }

    fn tap(&mut self, id: &str) {
        let at = self.place(id).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    /// A finger as macOS reports it: press, moves with the button down, release.
    fn drag(&mut self, from: Point<Pixels>, distance: f32) {
        let none = Modifiers::default();
        self.cx.simulate_mouse_down(from, MouseButton::Left, none);
        for step in 1..=10 {
            self.cx.executor().advance_clock(Duration::from_millis(16));
            self.cx.simulate_event(MouseMoveEvent {
                position: from + point(px(0.), px(distance * step as f32 / 10.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: none,
            });
            self.cx.run_until_parked();
        }
        let to = from + point(px(0.), px(distance));
        self.cx.simulate_mouse_up(to, MouseButton::Left, none);
        self.cx.run_until_parked();
    }

    fn scrolled_up(&self) -> bool {
        self.chat
            .read_with(&self.cx, |chat, cx| chat.scroller.read(cx).is_scrolled_up())
    }

    fn top_row(&self) -> usize {
        self.chat.read_with(&self.cx, |chat, cx| {
            chat.scroller.read(cx).logical_scroll_top().item_ix
        })
    }

    fn rows(&self) -> usize {
        self.state
            .read_with(&self.cx, |state, cx| state.log.read(cx).len())
    }

    fn missed(&self) -> usize {
        self.chat.read_with(&self.cx, |chat, _| chat.missed())
    }

    fn capture(&self) -> CaptureState {
        self.state
            .read_with(&self.cx, |state, _| state.capture.state)
    }

    fn sheet(&mut self, sheet: Option<Sheet>) {
        self.state.update(&mut self.cx, |state, cx| {
            state.sheet = sheet;
            cx.notify();
        });
        self.cx.run_until_parked();
    }

    fn fill_log(&mut self, count: u64) {
        let log = self.state.read_with(&self.cx, |state, _| state.log.clone());
        let messages = (1000..1000 + count)
            .map(|id| message(id, Some((id % 5 + 1) as u16), "Sonido, ¿me copian?"))
            .collect();
        log.update(&mut self.cx, |log, cx| {
            log.edit(cx, |log| log.load(messages))
        });
        self.cx.run_until_parked();
    }
}

#[gpui::test]
fn ten_thousand_rows_follow_until_the_user_scrolls_up(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.fill_log(10_000);
    let before = ui.rows();
    assert!(before >= 10_000);
    assert!(!ui.scrolled_up());
    let drawn = ui.targets();
    let drawn = drawn.keys().filter(|id| id.starts_with("message-")).count();
    assert!((3..60).contains(&drawn), "{drawn} rows drawn");

    ui.backend.publish(said(20_000, 1, None));
    ui.cx.run_until_parked();
    assert_eq!(ui.rows(), before + 1);
    assert!(!ui.scrolled_up());
    assert!(ui.shows("message-20000"));
    assert_eq!(ui.missed(), 0);

    let scroller = ui.chat.read_with(&ui.cx, |chat, _| chat.scroller.clone());
    scroller.update(&mut ui.cx, |s, cx| s.scroll_to_item(5_000, cx));
    ui.cx.run_until_parked();
    assert!(ui.scrolled_up());
    ui.backend.publish(started(900, 2));
    ui.backend.publish(said(20_001, 2, Some(900)));
    ui.backend.publish(said(20_002, 3, None));
    ui.cx.run_until_parked();
    assert_eq!(ui.missed(), 2);
    assert_eq!(
        ui.top_row(),
        5_000,
        "a new message must not move the reader"
    );
    assert!(!ui.shows("message-20002"));

    ui.tap("jump");
    assert!(!ui.scrolled_up());
    assert_eq!(ui.missed(), 0);
    assert!(ui.shows("message-20002"));
    assert!(!ui.shows("jump"));
}

#[gpui::test]
fn a_finger_scrolls_the_log_and_a_tap_opens_a_message(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.fill_log(200);
    let row = ui.place("message-1195");
    ui.drag(row.center(), 180.);
    assert!(ui.scrolled_up());
    let opened = |ui: &Ui| ui.chat.read_with(&ui.cx, |chat, _| chat.opened());
    assert_eq!(opened(&ui), None, "the end of a drag is not a tap");

    // The glide after the finger lifted has to end before the next tap counts.
    ui.wait(Duration::from_secs(3));
    let targets = ui.targets();
    let (id, _) = targets
        .iter()
        .filter(|(id, _)| id.starts_with("message-"))
        .min_by_key(|(_, t)| (t.bounds.center().y - px(400.)).abs())
        .unwrap();
    ui.tap(id);
    let number: u64 = id["message-".len()..].parse().unwrap();
    assert_eq!(opened(&ui), Some(number));
    ui.tap(&format!("copy-{number}"));
    let copied = ui.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("Sonido, ¿me copian?"));
    ui.tap(id);
    assert_eq!(opened(&ui), None);
}

#[gpui::test]
fn a_small_movement_is_still_a_tap(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.fill_log(200);
    let at = ui.place("message-1195").center();
    ui.drag(at, 5.);
    assert!(!ui.scrolled_up());
    assert_eq!(
        ui.chat.read_with(&ui.cx, |chat, _| chat.opened()),
        Some(1195)
    );
}

#[gpui::test]
fn a_flag_reaches_the_backend_and_comes_back(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    let id = ui.backend.say(2, "Luces, blackout");
    ui.cx.run_until_parked();
    ui.tap(&format!("message-{id}"));
    ui.tap(&format!("flag-{id}"));
    let flagged = ui.state.read_with(&ui.cx, |state, cx| {
        state.log.read(cx).message(id).unwrap().flagged
    });
    assert!(flagged);
}

#[gpui::test]
fn the_filter_hides_other_channels_and_counts_them(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    let other = ui.backend.say(1, "Copy");
    let mine = ui.backend.say(2, "Go");
    ui.cx.run_until_parked();
    ui.tap("channel-2");
    ui.tap("channel-only");
    ui.sheet(None);
    assert!(ui.shows(&format!("message-{mine}")));
    assert!(!ui.shows(&format!("message-{other}")));
    let later = ui.backend.say(1, "Copy");
    ui.cx.run_until_parked();
    let hidden = |ui: &Ui| {
        ui.state
            .read_with(&ui.cx, |state, cx| state.log.read(cx).hidden())
    };
    assert_eq!(hidden(&ui), 1);
    ui.tap("show-all");
    assert_eq!(hidden(&ui), 0);
    assert!(ui.shows(&format!("message-{later}")));
}

#[gpui::test]
fn stopping_takes_two_deliberate_taps(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    let armed = |ui: &Ui| {
        ui.state
            .read_with(&ui.cx, |state, _| state.is_armed(&Confirm::StopCapture))
    };
    assert_eq!(ui.capture(), CaptureState::Running);
    ui.tap("capture");
    assert!(armed(&ui));
    // A bouncing finger is not a decision.
    ui.tap("capture");
    assert!(armed(&ui));
    assert_eq!(ui.capture(), CaptureState::Running);
    // Nor are two taps far apart.
    ui.wait(CONFIRM_WINDOW + Duration::from_millis(100));
    assert!(!armed(&ui));
    ui.tap("capture");
    assert_eq!(ui.capture(), CaptureState::Running);
    ui.wait(Duration::from_millis(500));
    ui.tap("capture");
    assert_eq!(ui.capture(), CaptureState::Stopped);
    assert!(!armed(&ui));
    // Starting again takes one.
    ui.tap("capture");
    assert_eq!(ui.capture(), CaptureState::Running);
}

#[gpui::test]
fn removing_a_keyword_takes_two_taps_and_adding_needs_only_the_button(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.sheet(Some(Sheet::Settings(Tab::Alerts)));
    let words = |ui: &Ui| {
        let keywords = &ui.backend.config().alerts.keywords;
        keywords.iter().map(|k| k.word.clone()).collect::<Vec<_>>()
    };
    let before = words(&ui);
    let remove = format!("keyword-{}", before.len() - 1);
    // Far down in the sheet: the finger scrolls there first.
    while ui.place(&remove).bottom() > px(760.) {
        ui.drag(point(px(800.), px(600.)), -300.);
        ui.wait(Duration::from_secs(3));
    }
    ui.tap(&remove);
    assert_eq!(words(&ui), before);
    ui.wait(Duration::from_millis(500));
    ui.tap(&remove);
    assert_eq!(words(&ui), before[..before.len() - 1]);

    let field = ui.place("keyword-field").center();
    ui.cx.simulate_click(field, Modifiers::default());
    ui.cx.simulate_input("monitores");
    ui.tap("keyword-add");
    assert_eq!(words(&ui).last().unwrap(), "monitores");
}

#[gpui::test]
fn the_screen_follows_the_configuration(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    let look = |ui: &mut Ui| ui.cx.update(|_, cx| Look::get(cx));
    assert_eq!(look(&mut ui).lang, super::i18n::Lang::En);
    let id = ui.backend.say(1, "Copy");
    ui.cx.run_until_parked();
    let small = ui.place(&format!("message-{id}")).size.height;

    // As an agent or an editor would do it.
    configure(
        &ui.backend,
        json!({ "ui": { "language": "es", "font_scale": 1.6 } }),
    );
    ui.cx.run_until_parked();
    assert_eq!(look(&mut ui).lang, super::i18n::Lang::Es);
    assert_eq!(look(&mut ui).log, 1.6);
    let large = ui.place(&format!("message-{id}")).size.height;
    assert!(large > small * 1.15, "{small} to {large}");
    assert!(
        !ui.scrolled_up(),
        "a new text size keeps the newest message"
    );

    // At the largest size the button does nothing, one below it works.
    ui.tap("text-bigger");
    assert_eq!(ui.backend.config().ui.font_scale, 1.6);
    ui.tap("text-smaller");
    assert_eq!(ui.backend.config().ui.font_scale, 1.5);

    configure(&ui.backend, json!({ "channels": [] }));
    ui.cx.run_until_parked();
    assert!(ui.shows("strip-add"));
    configure(&ui.backend, json!({ "alerts": { "muted": true } }));
    ui.cx.run_until_parked();
    ui.tap("mute");
    assert!(!ui.backend.config().alerts.muted);
}

#[gpui::test]
fn levels_never_draw_the_log_again(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    // Past the first lines, into a pause of the script.
    ui.backend.advance(12_900);
    ui.wait(Duration::from_secs(4));
    let renders = |ui: &Ui| ui.chat.read_with(&ui.cx, |chat, _| chat.renders);
    let before = renders(&ui);
    let index = channel(1);
    for step in 0..20 {
        let meters = ui.backend.meters();
        let db = -50. + step as f32;
        meters.set_level(
            index,
            opencomm_core::levels::Level {
                peak_dbfs: db,
                rms_dbfs: db,
                hold_dbfs: db,
            },
        );
        ui.cx.executor().advance_clock(Duration::from_millis(50));
        ui.cx.run_until_parked();
    }
    assert_eq!(renders(&ui), before);
}

#[gpui::test]
fn the_overlay_shows_the_log_and_mutes(cx: &mut TestAppContext) {
    let (backend, state) = start(Scene::Live, cx);
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Overlay::new(state.clone(), cx));
        Root::new(view, window, cx)
    });
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    for (width, scale) in [(520., 1.), (380., 1.6)] {
        configure(
            &backend,
            json!({ "ui": { "font_scale": scale, "language": "es" } }),
        );
        cx.simulate_resize(size(px(width), px(260.)));
        audit::clear();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let targets = audit::targets();
        let problems = check(&targets, size(px(width), px(260.)), "overlay");
        assert!(problems.is_empty(), "{problems}");
    }
    let mute = audit::targets()["overlay-mute"].bounds.center();
    cx.simulate_click(mute, Modifiers::default());
    cx.run_until_parked();
    assert!(backend.config().alerts.muted);
}

/// Sizes, distances and sides of the window, from the layout.
fn check(
    targets: &BTreeMap<String, audit::Target>,
    window: gpui::Size<Pixels>,
    place: &str,
) -> String {
    let mut problems = Vec::new();
    let half = px(0.5);
    for (id, target) in targets {
        let (b, min) = (target.bounds, target.min_height);
        if b.size.width < px(kit::TARGET) || b.size.height < px(min.max(kit::TARGET)) {
            problems.push(format!("{id} is only {:?}", b.size));
        }
        // A part that is scrolled away cannot be tapped.
        let b = target.visible;
        if b.is_empty() {
            continue;
        }
        let cut = b.size.width < target.bounds.size.width - half;
        if cut || b.left() < -half || b.right() > window.width + half {
            problems.push(format!("{id} leaves the window: {b:?}"));
        }
        for (other, t) in
            targets.range::<String, _>((std::ops::Bound::Excluded(id), std::ops::Bound::Unbounded))
        {
            // The button to jump floats over the rows.
            if id == "jump" || other == "jump" {
                continue;
            }
            let o = t.visible;
            if o.is_empty() {
                continue;
            }
            let across = (o.left() - b.right()).max(b.left() - o.right());
            let down = (o.top() - b.bottom()).max(b.top() - o.bottom());
            if across.max(down) < kit::GAP - half {
                problems.push(format!("{id} and {other}: {across:?} apart, {down:?} down"));
            }
        }
    }
    if problems.is_empty() {
        return String::new();
    }
    format!("{place}:\n{}\n", problems.join("\n"))
}

#[gpui::test]
fn every_target_is_large_and_apart_on_every_screen(cx: &mut TestAppContext) {
    let sheets = Tab::ALL
        .map(Sheet::Settings)
        .into_iter()
        .chain([Sheet::Channel(channel(2), Some(Tab::Input))])
        .collect::<Vec<_>>();
    let mut measured = 0;
    let mut problems = String::new();
    for (name, scene) in Scene::ALL {
        let mut ui = open(scene, cx);
        if scene == Scene::Live {
            // Shows the sound outputs and the gate slider too.
            let config = ui.backend.config();
            let mut channels = json!(config.channels);
            channels[1]["gate_dbfs"] = json!(-45.0);
            configure(
                &ui.backend,
                json!({ "channels": channels, "alerts": { "sound": { "enabled": true } } }),
            );
        }
        for (width, height) in [(1180., 780.), (760., 520.), (1920., 1080.)] {
            for (language, scale) in [("en", 0.8), ("es", 1.0), ("es", 1.6)] {
                let place = format!("{name} {width}x{height} {language} {scale}");
                let extent = size(px(width), px(height));
                ui.cx.simulate_resize(extent);
                configure(
                    &ui.backend,
                    json!({ "ui": { "language": language, "font_scale": scale } }),
                );
                ui.sheet(None);
                let behind = ui.targets();
                problems += &check(&behind, extent, &place);
                measured += behind.len();
                // The sheets do not depend on the other scenes.
                if !matches!(scene, Scene::Live | Scene::FirstRun) {
                    continue;
                }
                for sheet in &sheets {
                    ui.sheet(Some(*sheet));
                    let mut targets = ui.targets();
                    targets.retain(|id, _| !behind.contains_key(id));
                    assert!(targets.contains_key("sheet-close"));
                    problems += &check(&targets, extent, &format!("{place} {sheet:?}"));
                    measured += targets.len();
                }
            }
        }
        drop(ui.main);
    }
    assert!(problems.is_empty(), "{problems}");
    println!("{measured} targets measured");
}

#[gpui::test]
fn each_problem_offers_its_way_out(cx: &mut TestAppContext) {
    let notice = |ui: &mut Ui, kind: &str| {
        let id = format!("notice-{kind}");
        assert!(ui.shows(&id), "{id}");
        id
    };
    let mut ui = open(Scene::FirstRun, cx);
    notice(&mut ui, "ChooseInput");
    assert!(ui.shows("other-ModelMissing"));
    let download = notice(&mut ui, "ModelMissing");
    ui.tap(&download);
    let cancel = notice(&mut ui, "ModelDownloading");
    ui.tap(&cancel);
    notice(&mut ui, "ModelMissing");
    ui.tap("notice-ChooseInput");
    ui.tap("device-0");
    assert!(ui.backend.config().input.device.is_some());
    ui.sheet(None);
    notice(&mut ui, "ChooseChannels");

    notice(&mut open(Scene::MicDenied, cx), "MicrophoneDenied");
    notice(&mut open(Scene::ConfigError, cx), "ConfigInvalid");
    let mut lost = open(Scene::DeviceLost, cx);
    notice(&mut lost, "DeviceLost");
    // The log stays, with the problem above it.
    assert!(lost.targets().keys().any(|id| id.starts_with("message-")));
}

#[gpui::test]
fn an_unclear_message_never_looks_like_a_keyword(cx: &mut TestAppContext) {
    let ui = open(Scene::Live, cx);
    ui.state.read_with(&ui.cx, |state, cx| {
        let log = state.log.read(cx);
        let mut messages = (1..=log.last_id()).filter_map(|id| log.message(id));
        let unclear = messages.find(|m| m.unclear).unwrap();
        let mut unclear = (**unclear).clone();
        // Even when a backend sends the positions anyway.
        unclear.keywords = vec![opencomm_core::model::KeywordHit {
            keyword: "playback".into(),
            start: 17,
            end: 25,
        }];
        assert!(!super::chat::has_keyword(&unclear));
        unclear.unclear = false;
        assert!(super::chat::has_keyword(&unclear));
    });
}

/// Animations jump to their end when the system asks for less motion. The alert is no decoration.
#[gpui::test]
fn less_motion_keeps_the_alert_visible(cx: &mut TestAppContext) {
    let mut ui = open(Scene::NoModel, cx);
    ui.cx.update(|_, cx| cx.set_reduce_motion(true));
    let flash = ui.main.read_with(&ui.cx, |main, _| main.flash.clone());
    let shown = |ui: &Ui| flash.read_with(&ui.cx, |flash, _| flash.current);
    let alert = |ui: &mut Ui, keyword| {
        ui.backend
            .request(Request::TestAlert(TestAlert { keyword }))
            .wait_blocking()
            .unwrap();
        ui.wait(Duration::from_millis(100));
    };

    alert(&mut ui, false);
    assert_eq!(shown(&ui), Some(AlertLevel::Normal));
    ui.wait(Duration::from_secs(1));
    assert_eq!(shown(&ui), None);

    // A plain message right after a keyword leaves the stronger alert in place.
    alert(&mut ui, true);
    alert(&mut ui, false);
    ui.wait(Duration::from_secs(2));
    assert_eq!(shown(&ui), Some(AlertLevel::Keyword));
    ui.wait(Duration::from_secs(1));
    assert_eq!(shown(&ui), None);
}
