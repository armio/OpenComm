//! The transcription thread: owns the model and handles one utterance at a time.

use crate::{
    Emitter, guarded, millis,
    queue::{Queue, Utterance, Work},
};
use opencomm_core::{
    events::{DropReason, EngineEvent, TranscribedUtterance},
    status::{ModelBackend, ModelState},
    traits::{
        ModelSpec, SpeechMargins, SttError, TranscribeOptions, Transcriber, TranscriberLoader,
        Transcript,
    },
};
use std::time::{Duration, Instant};

/// When the graphics processor fails again this soon after the model was loaded again, a third load
/// would only cost time: the processor takes over.
const RELOAD_HELPS_FOR: Duration = Duration::from_secs(60);

struct Model {
    id: String,
    /// `None` for a model that came without a loader. It cannot be loaded again.
    spec: Option<ModelSpec>,
    transcriber: Box<dyn Transcriber>,
    backend: Option<ModelBackend>,
    /// When it was loaded again after a failure of the graphics processor.
    reloaded: Option<Instant>,
    /// Loaded with `load_on_processor`, so there is nothing left to try.
    last_resort: bool,
}

struct Worker<'a, F> {
    queue: &'a Queue,
    out: &'a Emitter,
    loader: Option<&'a dyn TranscriberLoader>,
    on_ready: F,
    model: Option<Model>,
}

/// Returns when the queue ends.
pub fn run(
    queue: &Queue,
    out: &Emitter,
    loader: Option<&dyn TranscriberLoader>,
    transcriber: Option<Box<dyn Transcriber>>,
    on_ready: impl Fn(SpeechMargins),
) {
    let mut worker = Worker {
        queue,
        out,
        loader,
        on_ready,
        model: None,
    };
    if let Some(transcriber) = transcriber {
        let id = transcriber.model_id().to_owned();
        worker.install(id, None, transcriber, false);
    }
    while let Some(work) = queue.next() {
        match work {
            Work::Load(spec) => worker.load(&spec),
            Work::TooLate(late) => {
                for lost in late {
                    out.dropped(lost, None);
                }
            }
            Work::Transcribe {
                utterance,
                options,
                keep_audio,
            } => worker.transcribe(utterance, &options, keep_audio),
        }
    }
    worker.unload();
}

