//! The speech pipeline: audio blocks in, transcribed utterances out.
//!
//! - The engine worker reads the [`FrameReceiver`], runs one segmenter per enabled channel, sets the
//!   speaking flags in [`Meters`], and sends `SpeechStarted` and `SpeechEnded`.
//! - The transcription thread owns the model and one bounded queue that serves the channels in turn.
//!   When the queue is full, or an utterance waited longer than `EngineSettings::max_wait`, it is
//!   reported as dropped, never lost silently.
//! - When the graphics processor fails, the transcription thread loads the model again and repeats
//!   the utterance, at last on the processor.
//!
//! A panic in a detector, a model or an event sink is caught and logged; the utterance is reported
//! as `EngineError` and the thread goes on.
//!
//! The contract of the events is in [`EngineEvent`]. The engine gives no message ids, finds no
//! keywords and writes no files: that is the work of the controller. The text filter is part of the
//! [`Transcriber`].
//!
//! [`run_to_end`] is the same pipeline for a file, without a queue limit and without a controller.

mod queue;
mod segmentation;
mod transcription;

pub use opencomm_vad::Detectors;

use opencomm_core::{
    events::{DropReason, EngineEvent, EventSink},
    frames::{FrameMessage, FrameReceiver},
    levels::Meters,
    traits::{
        EngineControl, EngineSettings, EngineSnapshot, ModelSpec, ThreadInit, Transcriber,
        TranscriberLoader,
    },
};
use queue::{Lost, Overflow, Queue};
use segmentation::{Command, Segmentation};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Utterances that wait for transcription, for all channels together.
pub const QUEUE_CAPACITY: usize = 64;

/// What the engine needs from the rest of the app.
pub struct EngineParts {
    pub frames: FrameReceiver,
    pub loader: Arc<dyn TranscriberLoader>,
    pub meters: Arc<Meters>,
    pub events: EventSink<EngineEvent>,
    pub settings: EngineSettings,
    pub thread_init: ThreadInit,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("cannot start an engine thread: {0}")]
    Spawn(#[from] std::io::Error),
}

/// Handle to the two threads. Dropping it shuts them down.
pub struct Engine {
    queue: Arc<Queue>,
    commands: mpsc::Sender<Command>,
    out: Emitter,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Engine {
    /// Starts the threads. No model is loaded and no audio is accepted yet.
    pub fn spawn(parts: EngineParts) -> Result<Self, EngineError> {
        Self::spawn_with_detectors(parts, Detectors::embedded())
    }

    /// Like [`Self::spawn`], with another voice detector, for tests.
    pub fn spawn_with_detectors(
        parts: EngineParts,
        detectors: Detectors,
    ) -> Result<Self, EngineError> {
        let EngineParts {
            frames,
            loader,
            meters,
            events,
            settings,
            thread_init,
        } = parts;
        let queue = Arc::new(Queue::new(QUEUE_CAPACITY, Overflow::DropOldest));
        let out = Emitter(events);
        let (commands, inbox) = mpsc::channel();
        // Built first: if a thread fails to start, dropping the engine ends the other one.
        let engine = Self {
            queue: queue.clone(),
            commands,
            out: out.clone(),
            threads: Mutex::default(),
        };
        engine.apply(settings);

        let mut segmentation = Segmentation::new(detectors, out.clone(), queue.clone(), meters);
        let init = thread_init.clone();
        engine.spawn_thread("engine worker", move || {
            let _ = guarded("thread setup", || init());
            segmentation.run(&frames, &inbox);
        })?;
        let commands = engine.commands.clone();
        engine.spawn_thread("transcription", move || {
            let _ = guarded("thread setup", || thread_init());
            transcription::run(&queue, &out, Some(&*loader), None, |margins| {
                let _ = commands.send(Command::Margins(margins));
            });
        })?;
        Ok(engine)
    }

    fn spawn_thread(
        &self,
        name: &str,
        work: impl FnOnce() + Send + 'static,
    ) -> Result<(), EngineError> {
        let handle = thread::Builder::new().name(name.into()).spawn(work)?;
        self.threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(handle);
        Ok(())
    }

    fn command(&self, command: Command) {
        if self.commands.send(command).is_err() {
            tracing::debug!("the engine is already shut down");
        }
    }
}

impl EngineControl for Engine {
    fn apply(&self, settings: EngineSettings) {
        self.queue.set_options(&settings);
        self.command(Command::Apply(settings));
    }

