//! The interface. It knows the app only through [`AppBackend`]; [`run`] is the way in.

mod channel;
mod chat;
mod i18n;
mod kit;
mod log;
mod main_view;
mod notices;
mod overlay;
mod pan;
mod settings;
mod state;
mod strip;
#[cfg(test)]
mod tests;
mod theme;

use self::{
    i18n::t,
    main_view::MainView,
    state::{AppState, Sheet, Tab, UiEvent},
};
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Entity, Global, KeyBinding, Menu,
    MenuItem, QuitMode, TitlebarOptions, WeakEntity, WindowBounds, WindowOptions, actions, px,
    size,
};
use gpui_component::Root;
use opencomm_core::{
    APP_NAME, BUNDLE_ID,
    backend::AppBackend,
    paths::AppPaths,
    traits::{AppWindow, Platform},
};
use std::{path::Path, sync::Arc};

actions!(
    opencomm,
    [
        ToggleCapture,
        ToggleMuted,
        ToggleOverlay,
        OpenSettings,
        ShowMainWindow,
        CloseSheet,
        JumpToLatest,
        BiggerText,
        SmallerText,
        Quit,
    ]
);

#[cfg(target_os = "macos")]
macro_rules! cmd {
    ($key:literal) => {
        concat!("cmd-", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! cmd {
    ($key:literal) => {
        concat!("ctrl-", $key)
    };
}

/// The windows outlive no state, and the state outlives every window: closing the main window must
/// not stop a show.
struct Windows {
    state: Entity<AppState>,
    main: Option<AnyWindowHandle>,
    /// Inside the main window, with fields that can hold a text that is not saved.
    view: Option<WeakEntity<MainView>>,
    overlay: Option<AnyWindowHandle>,
    /// A window opens asynchronously; meanwhile no second one may start to open.
    opening_main: bool,
    opening_overlay: bool,
}

impl Global for Windows {}

/// Opens the window and runs until the user quits. Call it on the main thread.
///
/// `on_quit` stops the rest of the app. It runs on the main thread, before the windows disappear,
/// because on macOS the process ends inside this function. GPUI waits only 200 ms for a future, but
/// without a limit for this function.
pub fn run(
    backend: Arc<dyn AppBackend>,
    platform: Arc<dyn Platform>,
    paths: AppPaths,
    on_quit: impl FnOnce() + 'static,
) {
    let app = gpui_platform::application()
        .with_assets(gpui_kit_assets::AllAssets)
        // Without a Dock, a closed window would leave nothing to click.
        .with_quit_mode(if cfg!(target_os = "macos") {
            QuitMode::Explicit
        } else {
            QuitMode::LastWindowClosed
        });
    app.on_reopen(show_main_window);
    app.run(move |cx| {
        gpui_component::init(cx);
        cx.set_app_identity(BUNDLE_ID, APP_NAME);
        start(backend, platform, paths, cx);
        let mut on_quit = Some(on_quit);
        cx.on_app_quit(move |cx| {
            // A menu or Cmd-Q ends the app without closing the window first.
            settle(cx);
            if let Some(on_quit) = on_quit.take() {
                on_quit();
            }
            std::future::ready(())
        })
        .detach();
        // macOS activates a bundle that the user opens. One that starts at login or in the background
        // must not take the keyboard from the app in front.
        if !is_bundled() {
            cx.activate(true);
        }
    });
}

/// Sends what is typed and not saved to the backend, which takes requests in order.
fn settle(cx: &mut App) {
    let windows = cx.try_global::<Windows>();
    if let Some(view) = windows.and_then(|windows| windows.view.clone()) {
        // It fails when the window was closed, which saved the texts.
        let _ = view.update(cx, |view, cx| view.settle(cx));
    }
}

fn is_bundled() -> bool {
    #[cfg(target_os = "macos")]
    return opencomm_platform::is_bundled();
    #[cfg(not(target_os = "macos"))]
    false
}

/// Title and text for an app that cannot start, in the language of the system: the configuration may
/// be out of reach.
pub fn start_failure(folder: &Path, error: &str) -> (String, String) {
    let s = i18n::Lang::resolve(opencomm_core::config::UiLanguage::Auto).strings();
    let mut text = String::new();
    if let Some(cause) = i18n::cause(error, i18n::Work::Other, s) {
        text = format!("{cause}\n\n");
    }
    text += &i18n::fill(s.start_failed_body, &[&folder.display().to_string(), error]);
    (s.start_failed_title.into(), text)
}

fn start(backend: Arc<dyn AppBackend>, platform: Arc<dyn Platform>, paths: AppPaths, cx: &mut App) {
    let state = cx.new(|cx| AppState::new(backend, platform, paths, cx));
    cx.subscribe(&state, |_, event, cx| match event {
        UiEvent::ShowWindow => show_main_window(cx),
        UiEvent::ConfigChanged => {
            install_menus(cx);
            follow_config(cx);
        }
        UiEvent::Alert(_) => {}
    })
    .detach();
    cx.set_global(Windows {
        state,
        main: None,
        view: None,
        overlay: None,
        opening_main: false,
        opening_overlay: false,
    });
    install_actions(cx);
    install_menus(cx);
    show_main_window(cx);
    follow_config(cx);
}

fn with_state(
    act: impl Fn(&mut AppState, &mut gpui::Context<AppState>) + 'static,
) -> impl Fn(&mut App) {
    move |cx| {
        let state = cx.global::<Windows>().state.clone();
        state.update(cx, |state, cx| act(state, cx));
    }
}

/// Global, so the keys work whatever has the focus, and also in the overlay.
fn install_actions(cx: &mut App) {
    let capture = with_state(AppState::toggle_capture);
    cx.on_action(move |_: &ToggleCapture, cx| capture(cx));
    let muted = with_state(AppState::toggle_muted);
    cx.on_action(move |_: &ToggleMuted, cx| muted(cx));
    let overlay = with_state(AppState::toggle_overlay);
    cx.on_action(move |_: &ToggleOverlay, cx| overlay(cx));
    let bigger = with_state(|state, cx| state.change_text_size(1., cx));
    cx.on_action(move |_: &BiggerText, cx| bigger(cx));
    let smaller = with_state(|state, cx| state.change_text_size(-1., cx));
    cx.on_action(move |_: &SmallerText, cx| smaller(cx));
    let settings = with_state(|state, cx| state.open(Sheet::Settings(Tab::Input), cx));
    cx.on_action(move |_: &OpenSettings, cx| {
        show_main_window(cx);
        settings(cx);
    });
    cx.on_action(|_: &ShowMainWindow, cx| show_main_window(cx));
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.bind_keys([
        KeyBinding::new(cmd!("r"), ToggleCapture, None),
        KeyBinding::new(cmd!("shift-m"), ToggleMuted, None),
        KeyBinding::new(cmd!("shift-o"), ToggleOverlay, None),
        KeyBinding::new(cmd!(","), OpenSettings, None),
        KeyBinding::new(cmd!("="), BiggerText, None),
        KeyBinding::new(cmd!("+"), BiggerText, None),
        KeyBinding::new(cmd!("-"), SmallerText, None),
        KeyBinding::new(cmd!("q"), Quit, None),
        KeyBinding::new("escape", CloseSheet, Some("Main")),
        KeyBinding::new("end", JumpToLatest, Some("Main")),
    ]);
}

fn install_menus(cx: &mut App) {
    let s = t(cx);
    let menu = |name: &'static str, items| Menu {
        name: name.into(),
        items,
        disabled: false,
    };
    cx.set_menus(vec![
        menu(
            APP_NAME,
            vec![
                MenuItem::action(s.settings, OpenSettings),
                MenuItem::separator(),
                MenuItem::action(s.menu_quit, Quit),
            ],
        ),
        menu(
            s.menu_capture,
            vec![
                MenuItem::action(s.menu_start_stop, ToggleCapture),
                MenuItem::action(s.mute_alerts, ToggleMuted),
            ],
        ),
        menu(
            s.menu_view,
            vec![
                MenuItem::action(s.jump_latest, JumpToLatest),
                MenuItem::action(s.text_bigger, BiggerText),
                MenuItem::action(s.text_smaller, SmallerText),
                MenuItem::separator(),
                MenuItem::action(s.show_main, ShowMainWindow),
                MenuItem::action(s.overlay, ToggleOverlay),
            ],
        ),
    ]);
}

/// Opens the main window, or brings it to the front.
fn show_main_window(cx: &mut App) {
    if !cx.has_global::<Windows>() {
        return;
    }
    let windows = cx.global::<Windows>();
    let state = windows.state.clone();
    if windows.opening_main {
        return;
    }
    if let Some(main) = windows.main {
        let shown = main.update(cx, |_, window, _| window.activate_window());
        if shown.is_ok() {
            state.read(cx).platform.raise_window(AppWindow::Main);
            return;
        }
    }
    cx.global_mut::<Windows>().opening_main = true;
    let bounds = Bounds::centered(None, size(px(1180.), px(780.)), cx);
    let opening = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(760.), px(520.))),
            titlebar: Some(TitlebarOptions {
                title: Some(AppWindow::Main.title().into()),
                ..Default::default()
            }),
            app_id: Some(BUNDLE_ID.into()),
            ..Default::default()
        },
        {
            let state = state.clone();
            move |window, cx| {
                let view = cx.new(|cx| MainView::new(state, window, cx));
                cx.global_mut::<Windows>().view = Some(view.downgrade());
                cx.new(|cx| Root::new(view, window, cx))
            }
        },
    );
    cx.spawn(async move |cx: &mut AsyncApp| {
        let opened = opening.await;
        cx.update(|cx| {
            let windows = cx.global_mut::<Windows>();
            windows.opening_main = false;
            match opened {
                Ok(handle) => {
                    windows.main = Some(handle.into());
                    // A new window has the normal level again.
                    keep_on_top(cx);
                }
                Err(error) => {
                    tracing::error!("the window did not open: {error:#}");
                    if windows.main.is_none() {
                        cx.quit();
                    }
                }
            }
        });
    })
    .detach();
}

