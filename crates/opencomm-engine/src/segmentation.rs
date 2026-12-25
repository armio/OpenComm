//! The engine worker: audio blocks in, utterances into the queue.

use crate::{
    Emitter, guarded, millis,
    queue::{Queue, Utterance},
};
use chrono::{DateTime, TimeDelta, Utc};
use opencomm_core::{
    events::{DropReason, EngineEvent},
    frames::{AudioBlock, FrameMessage, FrameReceiver, StreamId},
    levels::Meters,
    model::{ChannelIndex, UtteranceId},
    traits::{EngineSettings, SegmentMargins, SpeechMargins, SpeechMeasures},
};
use opencomm_vad::{Detectors, FrameVad, SAMPLE_RATE, Segmenter, SegmenterConfig, VadEvent};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        mpsc::{Receiver, RecvTimeoutError, TryRecvError},
    },
    time::{Duration, Instant},
};

/// How long a command can wait while no audio arrives.
const POLL: Duration = Duration::from_millis(50);
/// How often this thread looks for speech that waited too long.
const LATE_CHECK: Duration = Duration::from_millis(200);

pub enum Command {
    Apply(EngineSettings),
    /// The transcription thread now uses a model that wants these.
    Margins(SpeechMargins),
    Start,
    Stop,
    Shutdown,
}

struct Channel {
    segmenter: Segmenter<Box<dyn FrameVad>>,
    /// Stream position and wall clock time of the start of the latest block.
    anchor: (u64, DateTime<Utc>),
    /// The next block does not continue the audio that the segmenter has.
    detached: bool,
    /// Announced and not finished yet.
    open: Option<(UtteranceId, DateTime<Utc>)>,
}

impl Channel {
    fn new(index: ChannelIndex, detectors: &Detectors, config: &SegmenterConfig) -> Self {
        Self {
            segmenter: Segmenter::new(index, detectors.create(), config),
            anchor: (0, Utc::now()),
            detached: true,
            open: None,
        }
    }

    fn time_of(&self, position: u64) -> DateTime<Utc> {
        let (anchor, time) = self.anchor;
        let samples = i128::from(position) - i128::from(anchor);
        i64::try_from(samples * 1_000_000 / i128::from(SAMPLE_RATE))
            .ok()
            .and_then(|us| time.checked_add_signed(TimeDelta::microseconds(us)))
            .unwrap_or(time)
    }
}

fn samples_to_ms(samples: u64) -> u32 {
    u32::try_from(samples * 1000 / u64::from(SAMPLE_RATE)).unwrap_or(u32::MAX)
}

/// Turns the events of a segmenter into engine events and queued utterances.
struct Outbox {
    out: Emitter,
    queue: Arc<Queue>,
    meters: Arc<Meters>,
    last_id: u64,
}

impl Outbox {
    fn begin(&mut self, index: ChannelIndex, at: DateTime<Utc>) -> (UtteranceId, DateTime<Utc>) {
        self.last_id += 1;
        let utterance = UtteranceId(self.last_id);
        // The flag always changes before the event, so a receiver never sees an old one.
        self.meters.set_speaking(index, true);
        self.out.send(EngineEvent::SpeechStarted {
            utterance,
            channel: index,
            started_at: at,
        });
        (utterance, at)
    }