    fn start(&self) {
        self.command(Command::Start);
    }

    fn stop(&self) {
        self.command(Command::Stop);
    }

    fn load_model(&self, spec: ModelSpec) {
        self.queue.load(spec);
    }

    fn snapshot(&self) -> EngineSnapshot {
        self.queue.snapshot()
    }

    fn shutdown(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        for lost in self.queue.close() {
            self.out.dropped(lost, None);
        }
        let _ = self.commands.send(Command::Shutdown);
        let threads =
            std::mem::take(&mut *self.threads.lock().unwrap_or_else(PoisonError::into_inner));
        for thread in threads {
            while !thread.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            let name = thread.thread().name().unwrap_or_default().to_owned();
            if !thread.is_finished() {
                tracing::warn!(thread = name, "still busy at shutdown; not waiting for it");
            } else if thread.join().is_err() {
                tracing::error!(thread = name, "ended with a panic");
            }
        }
        // Still there only when the transcription thread did not end in time. If it ends later, it
        // finds that the utterance is taken and says nothing.
        if let Some(head) = self.queue.take_running() {
            self.out.dropped((head, DropReason::Shutdown), None);
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown(Duration::from_secs(2));
    }
}

/// Transcribes a stream from beginning to end and returns when the last event was sent.
///
/// The end is the first `StreamEnded`, or when all senders of `frames` are gone. Segmentation runs on
/// the calling thread and transcription on a second one. When transcription is slower than the source,
/// this function stops reading, so the source sees `Delivery::Full` and must deliver the same block
/// again; nothing is dropped here.
pub fn run_to_end(
    frames: &FrameReceiver,
    transcriber: Box<dyn Transcriber>,
    settings: &EngineSettings,
    detectors: Detectors,
    events: EventSink<EngineEvent>,
) -> Result<(), EngineError> {
    let queue = Arc::new(Queue::new(QUEUE_CAPACITY, Overflow::Wait));
    queue.set_options(settings);
    let out = Emitter(events);
    let mut segmentation = Segmentation::new(
        detectors,
        out.clone(),
        queue.clone(),
        Arc::new(Meters::new()),
    );
    segmentation.set_margins(transcriber.margins());
    segmentation.apply(settings.clone());
    segmentation.start();
    thread::scope(|scope| {
        let _finish = Finish(&queue);
        thread::Builder::new()
            .name("transcription".into())
            .spawn_scoped(scope, || {
                transcription::run(&queue, &out, None, Some(transcriber), |_| {});
            })?;
        loop {
            match frames.recv_timeout(Duration::from_secs(1)) {
                Ok(message) => {
                    let ended = matches!(message, FrameMessage::StreamEnded { .. });
                    segmentation.message(message);
                    if ended {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        segmentation.stop();
        Ok(())
    })
}

/// Lets the transcription thread end on every way out, because the scope waits for it.
struct Finish<'a>(&'a Queue);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}

/// Sends events. A panic in the receiver must not end an engine thread.
#[derive(Clone)]
struct Emitter(EventSink<EngineEvent>);

impl Emitter {
    fn send(&self, event: EngineEvent) {
        let _ = guarded("event receiver", || (self.0)(event));
    }

    fn dropped(&self, (utterance, reason): Lost, detail: Option<String>) {
        self.send(EngineEvent::Dropped {
            utterance: utterance.id,
            channel: utterance.channel,
            started_at: utterance.started_at,
            duration_ms: utterance.duration_ms,
            reason,
            detail,
        });
    }
}

/// Runs `work` and turns a panic into its message. The caller replaces or keeps the state that the
/// closure touched, so unwinding through it is safe.
fn guarded<T>(what: &str, work: impl FnOnce() -> T) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(work)).map_err(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".into());
        // Dropping the payload could panic again.
        std::mem::forget(panic);
        tracing::error!(what, message, "caught a panic");
        format!("{what} failed: {message}")
    })
}

fn millis(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}
