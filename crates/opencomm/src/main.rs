//! OpenComm: live show talkback transcriber.
//!
//! This is the build skeleton. `opencomm --probe` prints what the audio and
//! speech stacks report on this machine without opening a window.

use cpal::traits::{DeviceTrait, HostTrait};
use gpui::{
    App, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};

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
            .child("OpenComm")
    }
}

fn probe() {
    println!("OpenComm {} build probe", env!("CARGO_PKG_VERSION"));
    println!("whisper: {}", whisper_rs::print_system_info());
    let host = cpal::default_host();
    println!("audio host: {:?}", host.id());
    match host.input_devices() {
        Ok(devices) => {
            let mut count = 0;
            for device in devices {
                count += 1;
                let channels = device
                    .default_input_config()
                    .map(|c| format!("{} ch @ {} Hz", c.channels(), c.sample_rate()))
                    .unwrap_or_else(|e| format!("no default config: {e}"));
                println!("  input: {device:?}: {channels}", device = device.description().map(|d| d.name().to_string()).unwrap_or_default());
            }
            println!("  {count} input device(s)");
        }
        Err(err) => println!("  input devices unavailable: {err}"),
    }
}

fn main() {
    if std::env::args().any(|a| a == "--probe") {
        probe();
        return;
    }
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(720.), px(480.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Placeholder),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