    fn handle(&mut self, index: ChannelIndex, channel: &mut Channel, events: &mut Vec<VadEvent>) {
        for event in events.drain(..) {
            match event {
                VadEvent::SpeechStarted { time, .. } => {
                    channel.open = Some(self.begin(index, channel.time_of(time)));
                }
                VadEvent::SegmentReady(segment) => {
                    let (id, started_at) = channel.open.take().unwrap_or_else(|| {
                        self.begin(index, channel.time_of(segment.speech_start))
                    });
                    self.meters.set_speaking(index, false);
                    let duration_ms = samples_to_ms(segment.speech_end - segment.speech_start);
                    self.out.send(EngineEvent::SpeechEnded {
                        utterance: id,
                        channel: index,
                        duration_ms,
                    });
                    // How far this thread is behind the microphone. Time stamps of a file are not
                    // comparable with the clock; those are implausible and count as no delay.
                    let behind = (Utc::now() - channel.time_of(segment.emitted_at))
                        .to_std()
                        .ok()
                        .filter(|d| *d < Duration::from_secs(10))
                        .unwrap_or_default();
                    let silence = samples_to_ms(segment.emitted_at - segment.speech_end);
                    let end = segment.start.saturating_add(segment.samples.len() as u64);
                    let margins = SegmentMargins {
                        before_ms: samples_to_ms(
                            segment.speech_start.saturating_sub(segment.start),
                        ),
                        after_ms: samples_to_ms(end.saturating_sub(segment.speech_end)),
                    };
                    let lost = self.queue.push(Utterance {
                        id,
                        channel: index,
                        started_at,
                        duration_ms,
                        continued: segment.continued,
                        speech: SpeechMeasures {
                            confidence: segment.confidence,
                            peak_dbfs: segment.peak_dbfs,
                            noise_floor_dbfs: segment.noise_floor_dbfs,
                        },
                        margins,
                        samples: segment.samples,
                        queued_at: Instant::now(),
                        delay_before: Duration::from_millis(silence.into()) + behind,
                    });
                    if let Some(lost) = lost {
                        self.out.dropped(lost, None);
                    }
                }
                VadEvent::SpeechDiscarded {
                    time, end, reason, ..
                } => {
                    let (utterance, started_at) = channel
                        .open
                        .take()
                        .unwrap_or_else(|| self.begin(index, channel.time_of(time)));
                    self.meters.set_speaking(index, false);
                    self.out.send(EngineEvent::Dropped {
                        utterance,
                        channel: index,
                        started_at,
                        duration_ms: samples_to_ms(end.saturating_sub(time)),
                        reason: DropReason::NotSpeech,
                        detail: Some(format!("{reason:?}")),
                    });
                }
            }
        }
    }
}

pub struct Segmentation {
    detectors: Detectors,
    channels: BTreeMap<ChannelIndex, Channel>,
    configs: BTreeMap<ChannelIndex, SegmenterConfig>,
    settings: Option<EngineSettings>,
    margins: SpeechMargins,
    stream: Option<StreamId>,
    accepting: bool,
    outbox: Outbox,
    events: Vec<VadEvent>,
}

impl Segmentation {
    pub fn new(detectors: Detectors, out: Emitter, queue: Arc<Queue>, meters: Arc<Meters>) -> Self {
        if detectors.is_fallback() {
            tracing::error!("the voice detection model cannot be read; using the simple detector");
        }
        Self {
            detectors,
            channels: BTreeMap::new(),
            configs: BTreeMap::new(),
            settings: None,
            margins: SpeechMargins::default(),
            stream: None,
            accepting: false,
            outbox: Outbox {
                out,
                queue,
                meters,
                last_id: 0,
            },
            events: Vec::new(),
        }
    }

    pub fn start(&mut self) {
        self.accepting = true;
    }

    pub fn stop(&mut self) {
        self.close_all();
        self.accepting = false;
    }

    pub fn apply(&mut self, settings: EngineSettings) {
        self.settings = Some(settings);
        self.configure();
    }

