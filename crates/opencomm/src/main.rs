//! OpenComm: live show talkback transcriber.
//!
//! - `opencomm` opens the app, `opencomm run --headless` runs it without a window.
//! - `opencomm --demo` opens the interface with invented comms traffic.
//! - `opencomm --probe` prints the audio inputs of this machine without opening a window.
//! - `opencomm --help` shows the commands for a running app, for people and for agents.

mod app;
mod demo;
mod logging;
mod ui;

use anyhow::Context as _;
use app::Core;
use demo::{DemoBackend, DemoPlatform, Scene};
use opencomm_audio::CpalDevices;
use opencomm_control::{
    Client,
    cli::{self, CliAction, CliContext, RunOptions},
};
use opencomm_core::{
    APP_NAME, APP_VERSION, DEFAULT_MODEL_ID, api::Request, paths::AppPaths, traits::AudioDevices,
};
use opencomm_platform::single_instance::{self, Instance};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};
use std::{
    process::ExitCode,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

/// The end of a session is written long before. This is only for a driver or a model that hangs.
const STOP_TIMEOUT: Duration = Duration::from_millis(1500);

fn main() -> anyhow::Result<ExitCode> {
    let paths = AppPaths::discover().context("no folder for the configuration")?;
    let context = CliContext {
        paths: paths.clone(),
        devices: Arc::new(CpalDevices),
    };
    let options = match cli::run(std::env::args_os().collect(), context) {
        CliAction::Exit(code) => return Ok(code),
        CliAction::RunApp(options) => options,
    };
    if options.probe {
        probe(&paths);
    } else if options.demo {
        logging::to_stderr();
        let backend = DemoBackend::start(Scene::from_env()?)?;
        ui::run(Arc::new(backend), Arc::new(DemoPlatform), || {});
    } else {
        run(paths, options)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn probe(paths: &AppPaths) {
    println!("{APP_NAME} {APP_VERSION} build probe");
    println!("config: {}", paths.config_file().display());
    println!("default model: {DEFAULT_MODEL_ID}");
    match CpalDevices.list() {
        Ok(devices) => {
            for d in &devices.inputs {
                println!(
                    "  input: {}: {} ch @ {} Hz",
                    d.name, d.channels, d.sample_rate_hz
                );
            }
            println!("  {} input device(s)", devices.inputs.len());
        }
        Err(error) => println!("  input devices unavailable: {error}"),
    }
}

fn run(paths: AppPaths, options: RunOptions) -> anyhow::Result<()> {
    paths.create().context("cannot create the folders")?;
    let primary = match single_instance::acquire(&paths)? {
        Instance::Primary(primary) => primary,
        Instance::AlreadyRunning => return show_running_app(&paths),
    };
    logging::to_file(&paths);
    tracing::info!("{APP_NAME} {APP_VERSION} starts");
    // Before any thread starts, so that every thread leaves these signals alone.
    let mut signals = Signals::new([SIGINT, SIGTERM]).context("cannot handle signals")?;
    let headless = options.headless;
    let core = Core::start(paths, options, primary)?;
    let (backend, platform) = (core.handle.clone(), core.platform.clone());
    let running = Running(Arc::new(Mutex::new(Some(core))));
    if headless {
        signals.forever().next();
        running.stop();
    }
    let on_signal = running.clone();
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            if signals.forever().next().is_some() {
                on_signal.stop();
            }
        })?;
    ui::run(Arc::new(backend), platform, move || running.stop());
    Ok(())
}

/// The app without its window. The window, a signal and the system can all end it.
#[derive(Clone)]
struct Running(Arc<Mutex<Option<Core>>>);

impl Running {
    /// Stops everything in order and ends the process.
    ///
    /// The process ends without the destructors of the C++ libraries. The speech engine reacts to a
    /// cancel only between two steps of the model, so it can still be busy, and destroying its
    /// memory at that moment would look like a crash. All files are complete and closed here.
    fn stop(&self) -> ! {
        let mut core = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(core) = core.take() {
            core.stop(STOP_TIMEOUT);
        }
        // SAFETY: ends the process; nothing after it can observe a broken state.
        unsafe { libc::_exit(0) }
    }
}

fn show_running_app(paths: &AppPaths) -> anyhow::Result<()> {
    let mut client = Client::connect(paths).context("OpenComm is running but does not answer")?;
    client
        .call(&Request::LaunchApp, Duration::from_secs(5))
        .context("OpenComm is running but does not answer")?;
    println!("{APP_NAME} is already running");
    Ok(())
}
