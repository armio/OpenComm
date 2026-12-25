//! The public capture object.

use crate::{
    devices::DeviceOpener,
    stream::Opener,
    supervisor::{Command, Shared, Supervisor, Timing},
    wav::WavOpener,
};
use opencomm_core::{
    events::{CaptureEvent, EventSink},
    frames::FrameSink,
    levels::Meters,
    model::ChannelIndex,
    status::{CaptureState, CaptureStatus},
    traits::{CaptureControl, CaptureRequest, ThreadInit},
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{Receiver, Sender, channel, sync_channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// `stop` waits this long for the supervisor, which gives a driver that hangs 1 s to close.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// Where the audio comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum InputSource {
    /// The device named in the [`CaptureRequest`].
    Device,
    /// Plays a WAV file (16, 24 or 32 bit integer, or 32 bit float) as if it were the device, for
    /// demos and tests. The device of the request is ignored. At the end of a file that is not
    /// `looped` the state becomes `Stopped`, after all audio was delivered.
    WavFile {
        path: PathBuf,
        pace: Pace,
        looped: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Realtime,
    /// As fast as the worker reads. Waits for space and never drops audio, also not when the engine
    /// is slow. `captured_at` follows the samples and not the clock.
    Fast,
}

/// What the capture needs from the rest of the app.
#[derive(Clone)]
pub struct CaptureParts {
    pub sink: Arc<dyn FrameSink>,
    pub meters: Arc<Meters>,
    /// Must not call back into [`AudioCapture::stop`]: it runs on the thread that `stop` waits for.
    pub events: EventSink<CaptureEvent>,
    pub thread_init: ThreadInit,
}

pub(crate) type OpenerFactory = Arc<dyn Fn() -> Box<dyn Opener> + Send + Sync>;

/// Owns the supervisor thread, which owns the stream and the worker thread. The supervisor starts
/// with the first [`start`](CaptureControl::start) and sleeps while capture is stopped. Dropping
/// this object stops capture.
pub struct AudioCapture {
    opener: OpenerFactory,
    parts: CaptureParts,
    timing: Timing,
    shared: Arc<Shared>,
    supervisor: Mutex<Option<Running>>,
}

struct Running {
    commands: Sender<Command>,
    thread: JoinHandle<()>,
}

impl AudioCapture {
    /// Opens nothing and starts no thread.
    pub fn new(source: InputSource, parts: CaptureParts) -> Self {
        let opener: OpenerFactory = match source {
            InputSource::Device => Arc::new(|| Box::new(DeviceOpener)),
            InputSource::WavFile { path, pace, looped } => Arc::new(move || {
                Box::new(WavOpener {
                    path: path.clone(),
                    pace,
                    looped,
                })
            }),
        };
        Self::with_opener(opener, parts, Timing::default())
    }

    pub(crate) fn with_opener(opener: OpenerFactory, parts: CaptureParts, timing: Timing) -> Self {
        Self {
            opener,
            parts,
            timing,
            shared: Arc::default(),
            supervisor: Mutex::new(None),
        }
    }

    /// False when no supervisor runs.
    pub(crate) fn send(&self, command: Command) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|running| running.commands.send(command).is_ok())
    }

    /// Sends a request that is answered when the stream is closed.
    fn close(&self, command: impl FnOnce(std::sync::mpsc::SyncSender<()>) -> Command) -> bool {
        let (ack, done) = sync_channel(1);
        // An error also comes when the supervisor ended without an answer; then all is closed.
        !self.send(command(ack))
            || done.recv_timeout(STOP_TIMEOUT) != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    }

    fn spawn(&self) -> std::io::Result<Running> {
        let (commands, receiver) = channel();
        let own_commands = commands.clone();
        let (opener, parts) = (self.opener.clone(), self.parts.clone());
        let (timing, shared) = (self.timing, self.shared.clone());
        let thread = thread::Builder::new()
            .name("audio-supervisor".into())
            .spawn(move || supervise(&opener, parts, timing, shared, receiver, own_commands))?;
        Ok(Running { commands, thread })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.supervisor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The supervisor thread. A panic, for example in a driver binding, ends the capture and not the
/// app; the next start creates a new thread.
fn supervise(
    opener: &OpenerFactory,
    parts: CaptureParts,
    timing: Timing,
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    own_commands: Sender<Command>,
) {
    let (events, status) = (parts.events.clone(), shared.clone());
    let result = catch_unwind(AssertUnwindSafe(|| {
        Supervisor::new(opener.clone(), parts, timing, shared, commands).run(own_commands);
    }));
    if result.is_err() {
        tracing::error!("the audio supervisor crashed");
        report_failure(&status, &events, "audio capture crashed, start it again");
    }
}

fn report_failure(shared: &Shared, events: &EventSink<CaptureEvent>, reason: &str) {
    let old = shared.status();
    let status = shared.store(CaptureStatus {
        state: CaptureState::Stopped,
        device: old.device,
        device_name: old.device_name,
        device_name_shared: old.device_name_shared,
        reason: Some(reason.into()),
        ..CaptureStatus::default()
    });
    events(CaptureEvent::State(status));
}

impl CaptureControl for AudioCapture {
    fn start(&self, request: CaptureRequest) {
        self.shared.announce_start(&request);
        let mut supervisor = self.lock();
        if let Some(running) = supervisor.as_ref()
            && running
                .commands
                .send(Command::Start(request.clone()))
                .is_ok()
        {
            return;
        }
        match self.spawn() {
            Ok(running) => {
                let _ = running.commands.send(Command::Start(request));
                *supervisor = Some(running);
            }
            Err(error) => {
                drop(supervisor);
                let reason = format!("cannot start a thread: {error}");
                report_failure(&self.shared, &self.parts.events, &reason);
            }
        }
    }

    /// Waits until the frame sink has all audio and `StreamEnded`, normally some milliseconds. A
    /// driver that hangs is left behind after 1 s.
    fn stop(&self) {
        if !self.close(Command::Stop) {
            tracing::warn!("the audio device takes long to close");
        }
    }

    fn set_channels(&self, channels: Vec<ChannelIndex>) {
        self.send(Command::Channels(channels));
    }

    fn status(&self) -> CaptureStatus {
        self.shared.status()
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        let closed = self.close(Command::Quit);
        if let Some(running) = self.lock().take() {
            if closed {
                let _ = running.thread.join();
            } else {
                tracing::warn!("the audio device does not close; its thread is left behind");
            }
        }
    }
}
