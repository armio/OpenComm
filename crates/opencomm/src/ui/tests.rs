//! The real window over the demo backend, without a display.

use super::{
    chat::ChatView,
    kit::{self, audit},
    log::tests::{channel, message, said, started},
    main_view::MainView,
    notices::Headline,
    overlay::{self, Overlay},
    state::{AppState, CONFIRM_WINDOW, Confirm, Notice, Sheet, Tab, Toast, Weight},
    theme::Look,
};
use crate::demo::{DemoBackend, DemoPlatform, Scene};
use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseMoveEvent, Pixels, Point, Size,
    TestAppContext, VisualTestContext, point, px, size,
};
use gpui_component::Root;
use opencomm_core::{
    api::{ApiError, ErrorCode, Request, TestAlert, UpdateConfig},
    backend::{AppBackend, PendingReply},
    config::ConfigIssue,
    events::{AlertLevel, AppEvent},
    model::{LossCause, MessageKind, SystemMarker},
    paths::AppPaths,
    status::{CaptureState, DeviceFailure, ModelState, ProblemKind, QueueStatus},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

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
    let paths = AppPaths::under(Path::new("/demo"));
    let state = cx.update(|cx| {
        gpui_component::init(cx);
        cx.new(|cx| AppState::new(app, Arc::new(DemoPlatform), paths, cx))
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

    fn notices(&mut self) -> Vec<Notice> {
        self.cx.run_until_parked();
        self.state.read_with(&self.cx, |state, _| state.notices())
    }

    fn toasts(&self) -> Vec<Toast> {
        self.state
            .read_with(&self.cx, |state, _| state.toasts.clone())
    }

    /// What the floating window says, in a window with room for a sentence.
    fn headline(&mut self) -> Headline {
        self.cx.run_until_parked();
        self.cx
            .read(|cx| super::notices::headline(self.state.read(cx), false, cx))
    }

    fn look(&mut self, language: &str, scale: f64, extent: Size<Pixels>) {
        configure(
            &self.backend,
            json!({ "ui": { "language": language, "font_scale": scale } }),
        );
        self.cx.simulate_resize(extent);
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
                ui.state.update(&mut ui.cx, |state, cx| {
                    state.toast("Copied", Some("and a line that explains it".into()), cx)
                });
                let behind = ui.targets();
                assert!(behind.keys().any(|id| id.starts_with("toast-")));
                problems += &check(&behind, extent, &place);
                measured += behind.len();
                // The sheets do not depend on the other scenes.
                if !matches!(scene, Scene::Live | Scene::FirstRun) {
                    continue;
                }
                for sheet in &sheets {
                    ui.sheet(Some(*sheet));
                    let mut targets = ui.targets();
                    // More rows of the log show when the message leaves it for the sheet.
                    targets.retain(|id, _| {
                        id.starts_with("toast-")
                            || !behind.contains_key(id) && !id.starts_with("message-")
                    });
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

/// Missing a keyword costs more than one mark too many, and the tag tells that the text is a guess.
#[gpui::test]
fn an_unclear_message_shows_its_keyword_and_its_tag(cx: &mut TestAppContext) {
    let ui = open(Scene::Live, cx);
    ui.state.read_with(&ui.cx, |state, cx| {
        let log = state.log.read(cx);
        let mut messages = (1..=log.last_id()).filter_map(|id| log.message(id));
        let unclear = messages.find(|m| m.unclear).unwrap();
        assert_eq!(unclear.keywords[0].keyword, "playback");
        assert!(super::chat::has_keyword(unclear));
        // Without a text there is nothing to mark, whatever a backend sends.
        let mut nothing = (**unclear).clone();
        nothing.text = String::new();
        assert!(nothing.not_understood());
        assert!(!super::chat::has_keyword(&nothing));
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

fn channel_name(ui: &Ui, number: u16) -> Option<String> {
    let config = ui.backend.config();
    config.channel(channel(number)).map(|c| c.name.clone())
}

fn type_into(ui: &mut Ui, field: &str, text: &str) {
    ui.tap(field);
    ui.cx.simulate_input(text);
    ui.cx.run_until_parked();
}

#[gpui::test]
fn a_typed_name_is_saved_however_the_sheet_closes(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    for way in ["done", "outside", "escape", "other sheet"] {
        ui.sheet(Some(Sheet::Channel(channel(2), None)));
        let before = channel_name(&ui, 2).unwrap();
        type_into(&mut ui, "channel-name", "x");
        match way {
            "done" => ui.tap("sheet-close"),
            "outside" => {
                let at = point(px(30.), px(400.));
                ui.cx.simulate_click(at, Modifiers::default());
            }
            "escape" => ui
                .state
                .update(&mut ui.cx, |state, cx| state.close_sheet(cx)),
            _ => ui.sheet(Some(Sheet::Settings(Tab::Input))),
        }
        ui.cx.run_until_parked();
        let after = channel_name(&ui, 2).unwrap();
        assert_eq!(after.len(), before.len() + 1, "{way}: {after:?}");
    }
}

#[gpui::test]
fn a_removed_channel_does_not_come_back_with_its_typed_name(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.cx.simulate_resize(size(px(1180.), px(1600.)));
    ui.sheet(Some(Sheet::Channel(channel(5), None)));
    type_into(&mut ui, "channel-name", "x");
    ui.tap("channel-remove");
    ui.wait(Duration::from_millis(500));
    ui.tap("channel-remove");
    assert_eq!(channel_name(&ui, 5), None);
}

#[gpui::test]
fn a_finger_scrolls_from_a_text_field_and_a_tap_writes_in_it(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.sheet(Some(Sheet::Settings(Tab::Alerts)));
    while ui.place("keyword-field").bottom() > px(760.) {
        ui.drag(point(px(800.), px(600.)), -100.);
        ui.wait(Duration::from_secs(3));
    }
    let before = ui.place("keyword-field");
    ui.drag(before.center(), 150.);
    ui.wait(Duration::from_secs(3));
    let after = ui.place("keyword-field");
    assert!(
        after.top() > before.top() + px(100.),
        "{before:?} {after:?}"
    );
    ui.cx.simulate_input("nothing");
    type_into(&mut ui, "keyword-field", "wedge");
    ui.tap("keyword-add");
    assert_eq!(
        ui.backend.config().alerts.keywords.last().unwrap().word,
        "wedge"
    );
}

/// Speech that was lost has a channel, but nobody said the text of the marker.
#[gpui::test]
fn a_marker_with_a_channel_is_no_speech(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.fill_log(200);
    let mut lost = message(5000, Some(2), "Speech could not be transcribed");
    lost.kind = MessageKind::System;
    lost.marker = Some(SystemMarker::TranscriptionFailed);
    lost.loss = Some(LossCause::TooLate);
    lost.duration_ms = 2400;
    let line =
        super::chat::marker_line(&lost, &ui.backend.config(), super::i18n::Lang::Es.strings());
    assert!(
        line.starts_with("Stage Manager: Voz perdida: 2.4 s."),
        "{line}"
    );
    let event = AppEvent::Message {
        message: Arc::new(lost),
        utterance: None,
    };
    let scroller = ui.chat.read_with(&ui.cx, |chat, _| chat.scroller.clone());
    ui.backend.publish(event);
    ui.cx.run_until_parked();
    assert!(
        !ui.shows("message-5000"),
        "no flag and no copy for a marker"
    );
    scroller.update(&mut ui.cx, |s, cx| s.scroll_to_item(10, cx));
    ui.cx.run_until_parked();
    let mut again = message(5001, Some(2), "");
    again.kind = MessageKind::System;
    again.marker = Some(SystemMarker::AudioMissed);
    ui.backend.publish(AppEvent::Message {
        message: Arc::new(again),
        utterance: None,
    });
    ui.cx.run_until_parked();
    assert_eq!(ui.missed(), 0);
}

/// A lost sentence with its cause is long, and both of its ends say something.
#[gpui::test]
fn a_long_marker_wraps_in_the_smallest_window(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    let mut lost = message(5000, None, "Audio was lost");
    lost.kind = MessageKind::System;
    lost.marker = Some(SystemMarker::AudioMissed);
    lost.loss = Some(LossCause::Overrun);
    lost.duration_ms = 5_604_200;
    ui.backend.publish(AppEvent::Message {
        message: Arc::new(lost),
        utterance: None,
    });
    for (scale, width, height) in [(1.6, 760., 520.), (1.0, 1440., 900.)] {
        ui.look("es", scale, size(px(width), px(height)));
        ui.targets();
        let marker = ui.cx.debug_bounds("marker").unwrap();
        assert!(marker.left() >= px(0.), "{scale}: {marker:?}");
        assert!(marker.right() <= px(width), "{scale}: {marker:?}");
    }
}

#[gpui::test]
fn speech_without_text_is_never_an_empty_row(cx: &mut TestAppContext) {
    let ui = open(Scene::NotUnderstood, cx);
    ui.state.read_with(&ui.cx, |state, cx| {
        let log = state.log.read(cx);
        let last = log.message(log.last_id()).unwrap();
        assert!(last.not_understood());
        let strings = super::i18n::Lang::Es.strings();
        let shown = super::chat::spoken(last, strings);
        assert_eq!(shown, "(alguien habló, no se entendió)");
    });
}

#[gpui::test]
fn an_overloaded_model_is_impossible_to_overlook(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Overloaded, cx);
    let messages = ui.rows();
    ui.backend.advance(1000);
    ui.wait(Duration::from_secs(2));
    assert_eq!(ui.rows(), messages + 3, "15 utterances wait");
    let targets = ui.targets();
    assert!(targets.contains_key("notice-TranscriptionBehind"));
    let drawn = targets.keys().filter(|id| id.starts_with("message-"));
    assert!(drawn.count() >= 3);
    assert!(ui.state.read_with(&ui.cx, |state, _| state.is_behind()));
    ui.tap("notice-TranscriptionBehind");
    let sheet = ui.state.read_with(&ui.cx, |state, _| state.sheet);
    assert_eq!(sheet, Some(Sheet::Settings(Tab::Transcription)));
}

#[gpui::test]
fn lasting_problems_have_a_band_and_no_message_that_goes_away(cx: &mut TestAppContext) {
    use ProblemKind::*;
    let mut ui = open(Scene::Live, cx);
    let notices = |ui: &Ui| ui.state.read_with(&ui.cx, |state, _| state.notices());
    let toasts = |ui: &Ui| ui.state.read_with(&ui.cx, |state, _| state.toasts.len());
    let trouble = |ui: &mut Ui, kinds: &[ProblemKind]| {
        ui.backend.trouble(kinds);
        ui.cx.run_until_parked();
    };
    trouble(&mut ui, &[Log]);
    assert_eq!(notices(&ui), [Notice::Problem(Log)]);
    assert!(ui.shows("notice-Log"));
    assert_eq!(toasts(&ui), 0);
    ui.wait(Duration::from_secs(60));
    assert!(ui.shows("notice-Log"));

    // The backend sends the oldest first, the screen shows the most urgent first.
    trouble(
        &mut ui,
        &[
            Download,
            Sound,
            Clips,
            Socket,
            ModelOnProcessor,
            TranscriptionBehind,
            Model,
            Log,
            Capture,
            AudioDriver,
        ],
    );
    let order = [
        AudioDriver,
        Log,
        Model,
        TranscriptionBehind,
        ModelOnProcessor,
        Socket,
        Clips,
        Sound,
        Download,
    ];
    assert_eq!(notices(&ui), order.map(Notice::Problem));
    // One band and the way to the others, so the log stays.
    let targets = ui.targets();
    assert!(!targets.contains_key("notice-Log"));
    assert!(targets.keys().any(|id| id.starts_with("message-")));
    ui.tap("more-problems");
    assert!(ui.shows("notice-Log"));
    ui.tap("more-problems");
    assert!(!ui.shows("notice-Log"));

    trouble(&mut ui, &[InputDevice]);
    assert_eq!(notices(&ui), [Notice::DeviceLost]);
    trouble(&mut ui, &[ModelOnProcessor]);
    ui.tap("other-ModelOnProcessor");
    assert!(notices(&ui).is_empty());
    trouble(&mut ui, &[]);
    ui.wait(Duration::from_millis(10));
    trouble(&mut ui, &[ModelOnProcessor]);
    assert_eq!(notices(&ui).len(), 1, "it came back");
}

#[gpui::test]
fn a_message_behind_a_sheet_stays_unread(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.cx.update(|window, _| window.activate_window());
    ui.cx.run_until_parked();
    let unread = |ui: &Ui| ui.state.read_with(&ui.cx, |state, _| state.unread);
    ui.backend.say(1, "Copy");
    ui.cx.run_until_parked();
    assert_eq!(unread(&ui), 0, "the user looks at the log");
    ui.sheet(Some(Sheet::Settings(Tab::Input)));
    ui.backend.say(1, "playback");
    ui.cx.run_until_parked();
    assert_eq!(unread(&ui), 1);
    ui.sheet(None);
    assert_eq!(unread(&ui), 0);
}

#[gpui::test]
fn a_device_that_disappeared_is_used_only_after_another_tap(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.sheet(Some(Sheet::Settings(Tab::Input)));
    let device = |ui: &Ui| ui.backend.config().input.device.clone().unwrap();
    let before = device(&ui);
    ui.backend.unplug("demo:x32");
    ui.tap("device-1");
    ui.wait(Duration::from_millis(500));
    ui.tap("device-1");
    assert_eq!(device(&ui), before);
    ui.wait(Duration::from_millis(500));
    ui.tap("device-1");
    assert_eq!(device(&ui), "demo:x32");
    let name = ui.backend.config().input.device_name.clone();
    assert_eq!(name.as_deref(), Some("X-USB"));
}

/// The question about a second that is missed is only true while something is heard, and the id stays
/// beside it, because nothing else tells two inputs with one name apart.
#[gpui::test]
fn another_input_asks_for_a_second_tap_only_while_one_is_heard(cx: &mut TestAppContext) {
    let device = |ui: &Ui| ui.backend.config().input.device.clone().unwrap();
    for state in [
        CaptureState::Stopped,
        CaptureState::Starting,
        CaptureState::Reconnecting,
    ] {
        let mut ui = open(Scene::Live, cx);
        ui.backend.capture(|capture| capture.state = state);
        ui.sheet(Some(Sheet::Settings(Tab::Input)));
        ui.tap("device-1");
        assert_eq!(device(&ui), "demo:x32", "{state:?}");
    }
    let mut ui = open(Scene::Live, cx);
    assert_eq!(ui.capture(), CaptureState::Running);
    ui.sheet(Some(Sheet::Settings(Tab::Input)));
    let before = device(&ui);
    ui.tap("device-1");
    assert_eq!(device(&ui), before);
    ui.wait(Duration::from_millis(500));
    ui.tap("device-1");
    assert_eq!(device(&ui), "demo:x32");
    let ask = super::settings::question("Tap again.", Some("coreaudio:1"));
    assert_eq!(ask, "Tap again.\ncoreaudio:1");
}

#[gpui::test]
fn notifications_are_allowed_from_the_settings(cx: &mut TestAppContext) {
    let mut ui = open(Scene::FirstRun, cx);
    configure(&ui.backend, json!({ "alerts": { "notification": true } }));
    ui.sheet(Some(Sheet::Settings(Tab::Alerts)));
    ui.tap("allow-notifications");
    ui.wait(Duration::from_secs(2));
    assert!(!ui.shows("allow-notifications"));
}

#[gpui::test]
fn other_spellings_and_a_distant_port_need_no_file(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.cx.simulate_resize(size(px(1180.), px(2400.)));
    ui.sheet(Some(Sheet::Settings(Tab::Alerts)));
    ui.tap("aliases-0");
    type_into(&mut ui, "alias-field", "foj");
    ui.tap("alias-add");
    let aliases = |ui: &Ui| ui.backend.config().alerts.keywords[0].aliases.clone();
    assert_eq!(aliases(&ui).last().unwrap(), "foj");
    let count = aliases(&ui).len();
    let last = format!("alias-{}", count - 1);
    ui.tap(&last);
    ui.wait(Duration::from_millis(500));
    ui.tap(&last);
    assert_eq!(aliases(&ui).len(), count - 1);

    ui.sheet(Some(Sheet::Settings(Tab::Agents)));
    let port = |ui: &Ui| ui.backend.config().mcp.port;
    let before = port(&ui);
    ui.tap("port-free");
    ui.tap("port-apply");
    assert_ne!(port(&ui), before);
    assert!(!ui.shows("port-apply"));
    type_into(&mut ui, "port-field", "99999");
    ui.tap("port-apply");
    assert_ne!(port(&ui), 0);
}

#[gpui::test]
fn the_overlay_keeps_a_keyword_and_a_tap_clears_the_unread_count(cx: &mut TestAppContext) {
    let (backend, state) = start(Scene::Live, cx);
    let mut overlay = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Overlay::new(state.clone(), cx));
        overlay = Some(view.clone());
        Root::new(view, window, cx)
    });
    let overlay = overlay.unwrap();
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    cx.simulate_resize(size(px(520.), px(260.)));
    cx.run_until_parked();
    backend.say(1, "playback");
    backend.say(2, "Copy");
    cx.run_until_parked();
    let level = overlay.read_with(cx, |overlay, _| overlay.level());
    assert_eq!(level, Some(AlertLevel::Keyword));
    assert_eq!(state.read_with(cx, |state, _| state.unread), 2);
    cx.simulate_click(point(px(260.), px(200.)), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(state.read_with(cx, |state, _| state.unread), 0);
}

/// A pending utterance and a long text in a small window must not push the message away.
#[gpui::test]
fn the_smallest_overlay_still_shows_the_newest_message(cx: &mut TestAppContext) {
    let (backend, state) = start(Scene::Live, cx);
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Overlay::new(state.clone(), cx));
        Root::new(view, window, cx)
    });
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    cx.simulate_resize(size(px(380.), px(180.)));
    backend.say(1, &"Copy, dame un standby para el walk-in. ".repeat(8));
    cx.run_until_parked();
    let shown = cx.debug_bounds("overlay-message-0").unwrap();
    assert!(shown.size.height > px(40.), "{shown:?}");
    assert!(
        shown.top() >= px(68.) && shown.bottom() <= px(180.),
        "{shown:?}"
    );
    assert!(shown.left() < px(20.), "in the visible column: {shown:?}");
}

fn name_channels(ui: &Ui, count: u16) {
    let channels: Vec<_> = (1..=count)
        .map(|n| json!({ "index": n, "name": format!("Canal de producción {n}") }))
        .collect();
    configure(&ui.backend, json!({ "channels": channels }));
}

const OUTSIDE: Point<Pixels> = point(px(30.), px(400.));

/// Nobody typed anything, so closing the sheet may not write an old name over a new one.
#[gpui::test]
fn a_rename_by_an_agent_survives_an_open_sheet(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    let rename = |ui: &Ui, name: &str| {
        let mut channels = json!(ui.backend.config().channels);
        channels[1]["name"] = json!(name);
        configure(&ui.backend, json!({ "channels": channels }));
    };
    ui.sheet(Some(Sheet::Channel(channel(2), None)));
    rename(&ui, "Agente SM");
    ui.tap("sheet-close");
    assert_eq!(channel_name(&ui, 2).unwrap(), "Agente SM");

    // The field that nobody touched shows the new name.
    ui.sheet(Some(Sheet::Channel(channel(2), None)));
    rename(&ui, "SM");
    ui.cx.run_until_parked();
    type_into(&mut ui, "channel-name", "x");
    ui.tap("sheet-close");
    assert_eq!(channel_name(&ui, 2).unwrap().len(), 3);
}

#[gpui::test]
fn what_was_typed_in_the_settings_survives_the_end_of_the_sheet(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.cx.simulate_resize(size(px(1180.), px(2600.)));
    let closed = |ui: &mut Ui, tab, field: &str, text: &str| {
        ui.sheet(Some(Sheet::Settings(tab)));
        if field == "alias-field" {
            ui.tap("aliases-0");
        }
        type_into(ui, field, text);
        ui.cx.simulate_click(OUTSIDE, Modifiers::default());
        ui.cx.run_until_parked();
        assert_eq!(ui.state.read_with(&ui.cx, |state, _| state.sheet), None);
    };
    closed(&mut ui, Tab::Alerts, "keyword-field", "wedge");
    let config = ui.backend.config();
    assert_eq!(config.alerts.keywords.last().unwrap().word, "wedge");
    closed(&mut ui, Tab::Alerts, "alias-field", "foj");
    let config = ui.backend.config();
    assert_eq!(config.alerts.keywords[0].aliases.last().unwrap(), "foj");
    closed(&mut ui, Tab::Transcription, "vocabulary-field", "wedgito");
    let config = ui.backend.config();
    assert_eq!(config.transcription.vocabulary.last().unwrap(), "wedgito");
    // The title starts nothing by itself, and is there again.
    let session = |ui: &Ui| {
        let session = ui.state.read_with(&ui.cx, |state, _| state.session.clone());
        session.unwrap()
    };
    let before = session(&ui);
    closed(&mut ui, Tab::Session, "session-title", "Gala");
    assert_eq!(session(&ui).id, before.id);
    ui.sheet(Some(Sheet::Settings(Tab::Session)));
    ui.tap("session-new");
    ui.wait(Duration::from_millis(500));
    ui.tap("session-new");
    assert_eq!(session(&ui).title, "Gala");

    let toasts = |ui: &Ui| ui.state.read_with(&ui.cx, |state, _| state.toasts.clone());
    ui.wait(Duration::from_secs(20));
    let port = ui.backend.config().mcp.port;
    // The new text goes behind the old one.
    closed(&mut ui, Tab::Agents, "port-field", "9");
    assert_eq!(ui.backend.config().mcp.port, port);
    assert!(toasts(&ui).iter().any(|toast| toast.error));
    ui.wait(Duration::from_secs(20));
    ui.sheet(Some(Sheet::Settings(Tab::Agents)));
    ui.tap("port-free");
    ui.cx.simulate_click(OUTSIDE, Modifiers::default());
    ui.cx.run_until_parked();
    let port = ui.backend.config().mcp.port;
    assert!(toasts(&ui).iter().all(|toast| !toast.error));
    let told = toasts(&ui).pop().unwrap();
    assert!(told.title.contains(&port.to_string()), "{told:?}");
}

#[gpui::test]
fn what_was_typed_survives_the_end_of_the_window(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.sheet(Some(Sheet::Channel(channel(2), None)));
    type_into(&mut ui, "channel-name", "x");
    let before = channel_name(&ui, 2).unwrap();
    ui.cx.simulate_close();
    ui.cx.run_until_parked();
    let after = channel_name(&ui, 2).unwrap();
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
}

/// How many messages are on the screen from their first to their last line, and the height of all
/// that shows messages.
fn full_rows(ui: &mut Ui) -> (usize, f32) {
    let targets = ui.targets();
    let rows: Vec<_> = targets
        .iter()
        .filter(|(id, row)| id.starts_with("message-") && !row.visible.is_empty())
        .map(|(_, row)| row)
        .collect();
    let edges = |part: fn(&Bounds<Pixels>) -> Pixels| {
        rows.iter()
            .map(|row| part(&row.visible).as_f32())
            .collect::<Vec<_>>()
    };
    let top = edges(Bounds::top).into_iter().fold(f32::MAX, f32::min);
    let bottom = edges(Bounds::bottom).into_iter().fold(0., f32::max);
    let whole = rows.iter().filter(|row| row.visible == row.bounds).count();
    (whole, (bottom - top).max(0.))
}

const SIZES: [(f32, f32); 4] = [(760., 520.), (1024., 600.), (1024., 768.), (1180., 780.)];
const LOOKS: [(&str, f64); 5] = [
    ("en", 0.8),
    ("es", 1.0),
    ("es", 1.2),
    ("en", 1.6),
    ("es", 1.6),
];

#[gpui::test]
fn many_channels_and_problems_leave_two_rows_of_the_log(cx: &mut TestAppContext) {
    use ProblemKind::*;
    let mut ui = open(Scene::Live, cx);
    name_channels(&ui, 64);
    // The kind of message that a crew sends all the time. It has one line of text.
    ui.fill_log(200);
    let every = [
        Download,
        Sound,
        Clips,
        Socket,
        ModelOnProcessor,
        TextFiles,
        Model,
        Log,
        AudioDriver,
    ];
    // Two of them with short and with long texts, then none, one and all.
    let cases: [&[ProblemKind]; 8] = [
        &[ModelOnProcessor, Log],
        &[Log, AudioDriver],
        &[Sound, Clips],
        &[Socket, TextFiles],
        &[Download, TranscriptionBehind],
        &[],
        &[Log],
        &every,
    ];
    let mut problems = String::new();
    let mut cramped = Vec::new();
    for (width, height) in SIZES {
        for (language, scale) in LOOKS {
            for kinds in cases {
                let extent = size(px(width), px(height));
                ui.look(language, scale, extent);
                ui.backend.trouble(kinds);
                // Without the messages about the same problems, which go away by themselves.
                ui.wait(Duration::from_secs(20));
                let place = format!("{width}x{height} {language} {scale} with {kinds:?}");
                let targets = ui.targets();
                problems += &check(&targets, extent, &place);
                let (rows, room) = full_rows(&mut ui);
                println!("{place}: {rows} rows, {room} px");
                if rows < 2 {
                    cramped.push(format!("{place}: {rows} rows, {room} px"));
                }
            }
        }
    }
    // A small window has no room for the buttons beside the words. One tap shows them.
    ui.cx.simulate_resize(size(px(760.), px(520.)));
    assert!(!ui.shows("notice-Log"));
    ui.backend.trouble(&[Log]);
    ui.tap("details-Log");
    assert!(ui.shows("notice-Log"));
    ui.tap("more-problems");
    assert!(!ui.shows("notice-Log"));
    assert!(problems.is_empty(), "{problems}");
    assert!(cramped.is_empty(), "{cramped:#?}");
}

/// Nobody may have to know that a card scrolls to find the way out of a problem.
#[gpui::test]
fn an_opened_notice_shows_its_buttons_without_scrolling(cx: &mut TestAppContext) {
    let mut hidden = Vec::new();
    for (name, scene) in Scene::ALL {
        let mut ui = open(scene, cx);
        name_channels(&ui, 64);
        for (width, height) in SIZES {
            for (language, scale) in LOOKS {
                ui.look(language, scale, size(px(width), px(height)));
                let Some(first) = ui.notices().first().copied() else {
                    continue;
                };
                ui.state
                    .update(&mut ui.cx, |state, cx| state.show_all_notices(true, cx));
                let id = super::notices::name(first);
                for (target, at) in ui.targets() {
                    let own = target == format!("notice-{id}") || target == format!("other-{id}");
                    if own && at.visible != at.bounds {
                        hidden.push(format!(
                            "{name} {width}x{height} {language} {scale}: {at:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(hidden.is_empty(), "{hidden:#?}");
}

#[gpui::test]
fn muting_says_that_the_flash_stays(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.tap("mute");
    let toasts = ui.state.read_with(&ui.cx, |state, _| state.toasts.clone());
    assert_eq!(toasts.len(), 1);
    assert!(toasts[0].title.contains("flash"), "{toasts:?}");
}

#[gpui::test]
fn another_spelling_keeps_an_exact_keyword_exact(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.cx.simulate_resize(size(px(1180.), px(2600.)));
    configure(
        &ui.backend,
        json!({ "alerts": { "keywords": [{ "word": "go", "aliases": [], "exact": true }] } }),
    );
    ui.sheet(Some(Sheet::Settings(Tab::Alerts)));
    ui.tap("aliases-0");
    type_into(&mut ui, "alias-field", "gou");
    ui.tap("alias-add");
    let keyword = ui.backend.config().alerts.keywords[0].clone();
    assert_eq!(keyword.aliases, ["gou"]);
    assert!(keyword.exact);
}

/// The user may see nothing but the overlay, and "Listening" is no answer while messages are lost.
#[gpui::test]
fn the_overlay_tells_what_is_wrong(cx: &mut TestAppContext) {
    let (backend, state) = start(Scene::Live, cx);
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Overlay::new(state.clone(), cx));
        Root::new(view, window, cx)
    });
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let headline = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.read(|cx| super::notices::headline(state.read(cx), false, cx))
    };
    let nothing = headline(cx);
    assert_eq!((nothing.text.as_ref(), nothing.wrong), ("Listening", false));
    assert_eq!(nothing.mark, None);
    assert!(cx.debug_bounds("overlay-mark").is_none());

    // The state stays, with a mark, and a tap shows the main window.
    backend.trouble(&[ProblemKind::Sound]);
    let minor = headline(cx);
    assert_eq!((minor.text.as_ref(), minor.wrong), ("Listening", false));
    assert_eq!(minor.mark.unwrap(), "The alert sound does not play");
    assert!(cx.debug_bounds("overlay-mark").is_some());
    assert!(cx.debug_bounds("overlay-state").is_some());
    // The mark must not cut the state in the smallest window with the largest text.
    for (language, scale) in [("en", 1.0), ("es", 1.6)] {
        configure(
            &backend,
            json!({ "ui": { "language": language, "font_scale": scale } }),
        );
        cx.simulate_resize(size(px(380.), px(180.)));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("overlay-mark").is_some());
        let state = cx.debug_bounds("overlay-state").unwrap();
        assert!(state.size.width >= px(124.), "{language}: {state:?}");
    }
    configure(
        &backend,
        json!({ "ui": { "language": "en", "font_scale": 1.0 } }),
    );

    backend.trouble(&[ProblemKind::Sound, ProblemKind::Log]);
    let lost = headline(cx);
    assert_eq!(lost.tint, super::theme::DANGER);
    assert_eq!(lost.text, "Messages are not being saved");
    // The smallest window shows it whole, and the bar stays large enough for a finger.
    for (language, scale) in [("en", 0.8), ("es", 1.0), ("es", 1.6)] {
        configure(
            &backend,
            json!({ "ui": { "language": language, "font_scale": scale } }),
        );
        for extent in [size(px(380.), px(180.)), size(px(520.), px(260.))] {
            cx.simulate_resize(extent);
            audit::clear();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let targets = audit::targets();
            let place = format!("{extent:?} {language} {scale}");
            let problems = check(&targets, extent, &place);
            assert!(problems.is_empty(), "{problems}");
            assert!(cx.debug_bounds("overlay-notice").is_some(), "{place}");
            assert!(
                targets["overlay-drag"].bounds.size.width > px(100.),
                "{place}"
            );
        }
    }
}

#[gpui::test]
fn the_status_line_leaves_out_the_session_before_it_is_cut(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    for (language, scale) in [("en", 0.8), ("es", 1.0), ("es", 1.6)] {
        configure(
            &ui.backend,
            json!({ "ui": { "language": language, "font_scale": scale } }),
        );
        for width in [760., 1024., 1180., 1920.] {
            ui.cx.simulate_resize(size(px(width), px(780.)));
            ui.cx.update(|window, _| window.refresh());
            ui.cx.run_until_parked();
            let place = format!("{width} {language} {scale}");
            let agents = ui.cx.debug_bounds("status-agents").unwrap();
            assert!(agents.right() <= px(width), "{place}: {agents:?}");
            if let Some(session) = ui.cx.debug_bounds("status-session") {
                assert!(session.size.width >= px(60.), "{place}: {session:?}");
                assert!(session.right() <= agents.left(), "{place}");
            }
        }
    }
    let session = |ui: &mut Ui, width: f32| {
        ui.cx.simulate_resize(size(px(width), px(780.)));
        ui.cx.run_until_parked();
        ui.cx.debug_bounds("status-session").is_some()
    };
    assert!(session(&mut ui, 1920.));
    assert!(!session(&mut ui, 760.));
}

#[gpui::test]
fn the_status_line_and_the_band_tell_the_same_delay(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Overloaded, cx);
    let (latency, wait) = ui.state.read_with(&ui.cx, |state, _| {
        (state.latency_ms, state.queue.oldest_wait_ms)
    });
    // The last message was later than what waits now, and only one of them is a number to show.
    assert_eq!(
        super::main_view::shown_delay(true, latency, wait).as_deref(),
        Some("11")
    );
    assert_eq!(
        super::main_view::shown_delay(true, Some(29_000), 10_400).as_deref(),
        Some("10")
    );
    assert_eq!(super::main_view::shown_delay(true, Some(29_000), 0), None);
    assert_eq!(
        super::main_view::shown_delay(false, Some(1_240), 0).as_deref(),
        Some("1.2")
    );
    // Speech was dropped, so the band and the floating window say that too, with the same delay.
    let title = "Speech is being lost. The text is 11 s late";
    assert_eq!(ui.headline().text, title);
}

/// The user looks away from the main window for a whole show. Whatever else is wrong, the floating
/// window tells whether it listens.
#[gpui::test]
fn only_what_stops_the_text_hides_the_state_in_the_floating_window(cx: &mut TestAppContext) {
    use ProblemKind::*;
    let mut ui = open(Scene::Live, cx);
    let queue = |ui: &Ui, oldest_wait_ms, dropped| {
        ui.backend.publish(AppEvent::QueueChanged(QueueStatus {
            depth: 3,
            oldest_wait_ms,
            dropped,
        }));
    };
    let told = |ui: &mut Ui| {
        let headline = ui.headline();
        (headline.text.to_string(), headline.mark.is_some())
    };
    // A problem with the alert sound, and text that is late.
    ui.backend.trouble(&[Sound, TranscriptionBehind]);
    queue(&ui, 8_000, 0);
    assert_eq!(told(&mut ui), ("Text is late: 8 s".into(), true));
    // The same, and nothing else: the state says it without a mark.
    ui.backend.trouble(&[TranscriptionBehind]);
    queue(&ui, 8_000, 0);
    assert_eq!(told(&mut ui), ("Text is late: 8 s".into(), false));
    // Now speech is lost, and after it nothing is.
    queue(&ui, 12_000, 1);
    let losing = "Speech is being lost. The text is 12 s late";
    assert_eq!(told(&mut ui), (losing.into(), false));
    ui.backend.trouble(&[]);
    queue(&ui, 0, 1);
    assert_eq!(told(&mut ui), ("Listening".into(), false));
    ui.backend.trouble(&[TranscriptionBehind]);
    queue(&ui, 5_000, 1);
    assert_eq!(told(&mut ui), ("Text is late: 5 s".into(), false));

    // A log that is not saved loses text, but not while nothing is said.
    ui.backend.trouble(&[Sound, Log]);
    queue(&ui, 0, 1);
    let unsaved = "Messages are not being saved";
    assert_eq!(told(&mut ui), (unsaved.into(), false));
    ui.backend
        .capture(|capture| capture.state = CaptureState::Stopped);
    for kinds in [&[Sound][..], &[Log], &[Socket, Clips], &[ModelOnProcessor]] {
        ui.backend.trouble(kinds);
        assert_eq!(told(&mut ui), ("Stopped".into(), true), "{kinds:?}");
    }
    ui.backend.trouble(&[]);
    assert_eq!(told(&mut ui), ("Stopped".into(), false));

    ui.backend.capture(|capture| {
        capture.state = CaptureState::Reconnecting;
        capture.failure = Some(DeviceFailure::NotConnected);
    });
    ui.backend.trouble(&[InputDevice, Sound]);
    let gone = "Dante Virtual Soundcard is not connected";
    assert_eq!(told(&mut ui), (gone.into(), false));
}

/// An older model goes on working while a new one is downloaded.
#[gpui::test]
fn a_new_model_does_not_hide_that_the_old_one_works(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Downloading, cx);
    let headline = ui.headline();
    assert!(headline.wrong, "{}", headline.text);
    ui.state.update(&mut ui.cx, |state, _| {
        state.model.as_mut().unwrap().loaded_id = Some("cohere-nano".into());
    });
    let headline = ui.headline();
    assert_eq!(
        (headline.text.as_ref(), headline.wrong),
        ("Listening", false)
    );
    assert_eq!(headline.mark.unwrap(), "Downloading the speech model");
}

/// The table beside the rule names each kind. A new one must be put in it on purpose.
#[test]
fn each_problem_has_its_weight() {
    use ProblemKind::*;
    let of = |kind| Notice::Problem(kind).weight();
    for kind in [
        Log,
        Capture,
        InputDevice,
        NoInputDevice,
        NoChannels,
        AudioDriver,
    ] {
        assert_eq!(of(kind), Weight::Replaces, "{kind:?}");
    }
    for kind in [Sound, Socket, Clips, TextFiles, ModelOnProcessor, Download] {
        assert_eq!(of(kind), Weight::Mark, "{kind:?}");
    }
    assert_eq!(of(TranscriptionBehind), Weight::WhileDropping);
    assert_eq!(of(Model), Weight::WithoutModel);
    for notice in [
        Notice::ConfigInvalid,
        Notice::ConfigUnused,
        Notice::ModelLoading,
    ] {
        assert_eq!(notice.weight(), Weight::Mark, "{notice:?}");
    }
}

/// Only the system knows whether another program holds the input, and only a device that it does not
/// list is "not connected".
#[gpui::test]
fn each_reason_of_a_lost_input_has_its_own_advice(cx: &mut TestAppContext) {
    use DeviceFailure::*;
    let mut ui = open(Scene::DeviceLost, cx);
    ui.look("en", 1., size(px(1180.), px(780.)));
    let expected = [
        (NotConnected, "Dante Virtual Soundcard is not connected"),
        (Ambiguous, "Two inputs are named Dante Virtual Soundcard"),
        (
            InUse,
            "Another program has taken Dante Virtual Soundcard for itself",
        ),
        (CannotOpen, "Dante Virtual Soundcard does not open"),
        (NoAudio, "Dante Virtual Soundcard sends no audio"),
    ];
    for (failure, title) in expected {
        ui.backend.capture(|capture| {
            capture.failure = Some(failure);
            capture.reason = Some("the words of the system".into());
        });
        ui.backend.trouble(&[ProblemKind::InputDevice]);
        for language in ["en", "es"] {
            ui.look(language, 1., size(px(1180.), px(780.)));
            let words = ui.cx.read(|cx| {
                let state = ui.state.read(cx);
                super::notices::words(Notice::DeviceLost, state, cx).to_lowercase()
            });
            let others = [
                "other app",
                "another program",
                "otras apps",
                "otro programa",
            ];
            let blamed = others.iter().any(|other| words.contains(other));
            assert_eq!(blamed, failure == InUse, "{words}");
            let gone = words.contains("not connected") || words.contains("no está conectada");
            assert_eq!(gone, failure == NotConnected, "{words}");
            if language == "en" {
                assert_eq!(ui.headline().text, title);
            }
        }
        // The band has the button to the list of inputs.
        ui.tap("notice-DeviceLost");
        let sheet = ui.state.read_with(&ui.cx, |state, _| state.sheet);
        assert_eq!(sheet, Some(Sheet::Settings(Tab::Input)));
        ui.sheet(None);
    }
}

/// The controller stops the capture but goes on naming the device that was taken away.
#[gpui::test]
fn an_input_that_is_taken_away_is_asked_for(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    configure(&ui.backend, json!({ "input": { "device": null } }));
    assert_eq!(ui.notices(), [Notice::NoInput]);
    let headline = ui.headline();
    assert!(headline.wrong);
    assert_eq!(headline.text, "No input is set. Nothing is heard.");
    assert_eq!(headline.tint, super::theme::WARNING);
    // Without the wish to hear something it is only the next step.
    ui.backend.trouble(&[]);
    assert_eq!(ui.notices(), [Notice::ChooseInput]);
    ui.tap("capture");
    let sheet = ui.state.read_with(&ui.cx, |state, _| state.sheet);
    assert_eq!(sheet, Some(Sheet::Settings(Tab::Input)));
    ui.sheet(None);
    configure(&ui.backend, json!({ "input": { "device": "demo:x32" } }));
    assert_eq!(ui.notices(), []);
}

/// An audio file from the command line is an input without a configured device.
#[gpui::test]
fn an_audio_file_counts_as_an_input(cx: &mut TestAppContext) {
    let mut ui = open(Scene::FirstRun, cx);
    ui.backend
        .capture(|capture| capture.device = Some("show.wav".into()));
    let notices = ui.notices();
    assert!(!notices.contains(&Notice::ChooseInput), "{notices:?}");
    assert!(notices.contains(&Notice::ChooseChannels), "{notices:?}");
}

#[gpui::test]
fn a_running_input_without_a_channel_does_not_look_well(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    let switch = |ui: &Ui, on: bool| {
        let mut channels = json!(ui.backend.config().channels);
        for channel in channels.as_array_mut().unwrap() {
            channel["enabled"] = json!(on);
        }
        configure(&ui.backend, json!({ "channels": channels }));
    };
    let bar = |ui: &Ui| {
        ui.cx.read(|cx| {
            let (tint, _, label) =
                super::notices::capture_state(ui.state.read(cx), super::i18n::t(cx));
            (tint, label)
        })
    };
    switch(&ui, false);
    assert_eq!(ui.notices(), [Notice::NoChannelOn]);
    assert_eq!(bar(&ui), (super::theme::WARNING, "No channel on"));
    let headline = ui.headline();
    assert!(headline.wrong);
    assert_eq!(headline.text, "No channel is on. Nothing is transcribed.");
    ui.tap("notice-NoChannelOn");
    let sheet = ui.state.read_with(&ui.cx, |state, _| state.sheet);
    assert_eq!(sheet, Some(Sheet::Settings(Tab::Input)));
    ui.sheet(None);
    switch(&ui, true);
    assert_eq!(ui.notices(), []);
    assert_eq!(bar(&ui), (super::theme::ACCENT, "Listening"));

    // While nothing listens it is only a step of the setup.
    ui.backend
        .capture(|capture| capture.state = CaptureState::Stopped);
    switch(&ui, false);
    assert_eq!(ui.notices(), [Notice::ChooseChannels]);
}

/// Restoring would put the built-in settings over the file of the user.
#[gpui::test]
fn built_in_settings_are_never_offered_as_something_to_restore(cx: &mut TestAppContext) {
    let mut ui = open(Scene::OnlyDefaults, cx);
    for language in ["en", "es"] {
        ui.look(language, 1., size(px(1180.), px(780.)));
        assert!(ui.notices().contains(&Notice::ConfigInvalid));
        assert!(ui.shows("notice-ConfigInvalid"), "the folder with the file");
        assert!(!ui.shows("other-ConfigInvalid"));
        let words = ui.cx.read(|cx| {
            super::notices::words(Notice::ConfigInvalid, ui.state.read(cx), cx).to_lowercase()
        });
        assert!(words.contains("12"), "{words}");
        assert!(
            !words.contains("restor") && !words.contains("restaur"),
            "{words}"
        );
    }
    // Also not by another way.
    for _ in 0..2 {
        ui.state
            .update(&mut ui.cx, |state, cx| state.restore_config(cx));
        ui.wait(Duration::from_millis(500));
    }
    assert!(ui.notices().contains(&Notice::ConfigInvalid));

    // An error that comes later leaves the last valid settings, which can be restored.
    let issues = ui.state.read_with(&ui.cx, |state, _| state.issues.clone());
    ui.backend.publish(AppEvent::ConfigInvalid(issues));
    ui.backend.publish(AppEvent::ConfigFileState {
        unused: Vec::new(),
        only_defaults: false,
    });
    assert!(ui.shows("other-ConfigInvalid"));
}

#[gpui::test]
fn what_the_file_has_above_a_limit_is_named_without_alarm(cx: &mut TestAppContext) {
    let mut ui = open(Scene::ConfigUnused, cx);
    assert_eq!(ui.notices(), [Notice::ConfigUnused]);
    let words = |ui: &Ui| {
        ui.cx
            .read(|cx| super::notices::words(Notice::ConfigUnused, ui.state.read(cx), cx))
    };
    let told = words(&ui);
    assert!(
        told.contains("Line 31: alerts.keywords[2].aliases"),
        "{told}"
    );
    assert!(told.contains("plei bac"), "{told}");
    let headline = ui.headline();
    assert_eq!(
        (headline.text.as_ref(), headline.wrong),
        ("Listening", false)
    );
    // It can go off the screen, and comes back when something else is left out.
    ui.tap("other-ConfigUnused");
    assert_eq!(ui.notices(), []);
    let other = ConfigIssue::new("alerts.keywords[4]", "not used: too long");
    ui.backend.publish(AppEvent::ConfigFileState {
        unused: vec![other],
        only_defaults: false,
    });
    assert_eq!(ui.notices(), [Notice::ConfigUnused]);
    assert!(words(&ui).contains("alerts.keywords[4]"));
    ui.backend.publish(AppEvent::ConfigFileState {
        unused: Vec::new(),
        only_defaults: false,
    });
    assert_eq!(ui.notices(), []);
}

/// Agents know the address with the old port and only fail, so the user must hear about it here.
#[gpui::test]
fn a_new_port_says_that_agents_must_be_set_up_again(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    // While agents are off nobody has the old address.
    for enabled in [false, true] {
        let mcp = json!({ "enabled": enabled, "port": 47001 });
        configure(&ui.backend, json!({ "mcp": mcp }));
        ui.cx.run_until_parked();
        assert_eq!(ui.toasts(), []);
    }
    configure(&ui.backend, json!({ "mcp": { "port": 47002 } }));
    ui.cx.run_until_parked();
    let toasts = ui.toasts();
    assert_eq!(toasts.len(), 1);
    assert!(!toasts[0].error);
    assert_eq!(toasts[0].title, "Agents now connect on port 47002");
    assert!(toasts[0].detail.clone().unwrap().contains("Set up again"));
    // There is something to read and to do.
    ui.wait(Duration::from_secs(8));
    assert_eq!(ui.toasts().len(), 1);
    ui.wait(Duration::from_secs(3));
    // Another setting is not a new port.
    configure(&ui.backend, json!({ "mcp": { "access": "read_only" } }));
    ui.cx.run_until_parked();
    assert_eq!(ui.toasts(), []);
}

/// A session goes on after its log was damaged, and then its ids jump.
#[gpui::test]
fn the_history_has_all_messages_also_when_the_ids_jump(cx: &mut TestAppContext) {
    let backend = Arc::new(DemoBackend::still(Scene::Live));
    backend.jump_ids(3);
    let app: Arc<dyn AppBackend> = backend;
    let state = cx.update(|cx| {
        gpui_component::init(cx);
        let paths = AppPaths::under(Path::new("/demo"));
        cx.new(|cx| AppState::new(app, Arc::new(DemoPlatform), paths, cx))
    });
    cx.run_until_parked();
    state.read_with(cx, |state, cx| {
        let count = state.session.as_ref().unwrap().message_count;
        assert_eq!(state.log.read(cx).len() as u64, count);
    });
}

#[gpui::test]
fn a_broken_file_is_replaced_only_after_two_taps(cx: &mut TestAppContext) {
    let mut ui = open(Scene::ConfigError, cx);
    let issues = |ui: &Ui| ui.state.read_with(&ui.cx, |state, _| state.issues.len());
    let toasts = |ui: &Ui| ui.state.read_with(&ui.cx, |state, _| state.toasts.clone());
    // Muting works, and says that the file does not know it.
    ui.tap("mute");
    assert!(ui.backend.config().alerts.muted);
    let detail = toasts(&ui).last().unwrap().detail.clone().unwrap();
    assert!(detail.contains("config.toml"), "{detail}");

    let before = issues(&ui);
    assert!(before > 0);
    ui.tap("other-ConfigInvalid");
    assert_eq!(issues(&ui), before);
    ui.wait(Duration::from_millis(500));
    ui.tap("other-ConfigInvalid");
    assert_eq!(issues(&ui), 0);
    assert!(!ui.shows("other-ConfigInvalid"));
    let detail = toasts(&ui).last().unwrap().detail.clone().unwrap();
    assert!(detail.contains(".toml"), "the copy has a name: {detail}");
}

#[gpui::test]
fn a_lost_input_has_one_band_that_tells_the_reason(cx: &mut TestAppContext) {
    use opencomm_core::status::DeviceFailure::*;
    let ui = open(Scene::DeviceLost, cx);
    let mut titles = Vec::new();
    for failure in [NotConnected, CannotOpen, NoAudio] {
        ui.backend
            .capture(|capture| capture.failure = Some(failure));
        ui.backend.trouble(&[ProblemKind::InputDevice]);
        ui.cx.run_until_parked();
        let notices = ui.state.read_with(&ui.cx, |state, _| state.notices());
        assert_eq!(notices, [Notice::DeviceLost]);
        let title = ui
            .cx
            .read(|cx| super::notices::headline(ui.state.read(cx), false, cx).text);
        assert_eq!(
            title.contains("not connected"),
            failure == NotConnected,
            "{title}"
        );
        titles.push(title);
    }
    titles.dedup();
    assert_eq!(titles.len(), 3);

    // What is not chosen yet has its own notice already.
    let ui = open(Scene::FirstRun, cx);
    ui.backend.trouble(&[ProblemKind::NoInputDevice]);
    ui.cx.run_until_parked();
    let notices = ui.state.read_with(&ui.cx, |state, _| state.notices());
    assert_eq!(notices[0], Notice::NoInput);
    assert!(
        notices.iter().all(|n| !matches!(n, Notice::Problem(_))),
        "{notices:?}"
    );
    configure(&ui.backend, json!({ "input": { "device": "demo:x32" } }));
    ui.backend
        .capture(|capture| capture.state = CaptureState::Running);
    ui.backend.trouble(&[ProblemKind::NoChannels]);
    ui.cx.run_until_parked();
    let notices = ui.state.read_with(&ui.cx, |state, _| state.notices());
    assert_eq!(notices[0], Notice::NoChannelOn);
    assert!(
        notices.iter().all(|n| !matches!(n, Notice::Problem(_))),
        "{notices:?}"
    );
}

/// Some devices take several seconds. That is no reason to look urgent.
#[gpui::test]
fn a_slow_start_of_the_input_looks_calm(cx: &mut TestAppContext) {
    let ui = open(Scene::Live, cx);
    let look = |ui: &Ui| {
        ui.cx.read(|cx| {
            let state = ui.state.read(cx);
            let (tint, _, label) = super::notices::capture_state(state, super::i18n::t(cx));
            (tint, label, state.notices().len())
        })
    };
    ui.backend.capture(|capture| {
        capture.state = CaptureState::Starting;
        capture.slow = true;
    });
    ui.cx.run_until_parked();
    let (tint, label, notices) = look(&ui);
    assert_ne!(tint, super::theme::WARNING);
    assert_ne!(tint, super::theme::DANGER);
    assert_eq!((label, notices), ("Still opening", 0));
    // How long it takes is not known, so no number may stand there.
    for language in [super::i18n::Lang::En, super::i18n::Lang::Es] {
        let hint = language.strings().slow_help;
        assert!(!hint.contains(|c: char| c.is_ascii_digit()), "{hint}");
    }
}

#[gpui::test]
fn the_new_switches_change_the_configuration(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.cx.simulate_resize(size(px(1180.), px(2600.)));
    let checked = ui.backend.config().transcription.double_check;
    ui.sheet(Some(Sheet::Settings(Tab::Transcription)));
    ui.tap("double-check");
    assert_eq!(ui.backend.config().transcription.double_check, !checked);
    ui.sheet(Some(Sheet::Settings(Tab::Alerts)));
    ui.tap("aliases-0");
    ui.tap("exact-0");
    assert!(ui.backend.config().alerts.keywords[0].exact);
    ui.tap("exact-0");
    assert!(!ui.backend.config().alerts.keywords[0].exact);
}

/// A refused word stays in its field and says why, and never disappears without a word.
#[gpui::test]
fn a_word_that_cannot_be_a_keyword_is_refused_with_the_reason(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.cx.simulate_resize(size(px(1180.), px(2600.)));
    let toasts = |ui: &Ui| ui.state.read_with(&ui.cx, |state, _| state.toasts.clone());
    let before = ui.backend.config().alerts.keywords.clone();
    ui.sheet(Some(Sheet::Settings(Tab::Alerts)));
    type_into(&mut ui, "keyword-field", "...");
    ui.tap("keyword-add");
    assert!(toasts(&ui).last().unwrap().error);
    type_into(&mut ui, "keyword-field", "wedge");
    ui.tap("keyword-add");
    let words = ui.backend.config().alerts.keywords.clone();
    assert_eq!(
        words.last().unwrap().word,
        "...wedge",
        "the text stayed in the field"
    );

    ui.wait(Duration::from_secs(20));
    type_into(&mut ui, "keyword-field", &"x".repeat(61));
    ui.cx.simulate_click(OUTSIDE, Modifiers::default());
    ui.cx.run_until_parked();
    assert!(toasts(&ui).last().unwrap().error);
    assert_eq!(ui.backend.config().alerts.keywords.len(), before.len() + 1);
}

#[gpui::test]
fn long_channel_names_come_with_their_number(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Crowded, cx);
    ui.cx.simulate_resize(size(px(1024.), px(768.)));
    ui.cx.run_until_parked();
    assert!(ui.cx.debug_bounds("row-channel-1").is_some());
    let mut short = open(Scene::Live, cx);
    short.cx.run_until_parked();
    assert!(short.cx.debug_bounds("row-channel-1").is_none());
}

/// The demo, but another request reads the session file at first. It notes how the history is read.
struct BusyBackend {
    demo: DemoBackend,
    busy: AtomicUsize,
    asked: Mutex<Vec<&'static str>>,
}

impl AppBackend for BusyBackend {
    fn request(&self, request: Request) -> PendingReply {
        let name = match &request {
            Request::GetTranscript(query) => {
                assert_eq!((query.since_id, query.since_ms), (None, None));
                "newest"
            }
            Request::GetSessionMessages(_) => "session",
            _ => return self.demo.request(request),
        };
        self.asked.lock().unwrap().push(name);
        let left = self.busy.load(Ordering::Relaxed);
        if name == "session" && left > 0 {
            self.busy.store(left - 1, Ordering::Relaxed);
            let error = ApiError::new(ErrorCode::Busy, "the session file is being read");
            return PendingReply::ready(Err(error));
        }
        self.demo.request(request)
    }

    fn subscribe(&self) -> async_channel::Receiver<AppEvent> {
        self.demo.subscribe()
    }

    fn meters(&self) -> Arc<opencomm_core::levels::Meters> {
        self.demo.meters()
    }

    fn config(&self) -> Arc<opencomm_core::config::Config> {
        self.demo.config()
    }
}

/// A session of a whole day is read once, not in pages that each read the file again, and the newest
/// messages are on the screen before that.
#[gpui::test]
fn a_long_session_shows_its_newest_messages_first_and_is_read_once(cx: &mut TestAppContext) {
    let demo = DemoBackend::still(Scene::Live);
    for number in 0..3_000 {
        demo.say(1, &format!("Mensaje {number}"));
    }
    let backend = Arc::new(BusyBackend {
        demo,
        busy: AtomicUsize::new(2),
        asked: Mutex::default(),
    });
    let app: Arc<dyn AppBackend> = backend.clone();
    let state = cx.update(|cx| {
        gpui_component::init(cx);
        let paths = AppPaths::under(Path::new("/demo"));
        cx.new(|cx| AppState::new(app, Arc::new(DemoPlatform), paths, cx))
    });
    cx.run_until_parked();
    let log = |cx: &TestAppContext| {
        state.read_with(cx, |state, cx| {
            let log = state.log.read(cx);
            (log.len(), log.last_id())
        })
    };
    let count = state.read_with(cx, |state, _| {
        state.session.as_ref().unwrap().message_count as usize
    });
    assert_eq!(log(cx), (500, count as u64), "the newest are there");

    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
    assert_eq!(log(cx), (count, count as u64));
    let asked = || std::mem::take(&mut *backend.asked.lock().unwrap());
    assert_eq!(asked(), ["newest", "session", "session", "session"]);
    assert_eq!(state.read_with(cx, |state, _| state.toasts.clone()), []);

    // Lost events: the same again.
    backend.demo.publish(AppEvent::Lagged { missed: 9 });
    cx.run_until_parked();
    assert_eq!(asked(), ["newest", "session"]);
    assert_eq!(log(cx).0, count);
}

/// Whoever reads older messages while the rest of the session arrives stays there.
#[gpui::test]
fn the_history_does_not_move_the_reader(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    ui.fill_log(500);
    let scroller = ui.chat.read_with(&ui.cx, |chat, _| chat.scroller.clone());
    scroller.update(&mut ui.cx, |s, cx| s.scroll_to_item(300, cx));
    ui.cx.run_until_parked();
    let log = ui.state.read_with(&ui.cx, |state, _| state.log.clone());
    let read = |ui: &Ui| {
        let top = ui.top_row();
        log.read_with(&ui.cx, |log, _| match log.row(top) {
            Some(super::log::Row::Message(message)) => message.id,
            row => panic!("{row:?}"),
        })
    };
    let before = read(&ui);
    let older = (100..900).map(|id| message(id, Some(1), "Copy")).collect();
    log.update(&mut ui.cx, |log, cx| {
        log.edit(cx, |log| log.load(older));
    });
    ui.cx.run_until_parked();
    assert!(ui.scrolled_up());
    assert_eq!(read(&ui), before);
}

/// The list may not say "not connected" about an input that is there twice, and has to show which of
/// the two is which.
#[gpui::test]
fn two_inputs_with_one_name_can_be_told_apart(cx: &mut TestAppContext) {
    let mut ui = open(Scene::SameName, cx);
    assert_eq!(ui.notices(), [Notice::DeviceLost]);
    ui.tap("notice-DeviceLost");
    let texts = ui.cx.read(|cx| {
        let state = ui.state.read(cx);
        super::settings::missing_input(state, super::i18n::t(cx))
    });
    let (name, why) = texts.unwrap();
    assert_eq!(name, "Dante Virtual Soundcard");
    assert_eq!(why, "Several inputs have this name. Choose one.");
    ui.tap("device-0");
    ui.wait(Duration::from_millis(500));
    ui.tap("device-0");
    assert_eq!(
        ui.backend.config().input.device.as_deref(),
        Some("demo:dvs-1")
    );
    assert_eq!(ui.notices(), []);
    configure(
        &ui.backend,
        json!({ "input": { "device": "demo:gone", "device_name": "Rio" } }),
    );
    ui.cx.run_until_parked();
    let texts = ui.cx.read(|cx| {
        let state = ui.state.read(cx);
        super::settings::missing_input(state, super::i18n::t(cx))
    });
    assert_eq!(texts.unwrap().1, "Not connected");
}

/// Two inputs had the name, the saved one is gone and the other one is there: the name must not pass
/// for the input that was chosen.
#[gpui::test]
fn the_other_input_with_the_name_is_offered_and_not_chosen(cx: &mut TestAppContext) {
    let mut ui = open(Scene::DeviceLost, cx);
    ui.backend
        .capture(|capture| capture.failure = Some(DeviceFailure::NotConnected));
    let words = |ui: &mut Ui| {
        ui.cx.run_until_parked();
        ui.cx
            .read(|cx| super::notices::words(Notice::DeviceLost, ui.state.read(cx), cx))
    };
    let alone = words(&mut ui);
    assert!(alone.contains("The app finds it by itself."), "{alone}");
    let missing = |ui: &Ui| {
        ui.cx.read(|cx| {
            super::settings::missing_input(ui.state.read(cx), super::i18n::t(cx)).map(|m| m.1)
        })
    };
    // As the app writes it: the id of the one that is gone, and the mark.
    let saved = |ui: &mut Ui, shared: bool| {
        ui.state.update(&mut ui.cx, |state, cx| {
            let config = Arc::make_mut(&mut state.config);
            config.input.device = Some("demo:gone".into());
            config.input.device_name = Some("Dante Virtual Soundcard".into());
            config.input.device_name_shared = shared;
            cx.notify();
        });
        ui.cx.run_until_parked();
    };
    // Without the mark the name still finds it: the same interface on another port.
    saved(&mut ui, false);
    assert_eq!(missing(&ui), None);
    saved(&mut ui, true);
    assert_eq!(missing(&ui), Some("Not connected"));
    let twin = words(&mut ui);
    assert!(twin.contains("Two inputs have this name."), "{twin}");
    assert!(!twin.contains("finds it by itself"), "{twin}");
    assert_eq!(
        ui.headline().text,
        "Dante Virtual Soundcard is not connected"
    );
    // The way to the list, where the one that is left can be tapped, which nothing chosen can.
    ui.tap("notice-DeviceLost");
    // A long id wraps, and the text keeps its space to the border.
    ui.state.update(&mut ui.cx, |state, cx| {
        Arc::make_mut(&mut state.config).input.device = Some("demo:gone".repeat(20));
        cx.notify();
    });
    ui.targets();
    let [row, text] =
        ["missing-input", "missing-input-text"].map(|name| ui.cx.debug_bounds(name).unwrap());
    assert!(text.size.height > px(64.), "it does not wrap: {text:?}");
    assert!(text.top() - row.top() >= px(8.), "{text:?} in {row:?}");
    assert!(
        row.bottom() - text.bottom() >= px(8.),
        "{text:?} in {row:?}"
    );
    // Nothing is heard, so one tap is enough.
    ui.tap("device-0");
    let input = ui.backend.config().input.clone();
    assert_eq!(input.device.as_deref(), Some("demo:dvs"));
    // As the app keeps it: the mark stays with the new choice. The chosen one is there, so nothing is
    // missing, and the first one is not taken for it when only that one is back.
    let chosen = |ui: &mut Ui, id: &str| {
        ui.state.update(&mut ui.cx, |state, _| {
            let input = &mut Arc::make_mut(&mut state.config).input;
            (input.device, input.device_name_shared) = (Some(id.into()), true);
        });
    };
    chosen(&mut ui, "demo:dvs");
    assert_eq!(missing(&ui), None);
    chosen(&mut ui, "demo:dvs-unplugged");
    assert_eq!(missing(&ui), Some("Not connected"));
    // The name alone does not say which one, also while only one is there.
    chosen(&mut ui, "Dante Virtual Soundcard");
    assert_eq!(
        missing(&ui),
        Some("Several inputs have this name. Choose one.")
    );
}

/// The state of the capture is never cut in the floating window, also without a mark beside it.
#[gpui::test]
fn every_state_is_whole_in_the_smallest_floating_window(cx: &mut TestAppContext) {
    let (backend, state) = start(Scene::Live, cx);
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Overlay::new(state.clone(), cx));
        Root::new(view, window, cx)
    });
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let states = [
        (CaptureState::Stopped, false, 0),
        (CaptureState::Starting, false, 0),
        (CaptureState::Starting, true, 0),
        (CaptureState::Running, false, 0),
        (CaptureState::Running, false, 6_000),
        (CaptureState::Running, false, 59_000),
    ];
    for (language, scale) in [("en", 1.0), ("es", 1.0), ("en", 1.6), ("es", 1.6)] {
        configure(
            &backend,
            json!({ "ui": { "language": language, "font_scale": scale } }),
        );
        for (capture_state, slow, oldest_wait_ms) in states {
            backend.capture(|capture| {
                capture.state = capture_state;
                capture.slow = slow;
            });
            backend.publish(AppEvent::QueueChanged(QueueStatus {
                depth: 1,
                oldest_wait_ms,
                dropped: 0,
            }));
            for extent in [size(px(380.), px(180.)), size(px(520.), px(260.))] {
                cx.simulate_resize(extent);
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                let small = extent.width < px(400.);
                let (headline, text_size) = cx.read(|cx| {
                    (
                        super::notices::headline(state.read(cx), small, cx),
                        overlay::state_size(extent.width, cx),
                    )
                });
                assert_eq!((headline.wrong, headline.mark), (false, None));
                let text = headline.text;
                let place = format!("{text:?} {extent:?} {scale}");
                let shown = cx.debug_bounds("overlay-state").unwrap().size;
                // Bold letters are up to 0.66 of their size wide on average.
                let width = |text: &str| text_size * (text.chars().count() as f32 * 0.66);
                let word = text.split(' ').map(width).fold(px(0.), Pixels::max);
                assert!(word <= shown.width, "{place}: {word:?} in {shown:?}");
                let lines = (shown.height / (text_size * 1.2)).round();
                assert!(lines <= 2., "{place}: {shown:?}");
                // The letters of the test are narrower, and the text breaks by their width.
                let em = cx.update(|window, _| {
                    let run = window.text_style().to_run(1);
                    let line = window.text_system();
                    line.shape_line("m".into(), text_size, &[run], None).width
                });
                let one_line = em * text.chars().count() as f32 <= shown.width;
                assert_eq!(lines > 1., !one_line, "{place}: {shown:?}");
            }
        }
    }
}

