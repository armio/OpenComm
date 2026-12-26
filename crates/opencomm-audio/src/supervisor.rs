//! Watches the stream: open, watch, close, try again. The calls that open, check and
//! close a device run on another thread ([`Driver`]), so nothing here hangs with a driver.

use crate::{
    capture::{CaptureParts, OpenerFactory},
    clock,
    devices::DeviceWatch,
    driver::{Call, Driver, Poll},
    loss::{LossSum, micros},
    ring::{Fault, StreamStats, os_status},
    stream::{OpenError, OpenStream, Opener, StreamFormat, WorkerSignal},
    worker::{Selection, Worker, WorkerParts},
};
use chrono::{DateTime, TimeDelta, Utc};
use opencomm_core::{
    events::CaptureEvent,
    frames::StreamId,
    model::{ChannelIndex, LossCause},
    status::{CaptureState, CaptureStatus, DeviceFailure},
    traits::CaptureRequest,
};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{
            AtomicU64,
            Ordering::{AcqRel, Relaxed, Release},
        },
        mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

const STUCK: &str = "the audio driver does not answer";
const CRASHED: &str = "audio capture crashed, start it again";

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub first_retry: Duration,
    pub max_retry: Duration,
    /// A stream without a callback for this long is dead, even without an error, once the device had
    /// run.
    pub stall: Duration,
    /// A stream that ran this long starts the next backoff from the beginning.
    pub healthy: Duration,
    /// Changes of the device list come in groups.
    pub settle: Duration,
    /// Between two events about the same kind of lost audio.
    pub loss_report: Duration,
    pub poll: Duration,
    /// Until the first audio after a start, some devices need long to open and to send something.
    /// So long the device is not lost, the driver is not stuck and the stream stays open. A stream
    /// that stayed silent gives the next one more time, see [`Supervisor::silence_limit`].
    pub first: Duration,
    /// A device that takes longer to open and to send its first audio is slow, which is no failure.
    pub slow: Duration,
    /// A driver that takes longer for one call is stuck, once the device had run.
    pub driver: Duration,
    /// The same for the close when capture stops, because somebody waits for it.
    pub close: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            first_retry: Duration::from_millis(250),
            max_retry: Duration::from_secs(5),
            stall: Duration::from_secs(3),
            healthy: Duration::from_secs(5),
            settle: Duration::from_millis(300),
            loss_report: Duration::from_secs(1),
            poll: Duration::from_millis(50),
            first: Duration::from_secs(10),
            slow: Duration::from_secs(3),
            driver: Duration::from_secs(3),
            close: Duration::from_secs(1),
        }
    }
}

pub enum Command {
    Start(CaptureRequest),
    Channels(Vec<ChannelIndex>),
    /// Answered when the stream is closed and the state is published.
    Stop(SyncSender<()>),
    Quit(SyncSender<()>),
    DevicesChanged,
}

/// The status, shared with [`crate::AudioCapture`].
#[derive(Default)]
pub struct Shared {
    status: Mutex<CaptureStatus>,
    streams: AtomicU64,
}

impl Shared {
    pub fn status(&self) -> CaptureStatus {
        self.lock().clone()
    }

    /// Makes `status()` true to its promise directly after `start`. The event follows from the
    /// supervisor.
    pub fn announce_start(&self, request: &CaptureRequest) {
        let mut status = self.lock();
        if status.state == CaptureState::Stopped {
            *status = CaptureStatus {
                state: CaptureState::Starting,
                device: Some(request.device.clone()),
                device_name_shared: request.device_name_shared,
                since: Some(Utc::now()),
                ..CaptureStatus::default()
            };
        }
    }