impl<F: Fn(SpeechMargins)> Worker<'_, F> {
    fn report(&self, id: &str, state: ModelState, error: Option<String>) {
        self.out.send(EngineEvent::Model {
            id: id.to_owned(),
            state,
            error,
        });
    }

    /// Makes this the model in use and returns the one before.
    fn install(
        &mut self,
        id: String,
        spec: Option<ModelSpec>,
        transcriber: Box<dyn Transcriber>,
        last_resort: bool,
    ) -> Option<Model> {
        let margins = guarded("the margins of the model", || transcriber.margins());
        let backend = guarded("the backend of the model", || transcriber.backend())
            .ok()
            .flatten();
        self.queue.set_loaded_model(Some(id.clone()), backend);
        let old = self.model.replace(Model {
            id,
            spec,
            transcriber,
            backend,
            reloaded: None,
            last_resort,
        });
        (self.on_ready)(margins.unwrap_or_default());
        old
    }

    fn unload(&mut self) {
        self.queue.set_loaded_model(None, None);
        let model = self.model.take();
        let _ = guarded("unloading the model", || drop(model));
    }

    fn load(&mut self, spec: &ModelSpec) {
        let Some(loader) = self.loader else {
            return;
        };
        self.report(&spec.id, ModelState::Loading, None);
        let mut reason = None;
        let mut result = attempt(|| loader.load(spec));
        if let Err(SttError::Backend(error)) = &result {
            tracing::error!(model = %spec.id, %error, "the graphics processor cannot be used; using the processor");
            reason = Some(error.clone());
            result = attempt(|| loader.load_on_processor(spec));
        }
        match result {
            Ok(transcriber) => {
                let old = self.install(
                    spec.id.clone(),
                    Some(spec.clone()),
                    transcriber,
                    reason.is_some(),
                );
                if let Some(old) = old {
                    let id = old.id.clone();
                    let _ = guarded("unloading the old model", || drop(old));
                    if id != spec.id {
                        self.report(&id, ModelState::Downloaded, None);
                    }
                }
                self.report(&spec.id, ModelState::Ready, reason);
            }
            Err(error) => {
                let error = error.to_string();
                tracing::error!(model = %spec.id, %error, "cannot load the speech model");
                self.report(&spec.id, ModelState::Failed, Some(error));
            }
        }
    }

    fn transcribe(&mut self, utterance: Utterance, options: &TranscribeOptions, keep_audio: bool) {
        if self.model.is_none() {
            return self.lost(DropReason::NoModel, None);
        }
        self.out.send(EngineEvent::Transcribing {
            utterance: utterance.id,
            channel: utterance.channel,
        });
        let transcript = match self.decode(&utterance.samples, options) {
            Ok(transcript) => transcript,
            Err(_) if options.cancel.is_cancelled() => {
                return self.lost(DropReason::Shutdown, None);
            }
            Err(error) => {
                tracing::error!(channel = %utterance.channel, %error, "transcription failed");
                return self.lost(DropReason::EngineError, Some(error.to_string()));
            }
        };
        if let Some(reason) = transcript.rejected {
            let detail = format!("{reason:?}: {}", transcript.text);
            return self.lost(DropReason::Filtered, Some(detail));
        }
        // Empty and unclear: somebody spoke, and the model understood nothing.
        if transcript.text.trim().is_empty() && !transcript.unclear {
            return self.lost(DropReason::Filtered, Some("empty".into()));
        }
        // `shutdown` gave up waiting and has reported it.
        if self.queue.take_running().is_none() {
            return;
        }
        self.out
            .send(EngineEvent::Transcribed(TranscribedUtterance {
                utterance: utterance.id,
                channel: utterance.channel,
                started_at: utterance.started_at,
                duration_ms: utterance.duration_ms,
                latency_ms: millis(utterance.age(Instant::now())),
                transcript,
                continued: utterance.continued,
                audio: keep_audio.then(|| utterance.samples.into()),
            }));
    }

    /// Reports the end of the running utterance, unless `shutdown` did it already.
    fn lost(&self, reason: DropReason, detail: Option<String>) {
        if let Some(head) = self.queue.take_running() {
            self.out.dropped((head, reason), detail);
        }
    }

    /// Runs the model. After a failure of the graphics processor its state can be broken for good
    /// (Metal refuses every later command), so the model is loaded again, and at last on the
    /// processor.
    fn decode(
        &mut self,
        samples: &[f32],
        options: &TranscribeOptions,
    ) -> Result<Transcript, SttError> {
        let mut recovered = false;
        loop {
            let Some(model) = &mut self.model else {
                return Err(SttError::Engine("no speech model is loaded".into()));
            };
            let result = attempt(|| model.transcriber.transcribe(samples, options));
            let Err(SttError::Backend(reason)) = &result else {
                return result;
            };
            let (Some(loader), Some(spec)) = (self.loader, model.spec.clone()) else {
                return result;
            };
            if model.last_resort || options.cancel.is_cancelled() {
                return result;
            }
            let again = !recovered
                && model
                    .reloaded
                    .is_none_or(|at| at.elapsed() > RELOAD_HELPS_FOR);
            tracing::error!(
                model = %spec.id,
                backend = ?model.backend,
                error = %reason,
                on_the_processor = !again,
                "the graphics processor failed; loading the model again"
            );
            self.recover(loader, &spec, reason, again)?;
            recovered = true;
        }
    }

    /// Replaces the broken model, on the graphics processor when `again`, else or when that fails on
    /// the processor.
    fn recover(
        &mut self,
        loader: &dyn TranscriberLoader,
        spec: &ModelSpec,
        reason: &str,
        again: bool,
    ) -> Result<(), SttError> {
        self.report(&spec.id, ModelState::Loading, None);
        // First, because two copies may not fit into the memory, which can be the cause.
        self.unload();
        if again {
            match attempt(|| loader.load(spec)) {
                Ok(transcriber) => {
                    self.install(spec.id.clone(), Some(spec.clone()), transcriber, false);
                    if let Some(model) = &mut self.model {
                        model.reloaded = Some(Instant::now());
                    }
                    self.report(&spec.id, ModelState::Ready, None);
                    return Ok(());
                }
                Err(error) => {
                    tracing::error!(model = %spec.id, %error, "cannot load the model again");
                }
            }
        }
        match attempt(|| loader.load_on_processor(spec)) {
            Ok(transcriber) => {
                self.install(spec.id.clone(), Some(spec.clone()), transcriber, true);
                self.report(&spec.id, ModelState::Ready, Some(reason.to_owned()));
                Ok(())
            }
            Err(error) => {
                tracing::error!(model = %spec.id, %error, "cannot load the model on the processor");
                self.report(&spec.id, ModelState::Failed, Some(error.to_string()));
                Err(error)
            }
        }
    }
}

/// A panic in the model becomes an ordinary error.
fn attempt<T>(work: impl FnOnce() -> Result<T, SttError>) -> Result<T, SttError> {
    guarded("the speech model", work).unwrap_or_else(|panic| Err(SttError::Engine(panic)))
}