/// No word of a notice that takes the place of the state breaks in the floating window.
#[gpui::test]
fn no_word_breaks_in_the_smallest_floating_window(cx: &mut TestAppContext) {
    for scene in [
        Scene::Downloading,
        Scene::NoModel,
        Scene::ModelFailed,
        Scene::MicDenied,
        Scene::DeviceLost,
        Scene::InUse,
        Scene::CannotOpen,
        Scene::SameName,
        Scene::NoInput,
        Scene::NoChannel,
    ] {
        let (backend, state) = start(scene, cx);
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| Overlay::new(state.clone(), cx));
            Root::new(view, window, cx)
        });
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(size(px(380.), px(180.)));
        for language in ["en", "es"] {
            configure(
                &backend,
                json!({ "ui": { "language": language, "font_scale": 1.6 } }),
            );
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let (headline, text_size) = cx.read(|cx| {
                let headline = super::notices::headline(state.read(cx), true, cx);
                (headline, super::theme::text(15., cx))
            });
            if !headline.wrong {
                continue;
            }
            let shown = cx.debug_bounds("overlay-notice").unwrap().size;
            for word in headline.text.split(' ') {
                // Bold letters are up to 0.66 of their size wide on average.
                let width = text_size * (word.chars().count() as f32 * 0.66);
                assert!(width <= shown.width, "{word:?}: {width:?} in {shown:?}");
            }
        }
    }
}

