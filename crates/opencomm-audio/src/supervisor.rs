//! The thread that owns the stream: open, watch, close, try again.

use crate::{
    capture::CaptureParts,
    devices::DeviceWatch,
    ring::{Fault, StreamStats},
    stream::{OpenStream, Opener, StreamFormat, WorkerSignal},
    worker::{Selection, Worker, WorkerParts},
};
use chrono::{DateTime, TimeDelta, Utc};
use opencomm_core::{
    events::CaptureEvent,
    frames::StreamId,
    model::ChannelIndex,
    status::{CaptureState, CaptureStatus},
    traits::CaptureRequest,
};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{
            AtomicU64,
            Ordering::{Relaxed, Release},
        },
        mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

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
    pub overrun_report: Duration,
    pub poll: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            first_retry: Duration::from_millis(250),
            max_retry: Duration::from_secs(5),
            stall: Duration::from_secs(3),
            healthy: Duration::from_secs(5),
            settle: Duration::from_millis(300),
            overrun_report: Duration::from_secs(1),
            poll: Duration::from_millis(50),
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
    /// It never delivered audio, so it counts as a failed attempt to open.
    NeverRan(String),
    Lost {
        reason: String,
        /// When the audio stopped.
        at: DateTime<Utc>,
    },
    /// The device is there, but the stream must be opened again.
    Invalidated(String),
    Ended,
    Leave(Next),
}

/// Time without audio after the device had been running.
struct Outage {
    since: DateTime<Utc>,
    /// `DeviceLost` was sent.
    reported: bool,
}

pub struct Supervisor {
    opener: Box<dyn Opener>,
    parts: CaptureParts,
    timing: Timing,
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    selection: Selection,
    /// Device as requested, an id or a name.
    device: String,
    /// Id and name of the device when it was last open.
    open_id: Option<String>,
    name: Option<String>,
    last_format: Option<StreamFormat>,
    outage: Option<Outage>,
    /// Failed attempts in a row.
    failures: u32,
    sent: Option<CaptureStatus>,
}

impl Supervisor {
    pub fn new(
        opener: Box<dyn Opener>,
        parts: CaptureParts,
        timing: Timing,
        shared: Arc<Shared>,
        commands: Receiver<Command>,
    ) -> Self {
        Self {
            opener,
            parts,
            timing,
            shared,
            commands,
            selection: Selection::default(),
            device: String::new(),
            open_id: None,
            name: None,
            last_format: None,
            outage: None,
            failures: 0,
            sent: None,
        }
    }

