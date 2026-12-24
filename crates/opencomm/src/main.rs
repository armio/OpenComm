//! OpenComm: live show talkback transcriber.
//!
//! What the owner of this crate must build:
//! - `ui`: the GPUI interface. It talks to the app only through
//!   [`AppBackend`](opencomm_core::backend::AppBackend), so it never knows which backend it has.
//!   Window titles come from [`AppWindow::title`], because the platform code finds windows by title.
//! - `demo`: a demo `AppBackend` with invented comms traffic, for work on the UI and for
//!   screenshots. [`EventBus`](opencomm_core::backend::EventBus) and
//!   [`PendingReply::ready`](opencomm_core::backend::PendingReply::ready) do most of the work.
//! - `main`: parses the arguments and starts the parts. The integrator connects the real ones, in
//!   the order given in `docs/ARCHITECTURE.md`.
//!
//! For now `opencomm` opens a placeholder window, and `opencomm --probe` prints the audio inputs of
//! this machine without opening one.

use cpal::traits::{DeviceTrait, HostTrait};
use gpui::{
    App, Bounds, Context, TitlebarOptions, Window, WindowBounds, WindowOptions, div, prelude::*,
    px, rgb, size,
};
use opencomm_core::{APP_NAME, APP_VERSION, DEFAULT_MODEL_ID, paths::AppPaths, traits::AppWindow};

struct Placeholder;

impl Render for Placeholder {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .size_full()
            .justify_center()
            .items_center()
            .bg(rgb(0x101418))
            .text_xl()
            .text_color(rgb(0xe6edf3))
            .child(APP_NAME)
    }
}

fn probe() {
    println!("{APP_NAME} {APP_VERSION} build probe");
    match AppPaths::discover() {
        Ok(paths) => println!("config: {}", paths.config_file().display()),
        Err(error) => println!("paths unavailable: {error}"),
    }
    println!("default model: {DEFAULT_MODEL_ID}");

    let host = cpal::default_host();
    println!("audio host: {:?}", host.id());
    match host.input_devices() {
        Ok(devices) => {
            let mut count = 0;
            for device in devices {
                count += 1;
                let format = device
                    .default_input_config()
                    .map(|c| format!("{} ch @ {} Hz", c.channels(), c.sample_rate()))
                    .unwrap_or_else(|error| format!("no default format: {error}"));
                println!("  input: {device}: {format}");
            }
            println!("  {count} input device(s)");
        }
        Err(error) => println!("  input devices unavailable: {error}"),
    }
}

fn main() {
    if std::env::args().any(|arg| arg == "--probe") {
        probe();
        return;
    }
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(720.), px(480.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(AppWindow::Main.title().into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Placeholder),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