/// Green means that all is well. Without a model no text comes.
#[gpui::test]
fn a_missing_model_does_not_look_like_listening(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Downloading, cx);
    for state in [ModelState::Downloading, ModelState::NotDownloaded] {
        ui.state.update(&mut ui.cx, |app, _| {
            app.model.as_mut().unwrap().state = state;
        });
        let headline = ui.headline();
        assert!(headline.wrong, "{}", headline.text);
        assert_eq!(headline.tint, super::theme::WARNING, "{}", headline.text);
    }
    // An older one still works, so all is well.
    ui.state.update(&mut ui.cx, |app, _| {
        app.model.as_mut().unwrap().loaded_id = Some("cohere-nano".into());
    });
    assert_eq!(ui.headline().tint, super::theme::ACCENT);
    ui.state.update(&mut ui.cx, |app, _| {
        let model = app.model.as_mut().unwrap();
        (model.loaded_id, model.state) = (None, ModelState::Failed);
    });
    assert_eq!(ui.headline().tint, super::theme::DANGER);
}

#[gpui::test]
fn the_empty_log_says_listening_only_while_it_listens(cx: &mut TestAppContext) {
    let ui = open(Scene::Live, cx);
    let hint = |state: CaptureState, slow: bool| {
        ui.backend.capture(|capture| {
            capture.state = state;
            capture.slow = slow;
        });
        ui.cx.run_until_parked();
        let drawn = ui.chat.read_with(&ui.cx, |chat, _| chat.renders);
        let text = ui
            .cx
            .read(|cx| super::chat::empty_hint(ui.state.read(cx), super::i18n::t(cx)));
        (text, drawn)
    };
    let mut drawn = hint(CaptureState::Running, false).1;
    let expected = [
        (
            CaptureState::Stopped,
            false,
            "Ready. Press Start to listen.",
        ),
        (CaptureState::Starting, false, "Opening the input"),
        (CaptureState::Starting, true, "Still opening"),
        (CaptureState::Reconnecting, false, "Reconnecting"),
        (
            CaptureState::Running,
            false,
            "Listening. Messages will appear here.",
        ),
    ];
    for (state, slow, text) in expected {
        let (said, now) = hint(state, slow);
        assert_eq!(said, text);
        // The right words are of no use while the window still shows the old ones.
        assert!(now > drawn, "the log was not drawn again for {text:?}");
        drawn = now;
    }
}

