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
use opencomm_platform::single_instance::{self, Instance, Primary};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
};
use std::{
    io::IsTerminal as _,
    path::Path,
    process::ExitCode,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

/// The end of a session is written long before. This is only for a driver or a model that hangs.
const STOP_TIMEOUT: Duration = Duration::from_millis(1500);

fn main() -> ExitCode {
    let paths = match AppPaths::discover().context("no folder for the configuration") {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("Error: {error:#}");
            // Without arguments it was started as an app, not as a command.
            if std::env::args_os().len() == 1 {
                show_failure(Path::new(""), &error);
            }
            return ExitCode::FAILURE;
        }
    };
    let context = CliContext {
        paths: paths.clone(),
        devices: Arc::new(CpalDevices),
    };
    let options = match cli::run(std::env::args_os().collect(), context) {
        CliAction::Exit(code) => return code,
        CliAction::RunApp(options) => options,
    };
    if options.probe {
        probe(&paths);
        return ExitCode::SUCCESS;
    }
    if options.demo {
        logging::to_stderr();
        return match demo(paths) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Error: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    run(paths, options)
}

fn demo(paths: AppPaths) -> anyhow::Result<()> {
    let backend = DemoBackend::start(Scene::from_env()?)?;
    ui::run(Arc::new(backend), Arc::new(DemoPlatform), paths, || {});
    Ok(())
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

/// Starts the app, or brings the running one to the front. Every failure is in the log file, because
/// an app that was opened from the Finder has no visible standard error.
fn run(paths: AppPaths, options: RunOptions) -> ExitCode {
    let created = paths.create();
    // The log folder can work when another one does not.
    logging::to_file(&paths);
    logging::log_panics();
    let instance = created
        .context("cannot create the folders")
        .and_then(|()| Ok(single_instance::acquire(&paths)?));
    let headless = options.headless;
    let folder = paths.config_dir.clone();
    let result = match instance {
        Ok(Instance::Primary(primary)) => start(paths, options, primary),
        // It fails only when the running app does not answer, which the user has to know.
        Ok(Instance::AlreadyRunning) => show_running_app(&paths),
        Err(error) => Err(error),
    };
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    tracing::error!("cannot start: {error:#}");
    eprintln!("Error: {error:#}");
    if !headless {
        show_failure(&folder, &error);
    }
    ExitCode::FAILURE
}

/// Tells the user in a window, when nobody can read standard error.
fn show_failure(folder: &Path, error: &anyhow::Error) {
    if !std::io::stderr().is_terminal() {
        let (title, text) = ui::start_failure(folder, &format!("{error:#}"));
        if !opencomm_platform::show_start_error(&title, &text) {
            tracing::debug!("no window shows why the app cannot start");
        }
    }
}

/// SIGHUP comes when the terminal closes. `nohup` lets a program ignore it, and that must stay.
fn stop_signals() -> Vec<i32> {
    let mut signals = vec![SIGINT, SIGTERM];
    // SAFETY: a zeroed sigaction is valid, and without a new action the call only reads.
    let ignored = unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(SIGHUP, std::ptr::null(), &mut current) == 0
            && current.sa_sigaction == libc::SIG_IGN
    };
    if !ignored {
        signals.push(SIGHUP);
    }
    signals
}

fn start(paths: AppPaths, options: RunOptions, primary: Primary) -> anyhow::Result<()> {
    tracing::info!("{APP_NAME} {APP_VERSION} starts");
    // Before any thread starts, so that every thread leaves these signals alone.
    let mut signals = Signals::new(stop_signals()).context("cannot handle signals")?;
    let headless = options.headless;
    let core = Core::start(paths.clone(), options, primary)?;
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
    ui::run(Arc::new(backend), platform, paths, move || running.stop());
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
