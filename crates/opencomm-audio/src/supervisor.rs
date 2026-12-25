//! Watches the stream: open, watch, close, try again. The calls that open, check and
//! close a device run on another thread ([`Driver`]), so nothing here hangs with a driver.

use crate::{
    capture::{CaptureParts, OpenerFactory},
    clock,
    devices::DeviceWatch,
    driver::{Call, Driver, Poll},
    loss::{LossSum, micros},
    ring::{Fault, StreamStats},
    stream::{OpenStream, StreamFormat, WorkerSignal},
    worker::{Selection, Worker, WorkerParts},
};
use chrono::{DateTime, TimeDelta, Utc};
use opencomm_core::{
    events::CaptureEvent,
    frames::StreamId,
    model::{ChannelIndex, LossCause},
    status::{CaptureState, CaptureStatus},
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
    /// A stream without a callback for this long is dead, even without an error.
    pub stall: Duration,
    /// A stream that ran this long starts the next backoff from the beginning.
    pub healthy: Duration,
    /// Changes of the device list come in groups.
    pub settle: Duration,
    /// Between two events about the same kind of lost audio.
    pub loss_report: Duration,
    pub poll: Duration,
    /// A device that does not run this long after the start counts as lost.
    pub grace: Duration,
    /// A driver that takes longer for one call is stuck.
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
            grace: Duration::from_secs(3),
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
    pub fn announce_start(&self, device: &str) {
        let mut status = self.lock();
        if status.state == CaptureState::Stopped {
            *status = CaptureStatus {
                state: CaptureState::Starting,
                device: Some(device.to_owned()),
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
    Failed(Failure, String),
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
    last_format: Option<StreamFormat>,
    outage: Option<Outage>,
    /// Why there is no audio.
    reason: Option<String>,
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
            last_format: None,
            outage: None,
            reason: None,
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
        self.selection.set(request.channels);
        if !self.is_same(&request.device) {
            self.open_id = None;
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
            grace: Instant::now() + self.timing.grace,
        });
        self.reason = None;
        self.failures = 0;
        self.publish(CaptureState::Starting, None, None);
        loop {
            let (device, name) = (self.device.clone(), self.name.clone());
            let opening = self
                .driver
                .ask(move |opener| opener.open(&device, name.as_deref()));
            let next = match self.answer(&opening) {
                Answer::Done(Ok(stream)) => self.stream(stream),
                Answer::Done(Err(error)) => {
                    self.fail(Failure::NeverRan, error.to_string(), None);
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

    /// The request means the device of this session, under its old or its new id.
    fn is_same(&self, device: &str) -> bool {
        self.driver.ignores_device
            || self.asked.iter().any(|asked| asked == device)
            || self.open_id.as_deref() == Some(device)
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
                    self.publish(CaptureState::Reconnecting, self.reason.clone(), None);
                }
                return done;
            }
            if !self.stuck && asked.elapsed() >= self.timing.driver {
                tracing::error!(device = %self.device, "{STUCK}");
                self.stuck = true;
                self.report_loss();
                self.publish(CaptureState::Reconnecting, Some(STUCK.into()), None);
            }
            self.check_grace();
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

    fn wait(&mut self, delay: Duration) -> Option<Next> {
        let mut deadline = Instant::now() + delay;
        if std::mem::take(&mut self.devices_changed) {
            deadline = deadline.min(Instant::now() + self.timing.settle);
        }
        loop {
            self.check_grace();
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
                if !self.is_same(&request.device) {
                    return Handled::Leave(Next::Start(request));
                }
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
            Err(reason) => (Exit::Failed(Failure::NeverRan, reason), None),
        };
        if let Exit::Failed(failure, reason) = &exit {
            // Before the close, which can take for ever.
            self.fail(*failure, reason.clone(), Some(&stats));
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
            self.fail(Failure::Lost, reason.clone(), Some(&stats));
            exit = Exit::Failed(Failure::Lost, reason);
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
        let mut check_format_at: Option<Instant> = None;
        // The audio goes on during this call, so a slow driver is no problem here.
        let mut check: Option<Call<Option<StreamFormat>>> = None;
        loop {
            // The fault first: after the end of a file the number of callbacks is final.
            let fault = stats.fault();
            let seen = stats.callbacks.load(Relaxed);
            if seen != callbacks {
                (callbacks, last_callback) = (seen, Instant::now());
                if !running {
                    running = true;
                    self.report_running(format, stats.last_callback());
                }
                if opened.elapsed() > self.timing.healthy {
                    self.failures = 0;
                }
            }
            let name = self.display_name();
            // The worker still has to read the end of a file.
            if fault == Some(Fault::Ended) {
                if worker.is_finished() {
                    return Exit::Ended;
                }
            } else if let Some(fault) = fault {
                let (failure, reason) = match fault {
                    Fault::Invalidated => (
                        Failure::Invalidated,
                        format!("the format of {name} changed"),
                    ),
                    Fault::Failed => (Failure::Lost, format!("{name} reported an error")),
                    _ => (Failure::Lost, format!("{name} was disconnected")),
                };
                let failure = if running { failure } else { Failure::NeverRan };
                return Exit::Failed(failure, reason);
            } else if worker.is_finished() {
                // A file may have ended after the first look at the fault.
                if stats.fault() == Some(Fault::Ended) {
                    return Exit::Ended;
                }
                return Exit::Failed(Failure::Lost, "audio processing stopped".into());
            } else if !lossless && last_callback.elapsed() > self.timing.stall {
                let failure = if running {
                    Failure::Lost
                } else {
                    Failure::NeverRan
                };
                return Exit::Failed(failure, format!("{name} sends no audio"));
            }
            if !running {
                self.check_grace();
            }
            if stats.check_format.swap(false, AcqRel) {
                check_format_at = Some(Instant::now() + self.timing.settle);
            }
            if check.is_none() && check_format_at.is_some_and(|at| Instant::now() >= at) {
                check_format_at = None;
                // Nothing else tells when only the number of channels changes.
                let device = self.open_id.clone().unwrap_or_else(|| self.device.clone());
                let name = self.name.clone();
                let ask = move |opener: &mut dyn crate::stream::Opener| {
                    opener.probe(&device, name.as_deref())
                };
                check = Some(self.driver.ask(ask));
            }
            match check.as_ref().map(Call::poll) {
                None | Some(Poll::Waiting) => {}
                Some(Poll::Done(now)) => {
                    check = None;
                    if running && now.is_some_and(|now| now != format) {
                        let reason = format!("the format of {name} changed");
                        return Exit::Failed(Failure::Invalidated, reason);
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
                    Handled::Done | Handled::RetryNow => {}
                    Handled::DevicesChanged => {
                        check_format_at = Some(Instant::now() + self.timing.settle);
                    }
                    Handled::Leave(next) => return Exit::Leave(next),
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Exit::Leave(Next::Quit(None)),
            }
        }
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
    fn fail(&mut self, failure: Failure, reason: String, stats: Option<&StreamStats>) {
        tracing::warn!(device = %self.device, %reason, "audio input is not running");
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
            self.report_loss();
        }
        self.reason = Some(reason.clone());
        self.publish(CaptureState::Reconnecting, Some(reason), None);
    }

    /// A device that does not come up after the start is lost too.
    fn check_grace(&mut self) {
        let over = |o: &Outage| !o.reported && !o.had_audio && Instant::now() >= o.grace;
        if self.outage.as_ref().is_some_and(over) {
            self.report_loss();
            let reason = if self.stuck {
                STUCK.into()
            } else {
                self.reason
                    .clone()
                    .unwrap_or_else(|| format!("{} sends no audio", self.display_name()))
            };
            self.publish(CaptureState::Reconnecting, Some(reason), None);
        }
    }

    /// Sends `DeviceLost` once for each outage.
    fn report_loss(&mut self) {
        let device_name = self.display_name();
        if let Some(outage) = self.outage.as_mut().filter(|outage| !outage.reported) {
            outage.reported = true;
            (self.parts.events)(CaptureEvent::DeviceLost { device_name });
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
        let status = self.shared.store(CaptureStatus {
            state,
            device: Some(device),
            device_name: self.name.clone(),
            sample_rate_hz: open.map(|f| f.sample_rate),
            device_channels: open.map(|f| f.channels),
            since: None,
            reason,
            driver_stuck: self.stuck,
        });
        if self.sent.as_ref() != Some(&status) {
            self.sent = Some(status.clone());
            (self.parts.events)(CaptureEvent::State(status));
        }
    }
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
        stream::{OpenError, Opener},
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
        names: Arc<Mutex<Vec<Option<String>>>>,
        /// The id that the device has now. Without one it is made from the request.
        id: Arc<Mutex<Option<String>>>,
        opening: Gate,
        closing: Gate,
    }

    impl Opener for FakeOpener {
        fn open(&mut self, device: &str, name: Option<&str>) -> Result<OpenStream, OpenError> {
            self.names.lock().unwrap().push(name.map(str::to_owned));
            self.attempts
                .lock()
                .unwrap()
                .push((device.into(), Instant::now()));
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

        fn probe(&mut self, _device: &str, _name: Option<&str>) -> Option<StreamFormat> {
            *self.probed.lock().unwrap()
        }
    }

    struct Rig {
        capture: AudioCapture,
        opener: FakeOpener,
        events: Receiver<CaptureEvent>,
        frames: FrameReceiver,
        meters: Arc<Meters>,
    }

    fn rig() -> Rig {
        let (tx, events) = mpsc::channel();
        let (sink, frames) = frame_channel(1000);
        let meters = Arc::new(Meters::new());
        let opener = FakeOpener::default();
        let factory = opener.clone();
        let ms = Duration::from_millis;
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
            Timing {
                first_retry: ms(40),
                max_retry: ms(100),
                stall: ms(1000),
                healthy: Duration::from_secs(60),
                settle: ms(10),
                loss_report: ms(200),
                poll: ms(5),
                grace: ms(1500),
                driver: ms(400),
                close: ms(300),
            },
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
        thread::sleep(Duration::from_millis(450));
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
                device_name: DVS.into()
            }
        );
        let waiting = rig.state();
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
        let rig = rig();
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
        assert!(matches!(rig.event(), CaptureEvent::DeviceLost { .. }));
        assert_eq!(
            rig.state().reason.as_deref(),
            Some("Dante Virtual Soundcard sends no audio")
        );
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
        let rig = rig();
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
        assert!(before.elapsed() < Duration::from_secs(1));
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
            if let CaptureEvent::DeviceLost { device_name } = rig.event() {
                break device_name;
            }
        };
        assert_eq!(lost, DVS);
        let waited = before.elapsed();
        assert!(waited >= Duration::from_millis(1500), "{waited:?}");
        assert!(waited < Duration::from_millis(2500), "{waited:?}");
        rig.device_is_there();
        rig.stream().play(480);
        let events = rig.until(|s| s.state == CaptureState::Running);
        assert_eq!(lost_devices(&events), 0);
        assert!(matches!(
            rig.event(),
            CaptureEvent::DeviceRecovered { missed_ms, .. } if missed_ms >= 1500
        ));
    }

    #[test]
    fn a_device_that_comes_back_with_another_id_is_the_same_device() {
        let rig = rig();
        let id = |id: &str| *rig.opener.id.lock().unwrap() = Some(id.into());
        let start = |device: &str| {
            rig.capture.start(CaptureRequest {
                device: device.into(),
                device_name: Some("Rio".into()),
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
        let rig = rig();
        let mut stream = rig.running();
        stream.play(480);
        let (last, wall) = (Instant::now(), Utc::now());
        thread::sleep(Duration::from_millis(150));
        rig.device_is_there();
        stream.stats.set_fault(Fault::Invalidated);
        let mut again = rig.stream();
        again.play(480);
        let gap = last.elapsed().as_millis() as i64;
        rig.until(|s| s.state == CaptureState::Running);
        let CaptureEvent::AudioLost { cause, lost_ms, at } = rig.event() else {
            panic!("no event for the gap");
        };
        assert_eq!(cause, LossCause::Reopened);
        assert!((i64::from(lost_ms) - gap).abs() <= 20, "{lost_ms}, {gap}");
        assert!((at - wall).abs() < TimeDelta::milliseconds(20));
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
            fn open(&mut self, _: &str, _: Option<&str>) -> Result<OpenStream, OpenError> {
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
            fn open(&mut self, _: &str, _: Option<&str>) -> Result<OpenStream, OpenError> {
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