    /// Runs until `Quit`. `own_commands` is the sending end of its own queue, for the device watch.
    pub fn run(mut self, own_commands: Sender<Command>) {
        let _watch = self.opener.uses_devices().then(|| {
            DeviceWatch::new(move || {
                let _ = own_commands.send(Command::DevicesChanged);
            })
        });
        let mut next = self.idle();
        loop {
            next = match next {
                Next::Start(request) => self.session(request),
                Next::Stopped { reason, ack } => {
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
            match self.commands.recv() {
                Ok(Command::Start(request)) => return Next::Start(request),
                Ok(Command::Stop(ack)) => acknowledge(Some(ack)),
                Ok(Command::Quit(ack)) => return Next::Quit(Some(ack)),
                Ok(Command::Channels(_) | Command::DevicesChanged) => {}
                Err(_) => return Next::Quit(None),
            }
        }
    }

    /// From a start request until capture stops or another device is requested.
    fn session(&mut self, request: CaptureRequest) -> Next {
        self.selection.set(request.channels);
        if request.device != self.device && self.open_id.as_ref() != Some(&request.device) {
            self.open_id = None;
            self.name = None;
        }
        self.device = request.device;
        self.last_format = None;
        self.outage = None;
        self.failures = 0;
        self.publish(CaptureState::Starting, None, None);
        loop {
            let exit = match self.opener.open(&self.device) {
                Ok(stream) => self.stream(stream),
                Err(error) => Exit::NeverRan(error.to_string()),
            };
            let reason = match exit {
                Exit::Leave(next) => return next,
                Exit::Ended => {
                    return Next::Stopped {
                        reason: Some("the audio file has ended".into()),
                        ack: None,
                    };
                }
                Exit::NeverRan(reason) => {
                    self.report_loss();
                    reason
                }
                Exit::Lost { reason, at } => {
                    self.outage = Some(Outage {
                        since: at,
                        reported: false,
                    });
                    self.report_loss();
                    reason
                }
                Exit::Invalidated(reason) => {
                    self.outage = Some(Outage {
                        since: Utc::now(),
                        reported: false,
                    });
                    reason
                }
            };
            tracing::warn!(device = %self.device, %reason, "audio input is not running");
            self.publish(CaptureState::Reconnecting, Some(reason), None);
            // Also after a change of the sample rate: cpal would write an old rate to a device that
            // is still changing.
            let factor = 1u32 << self.failures.min(16);
            let delay = (self.timing.first_retry * factor).min(self.timing.max_retry);
            self.failures += 1;
            if let Some(next) = self.wait(delay) {
                return next;
            }
        }
    }

    fn wait(&mut self, delay: Duration) -> Option<Next> {
        let mut deadline = Instant::now() + delay;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.commands.recv_timeout(left) {
                Ok(command) => match self.handle(command) {
                    Handled::Done => {}
                    Handled::RetryNow => return None,
                    Handled::DevicesChanged => {
                        deadline = deadline.min(Instant::now() + self.timing.settle);
                    }
                    Handled::Leave(next) => return Some(next),
                },
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => return Some(Next::Quit(None)),
            }
        }
    }

    fn handle(&mut self, command: Command) -> Handled {
        match command {
            Command::Start(request) => {
                let same = self.opener.ignores_device()
                    || request.device == self.device
                    || self.open_id.as_ref() == Some(&request.device);
                if !same {
                    return Handled::Leave(Next::Start(request));
                }
                self.device = request.device;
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

    /// Runs one open stream to its end and closes it.
    fn stream(&mut self, stream: OpenStream) -> Exit {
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
        });
        let Some(worker) = worker else {
            return Exit::NeverRan(format!("{} Hz is not supported", format.sample_rate));
        };
        let thread_init = self.parts.thread_init.clone();
        let spawned = thread::Builder::new()
            .name("audio-worker".into())
            .spawn(move || {
                thread_init();
                worker.run(reader);
            });
        let worker = match spawned {
            Ok(worker) => worker,
            Err(error) => return Exit::NeverRan(format!("cannot start a thread: {error}")),
        };

        let mut overruns = Overruns::new(format, stats.clone());
        let exit = self.watch(format, &stats, lossless, &worker, &mut overruns);
        if lossless && !matches!(exit, Exit::Ended) {
            // The rest of a file can take as long as the engine needs for it.
            signal.quit.store(true, Relaxed);
        }
        // First the stream, then the worker, which still empties the ring.
        drop(guard);
        signal.closed.store(true, Release);
        let crashed = worker.join().is_err();
        overruns.report(self, true);
        let xruns = stats.xruns.load(Relaxed);
        if xruns > 0 {
            tracing::warn!(xruns, "the audio system reported overloads in this stream");
        }
        if crashed && !matches!(exit, Exit::Leave(_)) {
            return Exit::Lost {
                reason: "the audio worker crashed".into(),
                at: Utc::now(),
            };
        }
        exit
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
        loop {
            // The fault first: after the end of a file the number of callbacks is final.
            let fault = stats.fault();
            let seen = stats.callbacks.load(Relaxed);
            if seen != callbacks {
                (callbacks, last_callback) = (seen, Instant::now());
                if !running {
                    running = true;
                    self.report_running(format);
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
                let reason = match fault {
                    Fault::Invalidated => format!("the format of {name} changed"),
                    Fault::Failed => format!("{name} reported an error"),
                    _ => format!("{name} was disconnected"),
                };
                return match fault {
                    _ if !running => Exit::NeverRan(reason),
                    Fault::Invalidated => Exit::Invalidated(reason),
                    _ => Exit::Lost {
                        reason,
                        at: Utc::now(),
                    },
                };
            } else if worker.is_finished() {
                // A file may have ended after the first look at the fault.
                if stats.fault() == Some(Fault::Ended) {
                    return Exit::Ended;
                }
                return Exit::Lost {
                    reason: "audio processing stopped".into(),
                    at: Utc::now(),
                };
            } else if !lossless && last_callback.elapsed() > self.timing.stall {
                let reason = format!("{name} sends no audio");
                if !running {
                    return Exit::NeverRan(reason);
                }
                let silent = TimeDelta::from_std(last_callback.elapsed()).unwrap_or_default();
                return Exit::Lost {
                    reason,
                    at: Utc::now() - silent,
                };
            }
            if check_format_at.is_some_and(|at| Instant::now() >= at) {
                check_format_at = None;
                // cpal says nothing when only the number of channels changes.
                let now = self.opener.probe(&self.device);
                if running && now.is_some_and(|now| now != format) {
                    return Exit::Invalidated(format!("the format of {name} changed"));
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

    fn report_running(&mut self, format: StreamFormat) {
        tracing::info!(
            device = self.display_name(),
            rate = format.sample_rate,
            channels = format.channels,
            "audio input is running"
        );
        self.publish(CaptureState::Running, None, Some(format));
        if self.last_format.is_some_and(|last| last != format) {
            (self.parts.events)(CaptureEvent::FormatChanged {
                sample_rate_hz: format.sample_rate,
                channels: format.channels,
            });
        }
        self.last_format = Some(format);
        if let Some(outage) = self.outage.take().filter(|outage| outage.reported) {
            let missed = Utc::now() - outage.since;
            (self.parts.events)(CaptureEvent::DeviceRecovered {
                device_name: self.display_name(),
                missed_ms: missed.num_milliseconds().max(0) as u64,
            });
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

/// Turns the counter of the callback into events, at most one per second.
struct Overruns {
    stats: Arc<StreamStats>,
    rate: u64,
    /// Lost frames that the meters know.
    counted: u64,
    /// Lost frames that an event told.
    told: u64,
    last_event: Option<Instant>,
}

impl Overruns {
    fn new(format: StreamFormat, stats: Arc<StreamStats>) -> Self {
        Self {
            stats,
            rate: u64::from(format.sample_rate),
            counted: 0,
            told: 0,
            last_event: None,
        }
    }

    fn report(&mut self, supervisor: &Supervisor, last: bool) {
        let lost = self.stats.frames_dropped.load(Relaxed);
        if lost > self.counted {
            supervisor.parts.meters.add_lost_frames(lost - self.counted);
            self.counted = lost;
        }
        let due = self
            .last_event
            .is_none_or(|at| at.elapsed() >= supervisor.timing.overrun_report);
        if lost > self.told && (due || last) {
            let lost_ms = ((lost - self.told) * 1000).div_ceil(self.rate);
            self.told = lost;
            self.last_event = Some(Instant::now());
            (supervisor.parts.events)(CaptureEvent::Overrun {
                lost_ms: u32::try_from(lost_ms).unwrap_or(u32::MAX),
            });
        }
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
    }

    impl Opener for FakeOpener {
        fn open(&mut self, device: &str) -> Result<OpenStream, OpenError> {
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
            let (sink, reader, stats) = rt_ring(format.channels, 4_800);
            let (guard, closed) = mpsc::channel::<()>();
            self.opened.lock().unwrap().push(FakeStream {
                sink,
                stats: stats.clone(),
                closed,
            });
            Ok(OpenStream {
                format,
                id: format!("fake:{device}"),
                name: device.into(),
                started_at: Utc::now(),
                reader,
                stats,
                lossless: false,
                guard: Box::new(guard),
            })
        }

        fn probe(&mut self, _device: &str) -> Option<StreamFormat> {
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
                overrun_report: ms(200),
                poll: ms(5),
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
        assert_eq!(rig.meters.channels(), 0);
        assert_eq!(
            stream.closed.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        );
        assert_eq!(
            rig.state().reason.as_deref(),
            Some("Dante Virtual Soundcard is not available")
        );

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
                CaptureEvent::Overrun { lost_ms } => total += lost_ms,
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

    #[test]
    fn a_crash_in_the_driver_does_not_take_the_app_down() {
        struct Crash(bool);
        impl Opener for Crash {
            fn open(&mut self, _: &str) -> Result<OpenStream, OpenError> {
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