/// "." is the whole document. It is no place that anybody can look for.
#[gpui::test]
fn a_syntax_error_has_its_line_and_no_path(cx: &mut TestAppContext) {
    let mut ui = open(Scene::ConfigError, cx);
    let told = |ui: &mut Ui, path: &str, line: Option<u32>| {
        let mut issue = ConfigIssue::new(path, "TOML syntax: expected a value");
        issue.line = line;
        ui.backend.publish(AppEvent::ConfigInvalid(vec![issue]));
        ui.cx.run_until_parked();
        ui.cx
            .read(|cx| super::notices::words(Notice::ConfigInvalid, ui.state.read(cx), cx))
    };
    let syntax = told(&mut ui, ".", Some(18));
    assert!(syntax.contains(" Line 18. The last valid"), "{syntax}");
    assert!(
        syntax.ends_with("TOML syntax: expected a value"),
        "{syntax}"
    );
    let whole = told(&mut ui, ".", None);
    assert!(!whole.contains("Setting"), "{whole}");
    assert!(!whole.contains("  "), "{whole}");
    let value = told(&mut ui, "ui.font_scale", Some(18));
    assert!(value.contains(" Line 18: ui.font_scale. "), "{value}");
    let no_line = told(&mut ui, "ui.font_scale", None);
    assert!(no_line.contains(" Setting ui.font_scale. "), "{no_line}");
}

/// The status can tell about a new session before the event does, or the event is lost.
#[gpui::test]
fn a_session_known_from_the_status_leaves_no_old_messages(cx: &mut TestAppContext) {
    let mut ui = open(Scene::Live, cx);
    let log = ui.state.read_with(&ui.cx, |state, _| state.log.clone());
    let stored = log.read_with(&ui.cx, |log, _| log.len());
    assert!(stored > 1);
    // As if the window had shown another session until now.
    ui.state.update(&mut ui.cx, |state, _| {
        state.session.as_mut().unwrap().id = String::from("20200101-000000").try_into().unwrap();
    });
    log.update(&mut ui.cx, |log, cx| {
        log.edit(cx, |log| log.load(vec![message(50_000, Some(1), "Old")]));
    });
    ui.wait(Duration::from_secs(3));
    log.read_with(&ui.cx, |log, _| {
        assert!(log.message(50_000).is_none());
        assert_eq!(log.len(), stored);
    });
}