    pub fn set_margins(&mut self, margins: SpeechMargins) {
        self.margins = margins;
        self.configure();
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Apply(settings) => self.apply(settings),
            Command::Margins(margins) => self.set_margins(margins),
            Command::Start => self.start(),
            Command::Stop => self.stop(),
            Command::Shutdown => {}
        }
    }

    fn configure(&mut self) {
        let Some(settings) = &self.settings else {
            return;
        };
        let mut vad = settings.vad.clone();
        self.margins.apply_to(&mut vad);
        self.configs = settings
            .channels
            .iter()
            .map(|c| {
                let config = SegmenterConfig::resolve(&vad, c.gate_dbfs);
                (c.index, self.detectors.tune(config))
            })
            .collect();
        let removed: Vec<_> = self
            .channels
            .keys()
            .filter(|index| !self.configs.contains_key(index))
            .copied()
            .collect();
        for index in removed {
            self.close(index);
            self.channels.remove(&index);
        }
        for (index, config) in &self.configs {
            match self.channels.get_mut(index) {
                Some(channel) => channel.segmenter.set_config(config),
                None => {
                    let channel = Channel::new(*index, &self.detectors, config);
                    self.channels.insert(*index, channel);
                }
            }
        }
    }

    pub fn message(&mut self, message: FrameMessage) {
        match message {
            FrameMessage::StreamStarted { stream, .. } => self.change_stream(Some(stream)),
            FrameMessage::StreamEnded { stream } if self.stream == Some(stream) => {
                self.change_stream(None);
            }
            FrameMessage::StreamEnded { .. } => {}
            FrameMessage::Block(block) => {
                if self.stream != Some(block.stream) {
                    self.change_stream(Some(block.stream));
                }
                if self.accepting {
                    self.block(&block);
                }
            }
        }
    }

    fn change_stream(&mut self, stream: Option<StreamId>) {
        self.close_all();
        self.stream = stream;
    }

    fn block(&mut self, block: &AudioBlock) {
        self.with_channel(block.channel, |channel, outbox, events| {
            let continues = !channel.detached
                && block.lost_before == 0
                && block.position == channel.segmenter.position();
            if !continues {
                channel.segmenter.seek(block.position, events);
                // The last words before the gap still belong to the old time anchor.
                outbox.handle(block.channel, channel, events);
                channel.detached = false;
            }
            channel.anchor = (block.position, block.captured_at);
            channel.segmenter.push(&block.samples, events);
            outbox.handle(block.channel, channel, events);
        });
    }

    fn close(&mut self, index: ChannelIndex) {
        self.with_channel(index, |channel, outbox, events| {
            channel.segmenter.flush(events);
            channel.detached = true;
            outbox.handle(index, channel, events);
        });
    }

    pub fn close_all(&mut self) {
        let all: Vec<_> = self.channels.keys().copied().collect();
        for index in all {
            self.close(index);
        }
    }

    /// Unknown channels are ignored. After a panic the channel starts afresh, and its open
    /// utterance is reported.
    fn with_channel(
        &mut self,
        index: ChannelIndex,
        work: impl FnOnce(&mut Channel, &mut Outbox, &mut Vec<VadEvent>),
    ) {
        let Some(channel) = self.channels.get_mut(&index) else {
            return;
        };
        let (outbox, events) = (&mut self.outbox, &mut self.events);
        let Err(error) = guarded("voice detection", || work(channel, outbox, events)) else {
            return;
        };
        self.events.clear();
        self.outbox.meters.set_speaking(index, false);
        if let Some((utterance, started_at)) = channel.open.take() {
            let so_far = (channel.anchor.1 - started_at).to_std().unwrap_or_default();
            self.outbox.out.send(EngineEvent::Dropped {
                utterance,
                channel: index,
                started_at,
                duration_ms: millis(so_far),
                reason: DropReason::EngineError,
                detail: Some(error),
            });
        }
        if let Some(config) = self.configs.get(&index) {
            *channel = Channel::new(index, &self.detectors, config);
        }
    }

    fn report_late(&self) {
        for lost in self.outbox.queue.take_late() {
            self.outbox.out.dropped(lost, None);
        }
    }

    /// The thread. Returns on `Shutdown` or when the handle is gone.
    pub fn run(&mut self, frames: &FrameReceiver, commands: &Receiver<Command>) {
        let mut checked = Instant::now();
        loop {
            if checked.elapsed() >= LATE_CHECK {
                checked = Instant::now();
                self.report_late();
            }
            let mut message = match frames.recv_timeout(POLL) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    self.change_stream(None);
                    // No audio can come any more: only the commands are left.
                    match commands.recv_timeout(LATE_CHECK) {
                        Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                        Ok(command) => self.command(command),
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    continue;
                }
            };
            // A command that was sent before the message is always visible here, so `start`
            // followed by audio loses nothing.
            loop {
                match commands.try_recv() {
                    Ok(Command::Stop) => {
                        if let Some(message) = message.take() {
                            self.message(message);
                        }
                        self.drain(frames);
                        self.stop();
                    }
                    Err(TryRecvError::Empty) => break,
                    Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => {
                        self.close_all();
                        return;
                    }
                    Ok(command) => self.command(command),
                }
            }
            if let Some(message) = message {
                self.message(message);
            }
        }
    }

    /// Processes what is in the frame queue now. The limit matters only when capture still runs.
    fn drain(&mut self, frames: &FrameReceiver) {
        let mut blocks = frames.queued();
        while let Ok(message) = frames.try_recv() {
            let is_block = matches!(message, FrameMessage::Block(_));
            self.message(message);
            if is_block {
                if blocks == 0 {
                    break;
                }
                blocks -= 1;
            }
        }
    }
}