fn keep_on_top(cx: &mut App) {
    let windows = cx.global::<Windows>();
    let state = windows.state.read(cx);
    if windows.main.is_some() {
        let on = state.config.ui.always_on_top;
        state.platform.set_always_on_top(AppWindow::Main, on);
    }
    if windows.overlay.is_some() {
        state.platform.set_always_on_top(AppWindow::Overlay, true);
    }
}

/// Opens or closes the overlay as configured, so that a button, the settings and an agent all do
/// the same.
fn follow_config(cx: &mut App) {
    let windows = cx.global_mut::<Windows>();
    let state = windows.state.clone();
    let alive = windows.overlay;
    if windows.opening_overlay {
        return;
    }
    let wanted = state.read(cx).config.ui.compact_overlay;
    if !wanted {
        cx.global_mut::<Windows>().overlay = None;
        if let Some(overlay) = alive {
            // It fails when the window is gone already.
            let _ = overlay.update(cx, |_, window, _| window.remove_window());
        }
        return;
    }
    if alive.is_some_and(|overlay| overlay.update(cx, |_, _, _| ()).is_ok()) {
        return;
    }
    cx.global_mut::<Windows>().opening_overlay = true;
    let opening = overlay::open(state, cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let opened = opening.await;
        cx.update(|cx| {
            let windows = cx.global_mut::<Windows>();
            windows.opening_overlay = false;
            match opened {
                Ok(handle) => {
                    windows.overlay = Some(handle);
                    keep_on_top(cx);
                    // It may have been switched off while it opened.
                    follow_config(cx);
                }
                Err(error) => tracing::error!("the overlay did not open: {error:#}"),
            }
        });
    })
    .detach();
}