    /// Stores a status and returns it with the right `since`.
    pub fn store(&self, mut new: CaptureStatus) -> CaptureStatus {
        let mut status = self.lock();
        new.since = if new.state == status.state && status.since.is_some() {
            status.since
        } else {
            Some(Utc::now())
        };
        *status = new.clone();
        new
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CaptureStatus> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the supervisor does after a session.
enum Next {
    Start(CaptureRequest),
    Stopped {
        reason: Option<String>,
        ack: Option<SyncSender<()>>,
    },
    Quit(Option<SyncSender<()>>),
}

/// Effect of a command on a session.
enum Handled {
    Done,
    RetryNow,
    DevicesChanged,
    Leave(Next),
}

/// Why a stream is over.
enum Exit {
    Failed(Failure, DeviceFailure, String),
    Ended,
    Leave(Next),
}

#[derive(Clone, Copy, PartialEq)]
enum Failure {
    /// It never delivered audio, so it counts as a failed attempt to open.
    NeverRan,
    /// The device is gone or does not work.
    Lost,
    /// The device is there, but the stream must be opened again.
    Invalidated,
}

/// The result of a call into the driver.
enum Answer<T> {
    Done(T),
    Crashed,
    /// A command came first. The call is left alone.
    Leave(Next),
}

/// Time without audio.
struct Outage {
    /// The last audio, or the start when there was none. By [`clock::steady`].
    since: Duration,
    at: DateTime<Utc>,
    /// The device had been running.
    had_audio: bool,
    /// `DeviceLost` was sent.
    reported: bool,
    /// Before this, a device that never ran is not lost yet.
    grace: Instant,
}

/// Opening the device, until it runs or fails.
struct Attempt {
    since: Instant,
    /// The driver opened it, and now it has to send something.
    open: bool,
}

impl Outage {
    fn length(&self, until: Duration) -> Duration {
        until.saturating_sub(self.since)
    }
}

pub struct Supervisor {
    opener: OpenerFactory,
    driver: Driver,
    /// Drivers that did not answer when their device was given up. A device is not touched again
    /// while a call for it is on its way.
    stuck_drivers: Vec<Driver>,
    /// The current call takes too long.
    stuck: bool,
    parts: CaptureParts,
    timing: Timing,
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    selection: Selection,
    /// Device as requested, an id or a name.
    device: String,
    /// All requests that meant this device. Its id can change while it is in use.
    asked: Vec<String>,
    /// Id and name of the device when it was last open.
    open_id: Option<String>,
    /// Also from the request, before the device was open.
    name: Option<String>,
    /// Two inputs with this name were seen together, or the request says so. Then only the id
    /// counts, see [`Self::ask_about`].
    name_shared: bool,
    last_format: Option<StreamFormat>,
    outage: Option<Outage>,
    /// Why there is no audio.
    reason: Option<String>,
    /// The kind of `reason`. A driver that is stuck comes first, see [`Self::failure`].
    failure: Option<DeviceFailure>,
    attempt: Option<Attempt>,
    /// The attempt takes long, but nothing is wrong yet.
    slow: bool,
    /// Streams that opened and sent nothing in time, since the start or the last audio.
    mute_streams: u32,
    /// The device list changed while a call was running.
    devices_changed: bool,
    /// Failed attempts in a row.
    failures: u32,
    sent: Option<CaptureStatus>,
}

impl Supervisor {
    pub fn new(
        opener: OpenerFactory,
        parts: CaptureParts,
        timing: Timing,
        shared: Arc<Shared>,
        commands: Receiver<Command>,
    ) -> Self {
        Self {
            driver: Driver::new(&opener),
            opener,
            stuck_drivers: vec![],
            stuck: false,
            parts,
            timing,
            shared,
            commands,
            selection: Selection::default(),
            device: String::new(),
            asked: vec![],
            open_id: None,
            name: None,
            name_shared: false,
            last_format: None,
            outage: None,
            reason: None,
            failure: None,
            attempt: None,
            slow: false,
            mute_streams: 0,
            devices_changed: false,
            failures: 0,
            sent: None,
        }
    }

    /// Runs until `Quit`. `own_commands` is the sending end of its own queue, for the device watch.
    pub fn run(mut self, own_commands: Sender<Command>) {
        let _watch = self.driver.uses_devices.then(|| {
            DeviceWatch::new(move || {
                let _ = own_commands.send(Command::DevicesChanged);
            })
        });
        let mut next = self.idle();
        loop {
            next = match next {
                Next::Start(request) => self.session(request),
                Next::Stopped { reason, ack } => {
                    let reason = reason.or_else(|| self.stuck.then(|| STUCK.into()));
                    self.publish(CaptureState::Stopped, reason, None);
                    acknowledge(ack);
                    self.idle()
                }
                Next::Quit(ack) => {
                    if self
                        .sent
                        .as_ref()
                        .is_some_and(|status| status.state.is_active())
                    {
                        self.publish(CaptureState::Stopped, None, None);
                    }
                    acknowledge(ack);
                    return;
                }
            };
        }
    }

    fn idle(&mut self) -> Next {
        loop {
            let command = if self.stuck {
                self.commands.recv_timeout(self.timing.poll)
            } else {
                self.commands
                    .recv()
                    .map_err(|_| RecvTimeoutError::Disconnected)
            };
            match command {
                Ok(Command::Start(request)) => return Next::Start(request),
                Ok(Command::Stop(ack)) => acknowledge(Some(ack)),
                Ok(Command::Quit(ack)) => return Next::Quit(Some(ack)),
                Ok(Command::Channels(_) | Command::DevicesChanged) => {}
                Err(RecvTimeoutError::Timeout) => {
                    if !self.driver.is_busy() {
                        self.stuck = false;
                        self.publish(CaptureState::Stopped, None, None);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Next::Quit(None),
            }
        }
    }

    /// From a start request until capture stops or another device is requested.
    fn session(&mut self, request: CaptureRequest) -> Next {
        let is_same = self.is_same(&request);
        self.name_shared = request.device_name_shared;
        self.selection.set(request.channels);
        // Nothing is open, so the request is the newest word about the id.
        if self.open_id.as_ref() != Some(&request.device) {
            self.open_id = None;
        }
        if !is_same {
            self.name = None;
            self.asked.clear();
        }
        self.remember(request.device, request.device_name);
        self.choose_driver();
        self.last_format = None;
        self.outage = Some(Outage {
            since: clock::steady(),
            at: Utc::now(),
            had_audio: false,
            reported: false,
            grace: Instant::now() + self.timing.first,
        });
        self.reason = None;
        self.failure = None;
        self.attempt = None;
        self.slow = false;
        self.mute_streams = 0;
        self.failures = 0;
        self.publish(CaptureState::Starting, None, None);
        loop {
            self.attempt = Some(Attempt {
                since: Instant::now(),
                open: false,
            });
            let device = self.device.clone();
            let opening = self.ask_about(device, |opener, device, name, shared| {
                opener.open(device, name, shared)
            });
            let answer = self.answer(&opening);
            if let Answer::Done((true, _)) = &answer {
                self.set_shared(true);
            }
            let next = match answer {
                Answer::Done((_, Ok(stream))) => self.stream(stream),
                Answer::Done((_, Err(error))) => {
                    let kind = match &error {
                        OpenError::NotFound(_) => DeviceFailure::NotConnected,
                        OpenError::Ambiguous(_) => DeviceFailure::Ambiguous,
                        OpenError::InUse(_) => DeviceFailure::InUse,
                        OpenError::PermissionDenied | OpenError::Failed(_) => {
                            DeviceFailure::CannotOpen
                        }
                    };
                    self.fail(Failure::NeverRan, kind, error.to_string(), None);
                    None
                }
                Answer::Crashed => Some(self.crashed()),
                Answer::Leave(next) => Some(next),
            };
            if let Some(next) = next {
                return next;
            }
            // Also after a change of the sample rate, because the device may still be changing.
            let factor = 1u32 << self.failures.min(16);
            let delay = (self.timing.first_retry * factor).min(self.timing.max_retry);
            self.failures += 1;
            if let Some(next) = self.wait(delay) {
                return next;
            }
        }
    }

    /// Asks the driver thread to work with the device of this session. The first part of the answer
    /// is whether two inputs with its name are connected. The driver looks for that first, so that the
    /// work already goes by the id only.
    fn ask_about<T: Send + 'static>(
        &self,
        device: String,
        work: impl FnOnce(&mut dyn Opener, &str, Option<&str>, bool) -> T + Send + 'static,
    ) -> Call<(bool, T)> {
        let (open_id, name) = (self.open_id.clone(), self.name.clone());
        let shared = self.name_shared;
        self.driver.ask(move |opener| {
            let known = open_id.as_deref().unwrap_or(&device);
            let seen = opener.shares_name(known, name.as_deref());
            let shared = shared || seen;
            // The id of the device that was open last is the newest one.
            let wanted = if shared { known } else { &device };
            (seen, work(opener, wanted, name.as_deref(), shared))
        })
    }

    fn set_shared(&mut self, shared: bool) {
        if self.name_shared == shared {
            return;
        }
        self.name_shared = shared;
        if let Some(mut status) = self.sent.clone() {
            status.device_name_shared = shared;
            self.send(status);
        }
    }

    /// The request means the device of this session, under its old or its new id. When another
    /// input has the same name, the old id can be that one.
    fn is_same(&self, request: &CaptureRequest) -> bool {
        let device = &request.device;
        if self.driver.ignores_device {
            return true;
        }
        if (self.name_shared || request.device_name_shared)
            && let Some(id) = &self.open_id
        {
            return id == device || self.name.as_ref() == Some(device);
        }
        self.asked.iter().any(|asked| asked == device) || self.open_id.as_ref() == Some(device)
    }

    fn remember(&mut self, device: String, name: Option<String>) {
        if !self.asked.contains(&device) {
            self.asked.push(device.clone());
        }
        self.device = device;
        // The name that the device had when it was open is newer.
        self.name = self.name.take().or(name);
    }

    /// Takes the driver thread that still has a call for this device, or else a free one.
    fn choose_driver(&mut self) {
        let device: Vec<String> = self
            .asked
            .iter()
            .chain(&self.open_id)
            .chain(&self.name)
            .cloned()
            .collect();
        self.stuck_drivers.retain(Driver::is_busy);
        let same = |driver: &Driver| driver.device.iter().any(|d| device.contains(d));
        let waiting = self.stuck_drivers.iter().position(same);
        if self.driver.is_busy() && !same(&self.driver) || waiting.is_some() {
            let driver = match waiting {
                Some(index) => self.stuck_drivers.swap_remove(index),
                None => Driver::new(&self.opener),
            };
            let old = std::mem::replace(&mut self.driver, driver);
            if old.is_busy() {
                self.stuck_drivers.push(old);
            }
        } else if !self.driver.is_alive() {
            self.driver = Driver::new(&self.opener);
        }
        self.driver.device = device;
        self.stuck = false;
    }

    fn replace_driver(&mut self) {
        let device = std::mem::take(&mut self.driver.device);
        self.driver = Driver::new(&self.opener);
        self.driver.device = device;
    }

    /// The next start gets a new driver thread.
    fn crashed(&mut self) -> Next {
        self.replace_driver();
        Next::Stopped {
            reason: Some(CRASHED.into()),
            ack: None,
        }
    }

    /// Waits for a call and handles commands meanwhile. A call that takes too long is reported, but
    /// only a command or its return ends the wait.
    fn answer<T: Send + 'static>(&mut self, call: &Call<T>) -> Answer<T> {
        let asked = Instant::now();
        loop {
            let done = match call.poll() {
                Poll::Done(value) => Some(Answer::Done(value)),
                Poll::Crashed => Some(Answer::Crashed),
                Poll::Waiting => None,
            };
            if let Some(done) = done {
                if self.stuck {
                    tracing::info!("the audio driver answers again");
                    self.stuck = false;
                    if self.attempt.is_some() {
                        // It opened after all, or an error follows at once.
                        self.failure = None;
                        self.slow = true;
                        self.reason = Some(self.slow_reason());
                    }
                    self.publish(CaptureState::Reconnecting, self.reason.clone(), None);
                }
                return done;
            }
            let now = Instant::now();
            if !self.stuck && self.is_stuck(asked, now) {
                tracing::error!(device = %self.device, "{STUCK}");
                self.stuck = true;
                self.slow = false;
                self.report_loss(STUCK);
                self.publish(CaptureState::Reconnecting, Some(STUCK.into()), None);
            }
            self.check_grace(now);
            match self.commands.recv_timeout(self.timing.poll / 5) {
                Ok(command) => match self.handle(command) {
                    Handled::Done | Handled::RetryNow => {}
                    Handled::DevicesChanged => self.devices_changed = true,
                    Handled::Leave(next) => return Answer::Leave(next),
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Answer::Leave(Next::Quit(None)),
            }
        }
    }

    /// The driver takes too long for a call that began at `asked`.
    fn is_stuck(&self, asked: Instant, now: Instant) -> bool {
        let waited = now.saturating_duration_since(asked);
        if !self.is_first() {
            return waited >= self.timing.driver;
        }
        // The time of the device is over, and this call is what it waits for.
        let late = waited >= self.timing.driver
            && self
                .outage
                .as_ref()
                .is_some_and(|o| !o.reported && now >= o.grace);
        late || waited >= self.timing.first
    }

    /// No audio since the start.
    fn is_first(&self) -> bool {
        self.outage.as_ref().is_some_and(|o| !o.had_audio)
    }

    fn wait(&mut self, delay: Duration) -> Option<Next> {
        let mut deadline = Instant::now() + delay;
        if std::mem::take(&mut self.devices_changed) {
            deadline = deadline.min(Instant::now() + self.timing.settle);
        }
        loop {
            self.check_grace(Instant::now());
            let grace = self
                .outage
                .as_ref()
                .filter(|outage| !outage.reported && !outage.had_audio)
                .map_or(deadline, |outage| outage.grace.min(deadline));
            let left = grace.saturating_duration_since(Instant::now());
            match self.commands.recv_timeout(left) {
                Ok(command) => match self.handle(command) {
                    Handled::Done => {}
                    Handled::RetryNow => return None,
                    Handled::DevicesChanged => {
                        deadline = deadline.min(Instant::now() + self.timing.settle);
                    }
                    Handled::Leave(next) => return Some(next),
                },
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => return Some(Next::Quit(None)),
            }
        }
    }

    fn handle(&mut self, command: Command) -> Handled {
        match command {
            Command::Start(request) => {
                if !self.is_same(&request) {
                    return Handled::Leave(Next::Start(request));
                }
                self.set_shared(request.device_name_shared);
                self.remember(request.device, request.device_name);
                self.selection.set(request.channels);
                Handled::RetryNow
            }
            Command::Channels(channels) => {
                self.selection.set(channels);
                Handled::Done
            }
            Command::Stop(ack) => Handled::Leave(Next::Stopped {
                reason: None,
                ack: Some(ack),
            }),
            Command::Quit(ack) => Handled::Leave(Next::Quit(Some(ack))),
            Command::DevicesChanged => Handled::DevicesChanged,
        }
    }

    /// Runs one open stream to its end and closes it. `None` means: open it again.
    fn stream(&mut self, stream: OpenStream) -> Option<Next> {
        let OpenStream {
            format,
            id,
            name,
            started_at,
            reader,
            stats,
            lossless,
            guard,
        } = stream;
        for known in [&id, &name] {
            if !self.driver.device.contains(known) {
                self.driver.device.push(known.clone());
            }
        }
        self.open_id = Some(id);
        self.name = Some(name);
        if let Some(attempt) = &mut self.attempt {
            attempt.open = true;
        }
        let signal = Arc::<WorkerSignal>::default();
        let worker = Worker::new(WorkerParts {
            stream: StreamId(self.shared.streams.fetch_add(1, Relaxed) + 1),
            format,
            started_at,
            lossless,
            selection: self.selection.clone(),
            sink: self.parts.sink.clone(),
            meters: self.parts.meters.clone(),
            signal: signal.clone(),
            events: self.parts.events.clone(),
            loss_report: self.timing.loss_report,
        });
        let thread_init = self.parts.thread_init.clone();
        let worker = worker
            .ok_or_else(|| format!("{} Hz is not supported", format.sample_rate))
            .and_then(|worker| {
                thread::Builder::new()
                    .name("audio-worker".into())
                    .spawn(move || {
                        thread_init();
                        worker.run(reader);
                    })
                    .map_err(|error| format!("cannot start a thread: {error}"))
            });

        let mut overruns = Overruns::new(format, stats.clone(), self.timing.loss_report);
        let (mut exit, worker) = match worker {
            Ok(worker) => {
                let exit = self.watch(format, &stats, lossless, &worker, &mut overruns);
                (exit, Some(worker))
            }
            Err(reason) => {
                let kind = DeviceFailure::CannotOpen;
                (Exit::Failed(Failure::NeverRan, kind, reason), None)
            }
        };
        if let Exit::Failed(failure, kind, reason) = &exit {
            // Before the close, which can take for ever.
            self.fail(*failure, *kind, reason.clone(), Some(&stats));
        }
        if lossless && !matches!(exit, Exit::Ended) {
            // The rest of a file can take as long as the engine needs for it.
            signal.quit.store(true, Relaxed);
        }

        let closing = self.driver.ask(move |_| drop(guard));
        if !matches!(exit, Exit::Failed(..)) && !closing.wait(self.timing.close) {
            tracing::error!(device = %self.device, "{STUCK}");
            self.stuck = true;
            stats.give_up();
        }
        // Now nothing is written to the ring any more, and the worker still empties it.
        signal.closed.store(true, Release);
        let crashed = worker.is_some_and(|worker| worker.join().is_err());
        overruns.report(self, true);
        let xruns = stats.xruns.load(Relaxed);
        if xruns > 0 {
            tracing::warn!(xruns, "the audio system reported overloads in this stream");
        }
        if crashed && matches!(exit, Exit::Ended) {
            let reason = "the audio worker crashed".to_owned();
            let kind = DeviceFailure::NoAudio;
            self.fail(Failure::Lost, kind, reason.clone(), Some(&stats));
            exit = Exit::Failed(Failure::Lost, kind, reason);
        }
        match exit {
            Exit::Leave(next) => Some(next),
            Exit::Ended => Some(Next::Stopped {
                reason: Some("the audio file has ended".into()),
                ack: None,
            }),
            Exit::Failed(..) => match self.answer(&closing) {
                Answer::Done(()) => None,
                Answer::Crashed => Some(self.crashed()),
                Answer::Leave(next) => Some(next),
            },
        }
    }

    fn watch(
        &mut self,
        format: StreamFormat,
        stats: &StreamStats,
        lossless: bool,
        worker: &thread::JoinHandle<()>,
        overruns: &mut Overruns,
    ) -> Exit {
        let opened = Instant::now();
        let (mut callbacks, mut last_callback) = (0, opened);
        let mut running = false;
        let silence = self.silence_limit();
        // The code of the last buffer that the system did not hand over, while no other came.
        let (mut render_error, mut error_logged) = (0, false);
        let mut check_format_at: Option<Instant> = None;
        // The audio goes on during this call, so a slow driver is no problem here.
        let mut check: Option<Call<(bool, Option<StreamFormat>)>> = None;
        loop {
            // The fault first: after the end of a file the number of callbacks is final.
            let fault = stats.fault();
            let seen = stats.callbacks.load(Relaxed);
            if seen != callbacks {
                (callbacks, last_callback) = (seen, Instant::now());
                render_error = 0;
                if !running {
                    running = true;
                    self.report_running(format, stats.last_callback());
                }
                if opened.elapsed() > self.timing.healthy {
                    self.failures = 0;
                }
            }
            let error = stats.render_error.swap(0, Relaxed);
            if error != 0 {
                render_error = error;
                if !std::mem::replace(&mut error_logged, true) {
                    let code = os_status(error);
                    tracing::warn!(%code, "the audio system did not hand over a buffer");
                }
            }
            let name = self.display_name();
            // The worker still has to read the end of a file.
            if fault == Some(Fault::Ended) {
                if worker.is_finished() {
                    return Exit::Ended;
                }
            } else if let Some(fault) = fault {
                let (failure, kind, reason) = match fault {
                    Fault::Invalidated => (
                        Failure::Invalidated,
                        DeviceFailure::NoAudio,
                        format!("the format of {name} changed"),
                    ),
                    Fault::Failed => (
                        Failure::Lost,
                        DeviceFailure::NoAudio,
                        format!("{name} reported an error"),
                    ),
                    _ => (
                        Failure::Lost,
                        DeviceFailure::NotConnected,
                        format!("{name} was disconnected"),
                    ),
                };
                let failure = if running { failure } else { Failure::NeverRan };
                return Exit::Failed(failure, kind, reason);
            } else if worker.is_finished() {
                // A file may have ended after the first look at the fault.
                if stats.fault() == Some(Fault::Ended) {
                    return Exit::Ended;
                }
                let reason = "audio processing stopped".into();
                return Exit::Failed(Failure::Lost, DeviceFailure::NoAudio, reason);
            } else if !lossless
                && last_callback.elapsed() > if running { self.timing.stall } else { silence }
            {
                let failure = if running {
                    Failure::Lost
                } else {
                    self.mute_streams += 1;
                    Failure::NeverRan
                };
                let mut reason = no_audio(&name);
                if render_error != 0 {
                    reason += &format!(" ({})", os_status(render_error));
                }
                return Exit::Failed(failure, DeviceFailure::NoAudio, reason);
            }
            if !running {
                self.check_grace(Instant::now());
            }
            if stats.check_format.swap(false, AcqRel) {
                check_format_at = Some(Instant::now() + self.timing.settle);
            }
            if running && check.is_none() && check_format_at.is_some_and(|at| Instant::now() >= at)
            {
                check_format_at = None;
                // Nothing else tells when only the number of channels changes. A stream that does not
                // run yet is checked when it does.
                let device = self.open_id.clone().unwrap_or_else(|| self.device.clone());
                check = Some(self.ask_about(device, |opener, device, name, shared| {
                    opener.probe(device, name, shared)
                }));
            }
            match check.as_ref().map(Call::poll) {
                None | Some(Poll::Waiting) => {}
                Some(Poll::Done((shared, now))) => {
                    check = None;
                    if shared {
                        self.set_shared(true);
                    }
                    if now.is_some_and(|now| now != format) {
                        let reason = format!("the format of {name} changed");
                        let kind = DeviceFailure::NoAudio;
                        return Exit::Failed(Failure::Invalidated, kind, reason);
                    }
                }
                Some(Poll::Crashed) => {
                    check = None;
                    self.replace_driver();
                }
            }
            overruns.report(self, false);

            let poll = if running {
                self.timing.poll
            } else {
                self.timing.poll / 5
            };
            match self.commands.recv_timeout(poll) {
                Ok(command) => match self.handle(command) {
                    Handled::Done => {}
                    // After a start too: it can take back that the name is shared.
                    Handled::RetryNow | Handled::DevicesChanged => {
                        check_format_at = Some(Instant::now() + self.timing.settle);
                    }
                    Handled::Leave(next) => return Exit::Leave(next),
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Exit::Leave(Next::Quit(None)),
            }
        }
    }

    /// How long a stream may take for its first audio: 10, 20, then 30 s, or 3, 6, 10, 20, then 30 s
    /// for a device that had run. With a fixed time, a device that always needs longer would be closed
    /// again and again and never run.
    fn silence_limit(&self) -> Duration {
        let Timing { first, stall, .. } = self.timing;
        let mut limit = if self.is_first() { first } else { stall };
        for _ in 0..self.mute_streams.min(16) {
            limit = if limit < first {
                (limit * 2).min(first)
            } else {
                (limit + first).min(first * 3)
            };
        }
        limit
    }

    /// `first` is the time of the first audio.
    fn report_running(&mut self, format: StreamFormat, first: Duration) {
        tracing::info!(
            device = self.display_name(),
            rate = format.sample_rate,
            channels = format.channels,
            "audio input is running"
        );
        self.reason = None;
        self.failure = None;
        self.attempt = None;
        self.slow = false;
        self.mute_streams = 0;
        self.publish(CaptureState::Running, None, Some(format));
        if self.last_format.is_some_and(|last| last != format) {
            (self.parts.events)(CaptureEvent::FormatChanged {
                sample_rate_hz: format.sample_rate,
                channels: format.channels,
            });
        }
        self.last_format = Some(format);
        let Some(outage) = self.outage.take() else {
            return;
        };
        let missed_ms = u64::try_from(outage.length(first).as_millis()).unwrap_or(u64::MAX);
        if outage.reported {
            (self.parts.events)(CaptureEvent::DeviceRecovered {
                device_name: self.display_name(),
                missed_ms,
            });
        } else if outage.had_audio && missed_ms > 0 {
            (self.parts.events)(CaptureEvent::AudioLost {
                cause: LossCause::Reopened,
                lost_ms: u32::try_from(missed_ms).unwrap_or(u32::MAX),
                at: outage.at,
            });
        }
    }

    /// There is no audio now. `stats` belongs to the stream that is over.
    fn fail(
        &mut self,
        failure: Failure,
        kind: DeviceFailure,
        reason: String,
        stats: Option<&StreamStats>,
    ) {
        tracing::warn!(device = %self.device, %reason, "audio input is not running");
        self.reason = Some(reason.clone());
        self.failure = Some(kind);
        self.attempt = None;
        self.slow = false;
        let last = stats.map(StreamStats::give_up);
        if let Some(since) = last
            && failure != Failure::NeverRan
        {
            let silent = clock::steady().saturating_sub(since);
            self.outage = Some(Outage {
                since,
                at: Utc::now() - TimeDelta::from_std(silent).unwrap_or_default(),
                had_audio: true,
                reported: false,
                grace: Instant::now(),
            });
        }
        let had_audio = self.outage.as_ref().is_some_and(|o| o.had_audio);
        if failure == Failure::Lost || failure == Failure::NeverRan && had_audio {
            self.report_loss(&reason);
        }
        self.publish(CaptureState::Reconnecting, Some(reason), None);
    }

    /// A device that does not come up after the start is lost too. Before that it can be slow.
    fn check_grace(&mut self, now: Instant) {
        let Some(outage) = &self.outage else { return };
        if outage.reported || outage.had_audio {
            return;
        }
        let over = now >= outage.grace;
        let attempt = self
            .attempt
            .as_ref()
            .map(|attempt| (attempt.open, attempt.since.elapsed() >= self.timing.slow));
        if over {
            if let Some((true, _)) = attempt {
                self.failure = Some(DeviceFailure::NoAudio);
                self.reason = Some(no_audio(&self.display_name()));
            }
            self.slow = false;
            let reason = self.reason.clone().unwrap_or_else(|| self.slow_reason());
            self.report_loss(&reason);
            self.publish(CaptureState::Reconnecting, Some(reason), None);
        } else if let Some((_, true)) = attempt
            && !self.slow
        {
            tracing::info!(device = %self.device, "the audio device takes long to open");
            // What went wrong before is over.
            self.failure = None;
            self.reason = Some(self.slow_reason());
            self.slow = true;
            let state = self
                .sent
                .as_ref()
                .map_or(CaptureState::Starting, |sent| sent.state);
            self.publish(state, self.reason.clone(), None);
        }
    }

    fn slow_reason(&self) -> String {
        format!("{} takes long to open", self.display_name())
    }

    /// Sends `DeviceLost` once for each outage. The status that follows has the same reason.
    fn report_loss(&mut self, reason: &str) {
        let device_name = self.display_name();
        let failure = self.failure();
        if let Some(outage) = self.outage.as_mut().filter(|outage| !outage.reported) {
            outage.reported = true;
            (self.parts.events)(CaptureEvent::DeviceLost {
                device_name,
                failure: failure.unwrap_or(DeviceFailure::CannotOpen),
                reason: reason.to_owned(),
            });
        }
    }

    fn failure(&self) -> Option<DeviceFailure> {
        if self.stuck {
            Some(DeviceFailure::DriverStuck)
        } else {
            self.failure
        }
    }

    fn display_name(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.device.clone())
    }

    fn publish(&mut self, state: CaptureState, reason: Option<String>, open: Option<StreamFormat>) {
        let device = match &self.open_id {
            Some(id) if open.is_some() => id.clone(),
            _ => self.device.clone(),
        };
        self.send(CaptureStatus {
            state,
            device: Some(device),
            device_name: self.name.clone(),
            device_name_shared: self.name_shared,
            sample_rate_hz: open.map(|f| f.sample_rate),
            device_channels: open.map(|f| f.channels),
            since: None,
            failure: self
                .failure()
                .filter(|_| state == CaptureState::Reconnecting),
            slow: self.slow && !matches!(state, CaptureState::Running | CaptureState::Stopped),
            reason,
            driver_stuck: self.stuck,
        });
    }

    fn send(&mut self, status: CaptureStatus) {
        let status = self.shared.store(status);
        if self.sent.as_ref() != Some(&status) {
            self.sent = Some(status.clone());
            (self.parts.events)(CaptureEvent::State(status));
        }
    }
}

fn no_audio(name: &str) -> String {
    format!("{name} sends no audio")
}

fn acknowledge(ack: Option<SyncSender<()>>) {
    if let Some(ack) = ack {
        let _ = ack.try_send(());
    }
}

/// Turns the counter of the callback into events. The supervisor does it and not the worker,
/// because a full ring often means that the worker does not run.
struct Overruns {
    stats: Arc<StreamStats>,
    rate: u32,
    /// Lost frames that were seen.
    counted: u64,
    sum: LossSum,
}

impl Overruns {
    fn new(format: StreamFormat, stats: Arc<StreamStats>, every: Duration) -> Self {
        Self {
            stats,
            rate: format.sample_rate,
            counted: 0,
            sum: LossSum::new(LossCause::Overrun, every),
        }
    }

    fn report(&mut self, supervisor: &Supervisor, last: bool) {
        let lost = self.stats.frames_dropped.load(Relaxed);
        if lost > self.counted {
            supervisor.parts.meters.add_lost_frames(lost - self.counted);
            // The difference of two totals, so that nothing is lost by rounding.
            let new = micros(lost, self.rate) - micros(self.counted, self.rate);
            let length = TimeDelta::microseconds(i64::try_from(new).unwrap_or(0));
            self.sum.add(new, Utc::now() - length);
            self.counted = lost;
        }
        self.sum.report(&supervisor.parts.events, last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AudioCapture,
        ring::{RtSink, rt_ring},
        stream::OpenError,
        test_util::channel,
    };
    use opencomm_core::{
        frames::{AudioBlock, FrameMessage, FrameReceiver, frame_channel},
        levels::Meters,
        traits::CaptureControl,
    };
    use std::sync::mpsc;

    const FORMAT: StreamFormat = StreamFormat {
        sample_rate: 48_000,
        channels: 2,
    };
    const DVS: &str = "Dante Virtual Soundcard";

    /// The device end of a stream that the test controls.
    struct FakeStream {
        sink: RtSink,
        stats: Arc<StreamStats>,
        closed: Receiver<()>,
    }

    /// Something that hangs until the test lets it go.
    #[derive(Clone, Default)]
    struct Gate(Arc<Mutex<()>>);

    impl Gate {
        fn shut(&self) -> std::sync::MutexGuard<'_, ()> {
            self.0.lock().unwrap()
        }

        fn pass(&self) {
            drop(self.0.lock().unwrap_or_else(PoisonError::into_inner));
        }
    }

    struct FakeGuard {
        close: Gate,
        _closed: Sender<()>,
    }

    impl Drop for FakeGuard {
        fn drop(&mut self) {
            self.close.pass();
        }
    }

    impl FakeStream {
        fn play(&mut self, frames: usize) {
            self.sink.push(&vec![0.25f32; frames * 2], |s| s);
        }
    }

    /// Opens what the test queued. An empty queue means that the device is missing.
    #[derive(Clone, Default)]
    struct FakeOpener {
        queue: Arc<Mutex<Vec<StreamFormat>>>,
        opened: Arc<Mutex<Vec<FakeStream>>>,
        attempts: Arc<Mutex<Vec<(String, Instant)>>>,
        probed: Arc<Mutex<Option<StreamFormat>>>,
        /// Why the device does not open.
        error: Arc<Mutex<Option<OpenError>>>,
        names: Arc<Mutex<Vec<Option<String>>>>,
        /// The id that the device has now. Without one it is made from the request.
        id: Arc<Mutex<Option<String>>>,
        /// Two inputs with its name are connected.
        shared: Arc<std::sync::atomic::AtomicBool>,
        /// Whether only the id counted, for each attempt.
        by_id_only: Arc<Mutex<Vec<bool>>>,
        opening: Gate,
        closing: Gate,
    }

    impl Opener for FakeOpener {
        fn open(
            &mut self,
            device: &str,
            name: Option<&str>,
            name_shared: bool,
        ) -> Result<OpenStream, OpenError> {
            self.by_id_only.lock().unwrap().push(name_shared);
            self.names.lock().unwrap().push(name.map(str::to_owned));
            self.attempts
                .lock()
                .unwrap()
                .push((device.into(), Instant::now()));
            if let Some(error) = self.error.lock().unwrap().clone() {
                return Err(error);
            }
            let format = self
                .queue
                .lock()
                .unwrap()
                .pop()
                .ok_or_else(|| OpenError::NotFound(device.into()))?;
            self.opening.pass();
            let (sink, reader, stats) = rt_ring(format.channels, 4_800);
            let (_closed, closed) = mpsc::channel::<()>();
            let guard = FakeGuard {
                close: self.closing.clone(),
                _closed,
            };
            let id = self.id.lock().unwrap().clone();
            self.opened.lock().unwrap().push(FakeStream {
                sink,
                stats: stats.clone(),
                closed,
            });
            Ok(OpenStream {
                format,
                id: id.unwrap_or_else(|| format!("fake:{device}")),
                name: name.unwrap_or(device).into(),
                started_at: Utc::now(),
                reader,
                stats,
                lossless: false,
                guard: Box::new(guard),
            })
        }

        fn probe(&mut self, _: &str, _: Option<&str>, _: bool) -> Option<StreamFormat> {
            *self.probed.lock().unwrap()
        }

        fn shares_name(&mut self, _: &str, _: Option<&str>) -> bool {
            self.shared.load(Relaxed)
        }
    }

    struct Rig {
        capture: AudioCapture,
        opener: FakeOpener,
        events: Receiver<CaptureEvent>,
        frames: FrameReceiver,
        meters: Arc<Meters>,
    }

    fn timing() -> Timing {
        let ms = Duration::from_millis;
        Timing {
            first_retry: ms(40),
            max_retry: ms(100),
            stall: ms(1000),
            healthy: Duration::from_secs(60),
            settle: ms(10),
            loss_report: ms(200),
            poll: ms(5),
            first: ms(2000),
            // Late, so that a busy machine does not add this notice where a test expects another.
            slow: ms(1500),
            driver: ms(400),
            close: ms(300),
        }
    }

    /// For a start that is slow. More than two seconds lie between that notice and the loss, so the
    /// notice comes also on a machine that holds a thread for so long.
    fn slow_start() -> Timing {
        Timing {
            first: Duration::from_millis(2500),
            slow: Duration::from_millis(100),
            ..timing()
        }
    }

    /// A device that had run may be silent for this time, although the test is held.
    fn long_stall() -> Timing {
        Timing {
            stall: Duration::from_secs(3),
            ..timing()
        }
    }

    fn rig() -> Rig {
        rig_with(timing())
    }

    fn rig_with(timing: Timing) -> Rig {
        let (tx, events) = mpsc::channel();
        let (sink, frames) = frame_channel(1000);
        let meters = Arc::new(Meters::new());
        let opener = FakeOpener::default();
        let factory = opener.clone();
        let capture = AudioCapture::with_opener(
            Arc::new(move || Box::new(factory.clone())),
            CaptureParts {
                sink: Arc::new(sink),
                meters: meters.clone(),
                events: Arc::new(move |event| {
                    let _ = tx.send(event);
                }),
                thread_init: Arc::new(|| {}),
            },
            timing,
        );
        Rig {
            capture,
            opener,
            events,
            frames,
            meters,
        }
    }

    impl Rig {
        fn device_is_there(&self) {
            self.opener.queue.lock().unwrap().push(FORMAT);
        }

        fn start(&self, device: &str, channels: &[u16]) {
            self.capture.start(CaptureRequest {
                device: device.into(),
                device_name: None,
                device_name_shared: false,
                channels: channels.iter().map(|&n| channel(n)).collect(),
            });
        }

        fn stream(&self) -> FakeStream {
            for _ in 0..500 {
                if let Some(stream) = self.opener.opened.lock().unwrap().pop() {
                    return stream;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("no stream was opened");
        }

        /// The driver closed the stream. Its loss is told before that.
        fn is_closed(&self, stream: &FakeStream) -> bool {
            let end = stream.closed.recv_timeout(Duration::from_secs(5));
            end == Err(RecvTimeoutError::Disconnected)
        }

        /// Waits for a state that `wanted` accepts and returns all events before it too.
        fn until(&self, wanted: impl Fn(&CaptureStatus) -> bool) -> Vec<CaptureEvent> {
            let mut events = vec![];
            loop {
                let event = self.event();
                let done = matches!(&event, CaptureEvent::State(status) if wanted(status));
                events.push(event);
                if done {
                    return events;
                }
            }
        }

        fn event(&self) -> CaptureEvent {
            self.events
                .recv_timeout(Duration::from_secs(5))
                .expect("an event")
        }

        fn state(&self) -> CaptureStatus {
            match self.event() {
                CaptureEvent::State(status) => status,
                other => panic!("{other:?} instead of a state"),
            }
        }

        /// Starts and brings the device to `Running`.
        fn running(&self) -> FakeStream {
            self.device_is_there();
            self.start(DVS, &[1]);
            assert_eq!(self.state().state, CaptureState::Starting);
            let mut stream = self.stream();
            stream.play(480);
            assert_eq!(self.state().state, CaptureState::Running);
            stream
        }

        /// Waits for the next block of audio.
        fn block(&self) -> Option<AudioBlock> {
            loop {
                match self.frames.recv_timeout(Duration::from_millis(100)) {
                    Ok(FrameMessage::Block(block)) => return Some(block),
                    Ok(_) => {}
                    Err(_) => return None,
                }
            }
        }

        fn frames(&self) -> Vec<FrameMessage> {
            std::iter::from_fn(|| self.frames.try_recv().ok()).collect()
        }
    }

    #[test]
    fn a_missing_device_is_retried_with_growing_delays_and_never_replaced() {
        let rig = rig();
        rig.start(DVS, &[1]);
        assert!(rig.capture.status().state.is_active());
        assert_eq!(rig.state().state, CaptureState::Starting);
        let waiting = rig.state();
        assert_eq!(waiting.state, CaptureState::Reconnecting);
        assert_eq!(waiting.device.as_deref(), Some(DVS));
        assert_eq!(
            waiting.reason.as_deref(),
            Some("Dante Virtual Soundcard is not available")
        );
        for _ in 0..500 {
            if rig.opener.attempts.lock().unwrap().len() >= 4 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        rig.device_is_there();
        let mut stream = rig.stream();
        stream.play(480);
        // The same reason again gives no new event, and a device that never ran was not lost.
        let running = rig.state();
        assert_eq!(running.state, CaptureState::Running);
        assert_eq!(
            running.device.as_deref(),
            Some("fake:Dante Virtual Soundcard")
        );
        assert_eq!(running.device_name.as_deref(), Some(DVS));
        assert_eq!(running.sample_rate_hz, Some(48_000));
        assert_eq!(running.device_channels, Some(2));
        assert_eq!(rig.capture.status(), running);

        let attempts = rig.opener.attempts.lock().unwrap();
        assert!(attempts.iter().all(|(device, _)| device == DVS));
        let gaps: Vec<_> = attempts.windows(2).map(|w| w[1].1 - w[0].1).collect();
        for (gap, least) in gaps.iter().zip([40, 80, 100, 100]) {
            assert!(*gap >= Duration::from_millis(least), "{gaps:?}");
        }
        assert!(gaps.len() >= 3);
    }

    #[test]
    fn an_unplugged_device_is_lost_and_recovered() {
        let rig = rig();
        let stream = rig.running();
        stream.stats.set_fault(Fault::Disconnected);
        stream.stats.set_fault(Fault::Failed);
        assert_eq!(
            rig.event(),
            CaptureEvent::DeviceLost {
                device_name: DVS.into(),
                failure: DeviceFailure::NotConnected,
                reason: "Dante Virtual Soundcard was disconnected".into(),
            }
        );
        let waiting = rig.state();
        assert_eq!(waiting.failure, Some(DeviceFailure::NotConnected));
        assert_eq!(waiting.state, CaptureState::Reconnecting);
        assert_eq!(waiting.sample_rate_hz, None);
        assert!(rig.is_closed(&stream));
        assert_eq!(
            rig.state().reason.as_deref(),
            Some("Dante Virtual Soundcard is not available")
        );
        // The old stream ended completely before the next attempt.
        assert_eq!(rig.meters.channels(), 0);

        rig.device_is_there();
        let mut again = rig.stream();
        again.play(480);
        assert_eq!(rig.state().state, CaptureState::Running);
        assert!(matches!(
            rig.event(),
            CaptureEvent::DeviceRecovered { missed_ms, .. } if missed_ms >= 40
        ));
        rig.capture.stop();

        let ids: Vec<_> = rig
            .frames()
            .into_iter()
            .filter_map(|m| match m {
                FrameMessage::StreamStarted { stream, .. } => Some((stream.0, "start")),
                FrameMessage::StreamEnded { stream } => Some((stream.0, "end")),
                FrameMessage::Block(_) => None,
            })
            .collect();
        assert_eq!(ids, [(1, "start"), (1, "end"), (2, "start"), (2, "end")]);
    }

    #[test]
    fn a_new_sample_rate_reopens_without_reporting_a_lost_device() {
        let rig = rig();
        let stream = rig.running();
        let faster = StreamFormat {
            sample_rate: 96_000,
            ..FORMAT
        };
        rig.opener.queue.lock().unwrap().push(faster);
        stream.stats.set_fault(Fault::Invalidated);
        assert_eq!(rig.state().state, CaptureState::Reconnecting);
        let mut stream = rig.stream();
        stream.play(960);
        assert_eq!(rig.state().sample_rate_hz, Some(96_000));
        assert_eq!(
            rig.event(),
            CaptureEvent::FormatChanged {
                sample_rate_hz: 96_000,
                channels: 2
            }
        );
        // The time without audio is told even though the device was never lost.
        assert!(matches!(
            rig.event(),
            CaptureEvent::AudioLost { cause: LossCause::Reopened, lost_ms, .. } if lost_ms >= 40
        ));
        // Now it changes again and does not come back.
        stream.stats.set_fault(Fault::Invalidated);
        assert_eq!(rig.state().state, CaptureState::Reconnecting);
        assert!(matches!(rig.event(), CaptureEvent::DeviceLost { .. }));
        assert_eq!(rig.state().state, CaptureState::Reconnecting);
    }

    #[test]
    fn a_changed_channel_count_is_noticed_through_the_device_list() {
        let rig = rig_with(long_stall());
        let _stream = rig.running();
        let wider = StreamFormat {
            channels: 8,
            ..FORMAT
        };
        *rig.opener.probed.lock().unwrap() = Some(FORMAT);
        rig.capture.send(Command::DevicesChanged);
        assert!(rig.events.recv_timeout(Duration::from_millis(100)).is_err());
        *rig.opener.probed.lock().unwrap() = Some(wider);
        rig.opener.queue.lock().unwrap().push(wider);
        rig.capture.send(Command::DevicesChanged);
        assert_eq!(rig.state().state, CaptureState::Reconnecting);
        rig.stream().play(480);
        assert_eq!(rig.state().device_channels, Some(8));
    }

    #[test]
    fn a_silent_death_is_found_by_the_watchdog() {
        let rig = rig();
        let stream = rig.running();
        let (failure, reason) = lost(&rig.event());
        assert_eq!(failure, DeviceFailure::NoAudio);
        assert_eq!(reason, "Dante Virtual Soundcard sends no audio");
        let status = rig.state();
        assert_eq!(status.failure, Some(failure));
        assert_eq!(status.reason.as_ref(), Some(&reason));
        drop(stream);
        let _ = rig.state();
        // A device that opens but never sends anything is not "running".
        rig.device_is_there();
        let _mute = rig.stream();
        let status = rig.state();
        assert_eq!(status.state, CaptureState::Reconnecting);
        assert_eq!(
            status.reason.as_deref(),
            Some("Dante Virtual Soundcard sends no audio")
        );
    }

    #[test]
    fn channels_change_without_reopening() {
        let rig = rig_with(long_stall());
        let mut stream = rig.running();
        let first = (0..50).find_map(|_| rig.block());
        assert_eq!(first.map(|b| b.channel), Some(channel(1)));
        // By id or by name, it is the same device.
        rig.start(DVS, &[2]);
        rig.start("fake:Dante Virtual Soundcard", &[2]);
        rig.capture.set_channels(vec![channel(2), channel(7)]);
        let changed = (0..100).any(|_| {
            stream.play(480);
            rig.block().is_some_and(|b| b.channel == channel(2))
        });
        assert!(changed);
        rig.frames();
        stream.play(4_800);
        rig.capture.stop();
        assert_eq!(rig.state().state, CaptureState::Stopped);
        assert_eq!(rig.opener.attempts.lock().unwrap().len(), 1);
        let channels: Vec<_> = rig
            .frames()
            .into_iter()
            .filter_map(|m| match m {
                FrameMessage::Block(block) => Some(block.channel.number()),
                _ => None,
            })
            .collect();
        assert!(channels.len() >= 10 && channels.iter().all(|&c| c == 2));
    }

    #[test]
    fn another_device_ends_the_old_stream_first() {
        let rig = rig();
        let stream = rig.running();
        rig.device_is_there();
        rig.start("USB", &[]);
        let starting = rig.state();
        assert_eq!(starting.state, CaptureState::Starting);
        assert_eq!(starting.device.as_deref(), Some("USB"));
        assert_eq!(starting.device_name, None);
        assert_eq!(
            stream.closed.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        );
        // Without channels there are meters only.
        rig.stream().play(480);
        assert_eq!(rig.state().device_name.as_deref(), Some("USB"));
        rig.capture.stop();
        let order: Vec<_> = rig
            .frames()
            .into_iter()
            .filter(|m| !matches!(m, FrameMessage::Block(b) if b.stream == StreamId(1)))
            .map(|m| match m {
                FrameMessage::StreamStarted { stream, .. } => (stream.0, "start"),
                FrameMessage::StreamEnded { stream } => (stream.0, "end"),
                FrameMessage::Block(block) => (block.stream.0, "block"),
            })
            .collect();
        assert_eq!(order, [(1, "start"), (1, "end"), (2, "start"), (2, "end")]);
    }

    #[test]
    fn stop_delivers_everything_and_is_final() {
        let rig = rig();
        rig.capture.stop();
        rig.capture.set_channels(vec![channel(1)]);
        assert_eq!(rig.capture.status(), CaptureStatus::default());

        let mut stream = rig.running();
        stream.play(3_840);
        rig.capture.stop();
        // Everything is in the queue when `stop` returns.
        let frames = rig.frames();
        assert!(matches!(
            frames.last(),
            Some(FrameMessage::StreamEnded { .. })
        ));
        let samples: usize = frames
            .iter()
            .filter_map(|m| match m {
                FrameMessage::Block(block) => Some(block.samples.len()),
                _ => None,
            })
            .sum();
        assert!((1_390..=1_440).contains(&samples), "{samples}");
        assert_eq!(rig.state().state, CaptureState::Stopped);
        assert_eq!(rig.capture.status().state, CaptureState::Stopped);
        rig.capture.stop();
        assert!(rig.events.recv_timeout(Duration::from_millis(50)).is_err());

        // It can start again, also while it was waiting for a device.
        drop(rig.running());
        rig.capture.stop();
        rig.start("gone", &[]);
        rig.capture.stop();
        assert_eq!(rig.capture.status().state, CaptureState::Stopped);
    }

    #[test]
    fn overruns_are_summed_up() {
        let rig = rig();
        let mut stream = rig.running();
        for _ in 0..10 {
            stream.play(48_000); // ten times the size of the ring
        }
        let mut total = 0;
        while total < 10_000 {
            match rig.event() {
                CaptureEvent::AudioLost {
                    cause: LossCause::Overrun,
                    lost_ms,
                    ..
                } => total += lost_ms,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(total, 10_000);
        assert_eq!(rig.meters.lost_frames(), 480_000);
        stream.play(480);
        rig.capture.stop();
        let lost: u64 = rig
            .frames()
            .into_iter()
            .filter_map(|m| match m {
                FrameMessage::Block(block) => Some(block.lost_before),
                _ => None,
            })
            .sum();
        assert!((160_000..160_100).contains(&lost), "{lost}");
    }

    fn lost_devices(events: &[CaptureEvent]) -> usize {
        let lost = |e: &&CaptureEvent| matches!(e, CaptureEvent::DeviceLost { .. });
        events.iter().filter(lost).count()
    }

    #[test]
    fn a_loss_is_told_before_a_driver_that_hangs_in_close() {
        let rig = rig();
        let mut stream = rig.running();
        let closing = rig.opener.closing.clone();
        let hang = closing.shut();
        rig.device_is_there();
        let before = Instant::now();
        stream.stats.set_fault(Fault::Disconnected);
        assert!(matches!(rig.event(), CaptureEvent::DeviceLost { .. }));
        assert!(!rig.state().driver_stuck);
        assert!(before.elapsed() < Duration::from_millis(300));

        let stuck = rig.state();
        assert_eq!(stuck.state, CaptureState::Reconnecting);
        assert!(stuck.driver_stuck);
        assert_eq!(stuck.reason.as_deref(), Some(STUCK));
        assert_eq!(rig.capture.status(), stuck);
        // Audio that still comes is not counted beside the outage.
        stream.play(480);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(rig.opener.attempts.lock().unwrap().len(), 1);

        drop(hang);
        let after = rig.state();
        assert!(!after.driver_stuck);
        assert_eq!(after.state, CaptureState::Reconnecting);
        rig.stream().play(480);
        let events = rig.until(|s| s.state == CaptureState::Running);
        assert_eq!(lost_devices(&events), 0);
        assert!(matches!(
            rig.event(),
            CaptureEvent::DeviceRecovered { missed_ms, .. } if missed_ms >= 600
        ));
    }

    #[test]
    fn a_driver_that_hangs_in_open_blocks_neither_stop_nor_another_device() {
        let rig = rig();
        let opening = rig.opener.opening.clone();
        let hang = opening.shut();
        rig.device_is_there();
        rig.start(DVS, &[1]);
        let events = rig.until(|s| s.driver_stuck);
        assert_eq!(lost_devices(&events), 1);
        let told = events
            .iter()
            .find(|e| lost_devices(std::slice::from_ref(*e)) == 1);
        let told = told.map(lost);
        assert_eq!(told, Some((DeviceFailure::DriverStuck, STUCK.to_owned())));

        let before = Instant::now();
        rig.capture.stop();
        assert!(before.elapsed() < Duration::from_millis(200));
        let stopped = rig.state();
        assert_eq!(stopped.state, CaptureState::Stopped);
        assert!(stopped.driver_stuck);

        // The same device waits for the first call; it is not opened a second time.
        rig.device_is_there();
        rig.start(DVS, &[1]);
        rig.until(|s| s.driver_stuck && s.state == CaptureState::Reconnecting);
        assert_eq!(rig.opener.attempts.lock().unwrap().len(), 1);

        // Another one has a driver thread of its own.
        rig.start("USB", &[1]);
        for _ in 0..200 {
            if rig.opener.attempts.lock().unwrap().len() == 2 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rig.opener.attempts.lock().unwrap()[1].0, "USB");
        drop(hang);
        rig.capture.stop();
        assert_eq!(rig.capture.status().state, CaptureState::Stopped);
        // Streams that opened too late are closed again.
        thread::sleep(Duration::from_millis(100));
        for stream in rig.opener.opened.lock().unwrap().iter() {
            assert!(rig.is_closed(stream));
        }
    }

    #[test]
    fn stop_leaves_a_driver_that_hangs_in_close() {
        let rig = rig();
        let _stream = rig.running();
        let closing = rig.opener.closing.clone();
        let hang = closing.shut();
        let before = Instant::now();
        rig.capture.stop();
        // `stop` itself gives up after 2 s.
        assert!(before.elapsed() < Duration::from_millis(1700));
        let stopped = rig.state();
        assert_eq!(stopped.state, CaptureState::Stopped);
        assert!(stopped.driver_stuck);
        assert!(matches!(
            rig.frames().last(),
            Some(FrameMessage::StreamEnded { .. })
        ));
        drop(hang);
        let free = rig.state();
        assert_eq!(free.state, CaptureState::Stopped);
        assert!(!free.driver_stuck);
    }

    #[test]
    fn a_device_that_never_came_is_lost_after_the_grace_time() {
        let rig = rig();
        let before = Instant::now();
        rig.start(DVS, &[1]);
        let lost = loop {
            if let CaptureEvent::DeviceLost { device_name, .. } = rig.event() {
                break device_name;
            }
        };
        assert_eq!(lost, DVS);
        let waited = before.elapsed();
        assert!(waited >= Duration::from_millis(2000), "{waited:?}");
        assert!(waited < Duration::from_millis(3000), "{waited:?}");
        rig.device_is_there();
        rig.stream().play(480);
        let events = rig.until(|s| s.state == CaptureState::Running);
        assert_eq!(lost_devices(&events), 0);
        assert!(matches!(
            rig.event(),
            CaptureEvent::DeviceRecovered { missed_ms, .. } if missed_ms >= 2000
        ));
    }

    /// The kind and the reason of a `DeviceLost`.
    fn lost(event: &CaptureEvent) -> (DeviceFailure, String) {
        match event {
            CaptureEvent::DeviceLost {
                failure, reason, ..
            } => (*failure, reason.clone()),
            other => panic!("{other:?} instead of a lost device"),
        }
    }

    fn is_slow(event: &CaptureEvent) -> bool {
        matches!(event, CaptureEvent::State(status) if status.slow)
    }

    /// A Bluetooth headset or a network driver can need seconds.
    #[test]
    fn a_first_buffer_that_comes_late_is_slow_and_not_lost() {
        let rig = rig_with(slow_start());
        rig.device_is_there();
        rig.start(DVS, &[1]);
        let mut stream = rig.stream();
        let opened = Instant::now();
        let events = rig.until(|s| s.slow);
        assert_eq!(lost_devices(&events), 0);
        let slow = rig.capture.status();
        assert_eq!(slow.state, CaptureState::Starting);
        assert_eq!((slow.failure, slow.driver_stuck), (None, false));
        assert!(slow.reason.is_some());
        // Longer than a device that had run may be silent.
        thread::sleep(Duration::from_millis(1300).saturating_sub(opened.elapsed()));
        stream.play(480);
        let running = rig.state();
        assert_eq!(running.state, CaptureState::Running);
        assert!(!running.slow && running.reason.is_none());
        assert!(rig.events.recv_timeout(Duration::from_millis(50)).is_err());
        assert_eq!(rig.opener.attempts.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_driver_that_opens_slowly_is_not_stuck() {
        let rig = rig_with(slow_start());
        let opening = rig.opener.opening.clone();
        let hang = opening.shut();
        rig.device_is_there();
        rig.start(DVS, &[1]);
        let mut events = rig.until(|s| s.slow);
        // With the wait for the notice, more than twice the time that a call may take later.
        thread::sleep(Duration::from_millis(900));
        drop(hang);
        let mut stream = rig.stream();
        stream.play(480);
        events.extend(rig.until(|s| s.state == CaptureState::Running));
        assert_eq!(lost_devices(&events), 0);
        assert_eq!(events.iter().filter(|e| is_slow(e)).count(), 1);
        let stuck = |e: &CaptureEvent| matches!(e, CaptureEvent::State(s) if s.driver_stuck);
        assert!(!events.iter().any(stuck));
        assert!(rig.events.recv_timeout(Duration::from_millis(50)).is_err());
    }

    #[test]
    fn a_device_that_opens_and_stays_silent_is_lost_once() {
        let rig = rig_with(slow_start());
        rig.device_is_there();
        let before = Instant::now();
        rig.start(DVS, &[1]);
        let stream = rig.stream();
        let mut events = rig.until(|s| s.state == CaptureState::Reconnecting);
        assert!(before.elapsed() >= Duration::from_millis(2500));
        assert_eq!(events.iter().filter(|e| is_slow(e)).count(), 1);
        let Some(CaptureEvent::State(status)) = events.last().cloned() else {
            panic!("{events:?}");
        };
        assert_eq!(status.failure, Some(DeviceFailure::NoAudio));
        assert!(!status.slow && !status.driver_stuck);
        // The grace time and that of the stream end together. When the supervisor sees both ends at
        // once, it tells the loss after this status, but before the next try, which finds no device.
        events.extend(rig.until(|s| s.failure == Some(DeviceFailure::NotConnected)));
        assert_eq!(lost_devices(&events), 1);
        let told = events
            .iter()
            .find(|e| lost_devices(std::slice::from_ref(*e)) == 1);
        let told = told.map(lost);
        assert_eq!(
            told,
            Some((DeviceFailure::NoAudio, status.reason.unwrap_or_default()))
        );
        assert!(rig.is_closed(&stream));
    }

    /// A driver that needs 15 s where a try ends after 10 s.
    #[test]
    fn a_device_that_always_needs_longer_runs_at_the_second_try() {
        let ms = Duration::from_millis;
        let rig = rig_with(Timing {
            first: ms(1400),
            slow: ms(100),
            ..timing()
        });
        for _ in 0..2 {
            rig.device_is_there();
        }
        let start = Instant::now();
        rig.start(DVS, &[1]);
        let first = rig.stream();
        assert!(rig.is_closed(&first));
        assert!(start.elapsed() >= ms(1400));
        let mut second = rig.stream();
        thread::sleep(ms(1600));
        second.play(480);
        let events = rig.until(|s| s.state == CaptureState::Running);
        // The reports are those of a device that never starts.
        assert_eq!(events.iter().filter(|e| is_slow(e)).count(), 1);
        assert_eq!(lost_devices(&events), 1);
        assert!(matches!(rig.event(), CaptureEvent::DeviceRecovered { .. }));
        assert_eq!(rig.opener.attempts.lock().unwrap().len(), 2);

        // A new start begins with the short time again.
        rig.capture.stop();
        rig.device_is_there();
        rig.start(DVS, &[1]);
        let mute = rig.stream();
        let opened = Instant::now();
        assert!(rig.is_closed(&mute));
        assert!(opened.elapsed() < ms(2400), "{:?}", opened.elapsed());
    }

    #[test]
    fn the_time_for_the_first_audio_grows_to_30_s() {
        let opener = FakeOpener::default();
        let opener: OpenerFactory = Arc::new(move || Box::new(opener.clone()));
        let parts = CaptureParts {
            sink: Arc::new(frame_channel(1).0),
            meters: Arc::default(),
            events: Arc::new(|_| {}),
            thread_init: Arc::new(|| {}),
        };
        let (_commands, queue) = mpsc::channel();
        let shared = Arc::default();
        let mut supervisor = Supervisor::new(opener, parts, Timing::default(), shared, queue);
        for (had_audio, expected) in [
            (false, [10, 20, 30, 30, 30, 30]),
            (true, [3, 6, 10, 20, 30, 30]),
        ] {
            supervisor.outage = Some(Outage {
                since: Duration::ZERO,
                at: Utc::now(),
                had_audio,
                reported: false,
                grace: Instant::now(),
            });
            let limits = [0, 1, 2, 3, 4, u32::MAX].map(|silent| {
                supervisor.mute_streams = silent;
                supervisor.silence_limit().as_secs()
            });
            assert_eq!(limits, expected);
        }
    }

    #[test]
    fn a_device_that_comes_back_slowly_gets_more_time_with_each_attempt() {
        let rig = rig_with(Timing {
            stall: Duration::from_millis(1500),
            first: Duration::from_millis(3000),
            ..timing()
        });
        let stream = rig.running();
        for _ in 0..2 {
            rig.device_is_there();
        }
        stream.stats.set_fault(Fault::Disconnected);
        let mute = rig.stream();
        assert!(rig.is_closed(&mute));
        let mut late = rig.stream();
        // The first one was closed after 1.5 s.
        thread::sleep(Duration::from_millis(1700));
        late.play(480);
        let events = rig.until(|s| s.state == CaptureState::Running);
        assert_eq!(lost_devices(&events), 1);
        assert!(!events.iter().any(is_slow));
    }

    #[test]
    fn a_device_that_does_not_open_is_not_called_missing() {
        let rig = rig();
        let refuse = |error| *rig.opener.error.lock().unwrap() = Some(error);
        let has = |failure| move |s: &CaptureStatus| s.failure == Some(failure);
        rig.start(DVS, &[1]);
        rig.until(has(DeviceFailure::NotConnected));
        let failed = OpenError::Failed("cannot start: error -10875".into());
        for (error, failure) in [
            (OpenError::Ambiguous("Rio".into()), DeviceFailure::Ambiguous),
            (OpenError::InUse("busy".into()), DeviceFailure::InUse),
            (failed, DeviceFailure::CannotOpen),
            (OpenError::PermissionDenied, DeviceFailure::CannotOpen),
        ] {
            refuse(error.clone());
            rig.until(|s| s.failure == Some(failure) && s.reason == Some(error.to_string()));
        }
        let event = loop {
            let event = rig.event();
            if lost_devices(std::slice::from_ref(&event)) == 1 {
                break event;
            }
        };
        let reason = OpenError::PermissionDenied.to_string();
        assert_eq!(lost(&event), (DeviceFailure::CannotOpen, reason));
        // Then somebody unplugs it.
        refuse(OpenError::NotFound(DVS.into()));
        rig.until(has(DeviceFailure::NotConnected));
    }

    #[test]
    fn the_code_of_a_render_error_is_part_of_the_reason() {
        let rig = rig();
        let mut stream = rig.running();
        // An error between good buffers does not explain a silence later.
        stream.stats.render_error.store(-1, Relaxed);
        thread::sleep(Duration::from_millis(50));
        stream.play(480);
        let (_, reason) = lost(&rig.event());
        assert_eq!(reason, "Dante Virtual Soundcard sends no audio");
        assert!(rig.is_closed(&stream));

        rig.device_is_there();
        let mute = rig.stream();
        mute.stats.render_error.store(-10_874, Relaxed);
        rig.until(|s| {
            s.reason.as_deref() == Some("Dante Virtual Soundcard sends no audio (error -10874)")
        });
    }

    #[test]
    fn a_change_before_the_first_audio_is_checked_later() {
        let rig = rig();
        rig.device_is_there();
        rig.start(DVS, &[1]);
        let mut stream = rig.stream();
        let wider = StreamFormat {
            channels: 8,
            ..FORMAT
        };
        *rig.opener.probed.lock().unwrap() = Some(wider);
        stream.stats.check_format.store(true, Release);
        thread::sleep(Duration::from_millis(100));
        rig.opener.queue.lock().unwrap().push(wider);
        stream.play(480);
        rig.until(|s| s.state == CaptureState::Running);
        // At once, and not because the stream is silent.
        let reason = rig.state().reason;
        assert_eq!(
            reason.as_deref(),
            Some("the format of Dante Virtual Soundcard changed")
        );
        rig.stream().play(480);
        rig.until(|s| s.device_channels == Some(8));
    }

    #[test]
    fn a_device_that_comes_back_with_another_id_is_the_same_device() {
        let rig = rig_with(long_stall());
        let id = |id: &str| *rig.opener.id.lock().unwrap() = Some(id.into());
        let start = |device: &str| {
            rig.capture.start(CaptureRequest {
                device: device.into(),
                device_name: Some("Rio".into()),
                device_name_shared: false,
                channels: vec![channel(1)],
            });
        };
        id("port-1");
        rig.device_is_there();
        start("port-1");
        let mut stream = rig.stream();
        stream.play(480);
        rig.until(|s| s.state == CaptureState::Running);
        stream.stats.set_fault(Fault::Disconnected);
        assert!(matches!(rig.event(), CaptureEvent::DeviceLost { .. }));

        id("port-2");
        rig.device_is_there();
        let mut stream = rig.stream();
        stream.play(480);
        let running = rig.until(|s| s.state == CaptureState::Running);
        let Some(CaptureEvent::State(running)) = running.last() else {
            panic!("{running:?}");
        };
        assert_eq!(running.device.as_deref(), Some("port-2"));
        assert_eq!(running.device_name.as_deref(), Some("Rio"));
        let names = rig.opener.names.lock().unwrap().clone();
        assert!(names.iter().all(|name| name.as_deref() == Some("Rio")));

        // The configuration follows, and later somebody asks with the old id: no restart.
        let attempts = rig.opener.attempts.lock().unwrap().len();
        start("port-2");
        start("port-1");
        thread::sleep(Duration::from_millis(100));
        assert_eq!(rig.opener.attempts.lock().unwrap().len(), attempts);
        assert_eq!(rig.capture.status().state, CaptureState::Running);
    }

    /// The device was found by its name under a new id, and then a second one came. From then on the
    /// new id counts, and the old one can be that second device.
    #[test]
    fn after_two_inputs_with_one_name_only_the_open_id_counts() {
        let rig = rig();
        let id = |id: &str| *rig.opener.id.lock().unwrap() = Some(id.into());
        let start = |device: &str, shared: bool| {
            rig.capture.start(CaptureRequest {
                device: device.into(),
                device_name: Some("Rio".into()),
                device_name_shared: shared,
                channels: vec![channel(1)],
            });
        };
        let attempts = || rig.opener.attempts.lock().unwrap().len();
        id("port-2");
        rig.device_is_there();
        start("port-1", false);
        let mut stream = rig.stream();
        stream.play(480);
        let events = rig.until(|s| s.state == CaptureState::Running);
        assert!(events.iter().all(
            |event| !matches!(event, CaptureEvent::State(status) if status.device_name_shared)
        ));
        assert_eq!(*rig.opener.by_id_only.lock().unwrap(), [false]);

        // A second one is plugged in while the first one runs. Nothing is opened again for it, and not
        // when the configuration has the mark either.
        rig.opener.shared.store(true, Relaxed);
        rig.capture.send(Command::DevicesChanged);
        let status = rig.state();
        assert!(status.device_name_shared, "{status:?}");
        assert_eq!(status.state, CaptureState::Running);
        assert_eq!(status.device.as_deref(), Some("port-2"));
        start("port-2", true);
        start("port-2", false);
        assert!(!rig.state().device_name_shared, "a new choice");
        assert!(rig.state().device_name_shared, "both are still there");
        assert_eq!(attempts(), 1);

        // The first one is pulled out: the driver is asked for its id only, although one is left.
        rig.opener.shared.store(false, Relaxed);
        stream.stats.set_fault(Fault::Disconnected);
        rig.until(|s| s.failure == Some(DeviceFailure::NotConnected));
        while attempts() < 4 {
            thread::sleep(Duration::from_millis(5));
        }
        for (device, _) in &rig.opener.attempts.lock().unwrap()[1..] {
            assert_eq!(device, "port-2");
        }
        assert!(
            rig.opener.by_id_only.lock().unwrap()[1..]
                .iter()
                .all(|x| *x)
        );
        assert!(rig.capture.status().device_name_shared);

        // The user chooses the one that is left, which has the first id now.
        let last = || {
            rig.opener
                .attempts
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .0
                .clone()
        };
        start("port-1", false);
        while last() != "port-1" {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rig.opener.by_id_only.lock().unwrap().last(), Some(&false));
        id("port-1");
        rig.device_is_there();
        rig.stream().play(480);
        rig.until(|s| s.state == CaptureState::Running);
        assert_eq!(rig.capture.status().device.as_deref(), Some("port-1"));
        assert!(!rig.capture.status().device_name_shared);
        rig.capture.stop();
        start("port-1", true);
        assert!(rig.capture.status().device_name_shared, "at once");
        // The attempt is over, so it cannot take the device that comes next.
        rig.until(|s| s.failure == Some(DeviceFailure::NotConnected));
        rig.capture.stop();

        // After a stop the request counts and not what was open before.
        id("port-3");
        rig.device_is_there();
        start("port-1", false);
        rig.stream().play(480);
        rig.until(|s| s.state == CaptureState::Running);
        rig.capture.stop();
        rig.opener.shared.store(true, Relaxed);
        start("port-1", false);
        rig.until(|s| s.failure == Some(DeviceFailure::NotConnected));
        assert_eq!(last(), "port-1");
    }

    /// The configuration still has the old id when the device is lost, and that id can be the second
    /// device now.
    #[test]
    fn after_a_loss_the_open_id_counts_before_the_configuration_has_it() {
        let rig = rig();
        *rig.opener.id.lock().unwrap() = Some("port-2".into());
        rig.device_is_there();
        rig.capture.start(CaptureRequest {
            device: "port-1".into(),
            device_name: Some("Rio".into()),
            device_name_shared: false,
            channels: vec![channel(1)],
        });
        let mut stream = rig.stream();
        stream.play(480);
        rig.until(|s| s.state == CaptureState::Running);
        rig.opener.shared.store(true, Relaxed);
        rig.capture.send(Command::DevicesChanged);
        rig.until(|s| s.device_name_shared);

        // No start with the new id comes before the loss.
        rig.opener.shared.store(false, Relaxed);
        stream.stats.set_fault(Fault::Disconnected);
        while rig.opener.attempts.lock().unwrap().len() < 3 {
            thread::sleep(Duration::from_millis(5));
        }
        let attempts = rig.opener.attempts.lock().unwrap().clone();
        let asked: Vec<_> = attempts.iter().map(|(device, _)| device.as_str()).collect();
        assert_eq!(asked[0], "port-1");
        assert!(asked[1..].iter().all(|id| *id == "port-2"), "{asked:?}");
    }

    /// The first id can be another device now. Without the mark it is an old request for the same one,
    /// see `a_device_that_comes_back_with_another_id_is_the_same_device`.
    #[test]
    fn a_choice_between_two_inputs_with_one_name_ends_the_other_stream() {
        let rig = rig();
        let start = |shared: bool| {
            rig.capture.start(CaptureRequest {
                device: "port-1".into(),
                device_name: Some("Rio".into()),
                device_name_shared: shared,
                channels: vec![channel(1)],
            });
        };
        *rig.opener.id.lock().unwrap() = Some("port-2".into());
        rig.device_is_there();
        start(false);
        let mut stream = rig.stream();
        stream.play(480);
        rig.until(|s| s.state == CaptureState::Running);

        *rig.opener.id.lock().unwrap() = Some("port-1".into());
        rig.device_is_there();
        start(true);
        assert!(rig.is_closed(&stream));
        rig.stream().play(480);
        let events = rig
            .until(|s| s.state == CaptureState::Running && s.device.as_deref() == Some("port-1"));
        // Not closed because it sent nothing.
        let lost = |event: &CaptureEvent| matches!(event, CaptureEvent::DeviceLost { .. });
        assert!(!events.iter().any(lost), "{events:?}");
    }

    /// Whoever holds the device: the name is known to be shared also when it does not open.
    #[test]
    fn a_shared_name_is_noticed_when_the_device_does_not_open() {
        let rig = rig();
        rig.opener.shared.store(true, Relaxed);
        *rig.opener.error.lock().unwrap() = Some(OpenError::InUse("busy".into()));
        rig.start("Rio", &[1]);
        rig.until(|s| s.failure == Some(DeviceFailure::InUse) && s.device_name_shared);
        rig.opener.shared.store(false, Relaxed);
        *rig.opener.error.lock().unwrap() = None;
        rig.until(|s| s.failure == Some(DeviceFailure::NotConnected) && s.device_name_shared);
        assert_eq!(rig.opener.by_id_only.lock().unwrap().last(), Some(&true));
    }

    #[test]
    fn a_new_channel_count_is_noticed_without_a_new_device() {
        let rig = rig();
        let stream = rig.running();
        let wider = StreamFormat {
            channels: 8,
            ..FORMAT
        };
        *rig.opener.probed.lock().unwrap() = Some(wider);
        rig.opener.queue.lock().unwrap().push(wider);
        stream.stats.check_format.store(true, Release);
        assert_eq!(rig.state().state, CaptureState::Reconnecting);
        rig.stream().play(480);
        assert_eq!(rig.state().device_channels, Some(8));
    }

    #[test]
    fn a_reopened_stream_tells_the_real_gap() {
        let rig = rig_with(long_stall());
        let mut stream = rig.running();
        // The test can be held between a clock and the audio, so the clocks are read on both sides.
        let (before, wall_before) = (Instant::now(), Utc::now());
        stream.play(480);
        let (after, wall_after) = (Instant::now(), Utc::now());
        thread::sleep(Duration::from_millis(150));
        rig.device_is_there();
        stream.stats.set_fault(Fault::Invalidated);
        let mut again = rig.stream();
        let least = after.elapsed().as_millis() as i64;
        again.play(480);
        let most = before.elapsed().as_millis() as i64;
        rig.until(|s| s.state == CaptureState::Running);
        let CaptureEvent::AudioLost { cause, lost_ms, at } = rig.event() else {
            panic!("no event for the gap");
        };
        assert_eq!(cause, LossCause::Reopened);
        let gap = least - 20..=most + 20;
        assert!(gap.contains(&i64::from(lost_ms)), "{lost_ms}, {gap:?}");
        let near = TimeDelta::milliseconds(20);
        assert!(wall_before - near < at && at < wall_after + near);
        // One event for one gap, and none for a stop by the user.
        rig.capture.stop();
        assert_eq!(rig.state().state, CaptureState::Stopped);
        assert!(rig.events.try_recv().is_err());
    }

    /// The controller starts the capture again when it sees `Stopped`.
    #[test]
    fn a_crash_of_the_supervisor_is_told_and_the_next_start_works() {
        struct Fails;
        impl Opener for Fails {
            fn open(&mut self, _: &str, _: Option<&str>, _: bool) -> Result<OpenStream, OpenError> {
                Err(OpenError::Failed("harmless".into()))
            }
        }
        let first = std::sync::atomic::AtomicBool::new(true);
        let (tx, events) = mpsc::channel();
        let (sink, _frames) = frame_channel(10);
        let capture = AudioCapture::with_opener(
            // The supervisor itself calls this.
            Arc::new(move || {
                assert!(!first.swap(false, Relaxed), "test panic in the supervisor");
                Box::new(Fails)
            }),
            CaptureParts {
                sink: Arc::new(sink),
                meters: Arc::default(),
                events: Arc::new(move |event| {
                    let _ = tx.send(event);
                }),
                thread_init: Arc::new(|| {}),
            },
            Timing::default(),
        );
        let request = CaptureRequest {
            device: "x".into(),
            device_name: None,
            device_name_shared: false,
            channels: vec![],
        };
        let wait_for = |wanted: &dyn Fn(&CaptureStatus) -> bool| {
            while let Ok(event) = events.recv_timeout(Duration::from_secs(5)) {
                if matches!(&event, CaptureEvent::State(status) if wanted(status)) {
                    return;
                }
            }
            panic!("the state did not come");
        };
        capture.start(request.clone());
        wait_for(&|status| status.state == CaptureState::Stopped && status.reason.is_some());
        thread::sleep(Duration::from_millis(50));
        capture.start(request);
        wait_for(&|status| status.reason.as_deref() == Some("harmless"));
    }

    #[test]
    fn a_crash_in_the_driver_does_not_take_the_app_down() {
        struct Crash(bool);
        impl Opener for Crash {
            fn open(&mut self, _: &str, _: Option<&str>, _: bool) -> Result<OpenStream, OpenError> {
                assert!(!self.0, "test panic in open");
                Err(OpenError::Failed("harmless".into()))
            }
        }
        let first = std::sync::atomic::AtomicBool::new(true);
        let (tx, events) = mpsc::channel();
        let (sink, _frames) = frame_channel(10);
        let capture = AudioCapture::with_opener(
            Arc::new(move || Box::new(Crash(first.swap(false, Relaxed)))),
            CaptureParts {
                sink: Arc::new(sink),
                meters: Arc::default(),
                events: Arc::new(move |event| {
                    let _ = tx.send(event);
                }),
                thread_init: Arc::new(|| {}),
            },
            Timing::default(),
        );
        let request = CaptureRequest {
            device: "x".into(),
            device_name: None,
            device_name_shared: false,
            channels: vec![],
        };
        let next = || match events.recv_timeout(Duration::from_secs(5)) {
            Ok(CaptureEvent::State(status)) => status,
            other => panic!("{other:?}"),
        };
        capture.start(request.clone());
        assert_eq!(next().state, CaptureState::Starting);
        let crashed = next();
        assert_eq!(crashed.state, CaptureState::Stopped);
        assert!(crashed.reason.is_some());
        thread::sleep(Duration::from_millis(50));
        capture.start(request);
        assert_eq!(next().state, CaptureState::Starting);
        assert_eq!(next().reason.as_deref(), Some("harmless"));
    }
}
