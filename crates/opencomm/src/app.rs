//! Connects the real parts. The order is explained in `docs/ARCHITECTURE.md`, "Start and stop".

use anyhow::Context as _;
use opencomm_audio::{AudioCapture, CaptureParts, CpalDevices, InputSource, Pace};
use opencomm_control::{
    AgentServer, ConfigWatcher, ControllerHandle, cli::RunOptions, controller, inbox,
};
use opencomm_core::{
    config::Config,
    frames::{DEFAULT_FRAME_CAPACITY, frame_channel},
    levels::Meters,
    paths::AppPaths,
    traits::{AudioDevices, EngineSettings, Platform, ThreadInit},
};
use opencomm_engine::{Engine, EngineParts};
use opencomm_platform::{set_worker_thread_priority, single_instance::Primary};
use opencomm_stt::{ModelStore, SpeechLoader};
use std::{sync::Arc, time::Duration};

/// Everything except the window.
pub struct Core {
    pub handle: ControllerHandle,
    pub platform: Arc<dyn Platform>,
    server: Option<AgentServer>,
    watcher: Option<ConfigWatcher>,
    /// Holds the lock and the socket file.
    _primary: Primary,
}

impl Core {
    pub fn start(
        paths: AppPaths,
        options: RunOptions,
        mut primary: Primary,
    ) -> anyhow::Result<Self> {
        let (source, file_input) = match options.input_file {
            None => (InputSource::Device, None),
            Some(path) => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                let name = name.to_string_lossy().into_owned();
                let source = InputSource::WavFile {
                    path,
                    pace: Pace::Realtime,
                    looped: !options.once,
                };
                (source, Some(name))
            }
        };
        let meters = Arc::new(Meters::new());
        let (sink, frames) = frame_channel(DEFAULT_FRAME_CAPACITY);
        let (sender, inbox) = inbox();
        let thread_init: ThreadInit = Arc::new(set_worker_thread_priority);
        let devices: Arc<dyn AudioDevices> = Arc::new(CpalDevices);
        let platform = opencomm_platform::current(devices.clone());

        let models = ModelStore::new(paths.models.clone(), sender.model_events());
        let capture = AudioCapture::new(
            source,
            CaptureParts {
                sink: Arc::new(sink),
                meters: meters.clone(),
                events: sender.capture_events(),
                thread_init: thread_init.clone(),
            },
        );
        let engine = Engine::spawn(EngineParts {
            frames,
            loader: Arc::new(SpeechLoader),
            meters: meters.clone(),
            events: sender.engine_events(),
            // The controller reads the configuration and applies the real ones.
            settings: EngineSettings::from(&Config::default()),
            thread_init,
        })?;
        let handle = controller::spawn(
            inbox,
            controller::ControllerParts {
                paths: paths.clone(),
                meters,
                capture: Arc::new(capture),
                devices,
                engine: Arc::new(engine),
                models: Arc::new(models),
                platform: platform.clone(),
                file_input,
            },
        )?;

        if let Some(error) = &primary.socket_error {
            tracing::error!("no control socket: {error}");
        }
        let server = AgentServer::spawn(
            handle.clone(),
            &paths,
            primary.listener.take(),
            primary.socket_error.clone(),
        )
        .context("cannot start the server for agents")?;
        // Without it the app works; only edits by hand need a restart.
        let watcher = ConfigWatcher::spawn(handle.clone(), &paths)
            .inspect_err(|error| tracing::error!("config.toml is not watched: {error}"))
            .ok();
        Ok(Self {
            handle,
            platform,
            server: Some(server),
            watcher,
            _primary: primary,
        })
    }

    /// Every message is on disk already; this closes the session. Takes at most about `timeout`.
    pub fn stop(mut self, timeout: Duration) {
        self.watcher = None;
        if let Some(server) = self.server.take() {
            server.shutdown(timeout / 5);
        }
        self.handle.shutdown(timeout.mul_f32(0.8));
    }
}
