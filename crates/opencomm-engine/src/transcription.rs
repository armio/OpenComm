//! The transcription thread: owns the model and handles one utterance at a time.

use crate::{
    Emitter, guarded, millis,
    queue::{Queue, Utterance, Work},
};
use opencomm_core::{
    events::{DropReason, EngineEvent, TranscribedUtterance},
    status::ModelState,
    traits::{
        ModelSpec, SpeechMargins, SttError, TranscribeOptions, Transcriber, TranscriberLoader,
    },
};

struct Model {
    id: String,
    transcriber: Box<dyn Transcriber>,
}

/// Returns when the queue ends.
pub fn run(
    queue: &Queue,
    out: &Emitter,
    loader: Option<&dyn TranscriberLoader>,
    transcriber: Option<Box<dyn Transcriber>>,
    on_ready: impl Fn(SpeechMargins),
) {
    let mut model = transcriber.map(|transcriber| Model {
        id: transcriber.model_id().to_owned(),
        transcriber,
    });
    queue.set_loaded_model(model.as_ref().map(|m| m.id.clone()));
    while let Some(work) = queue.next() {
        match work {
            Work::Load(spec) => {
                if let Some(loader) = loader {
                    load(queue, out, loader, &spec, &mut model, &on_ready);
                }
            }
            Work::Transcribe {
                utterance,
                options,
                keep_audio,
            } => transcribe(out, model.as_mut(), utterance, &options, keep_audio),
        }
    }
    queue.set_loaded_model(None);
    let _ = guarded("unloading the model", || drop(model));
}

fn load(
    queue: &Queue,
    out: &Emitter,
    loader: &dyn TranscriberLoader,
    spec: &ModelSpec,
    model: &mut Option<Model>,
    on_ready: &impl Fn(SpeechMargins),
) {
    let report = |id: &str, state, error| {
        out.send(EngineEvent::Model {
            id: id.to_owned(),
            state,
            error,
        });
    };
    report(&spec.id, ModelState::Loading, None);
    let transcriber = guarded("loading the model", || loader.load(spec))
        .and_then(|result| result.map_err(|e| e.to_string()));
    match transcriber {
        Ok(transcriber) => {
            let margins = guarded("the margins of the model", || transcriber.margins());
            let old = model.replace(Model {
                id: spec.id.clone(),
                transcriber,
            });
            queue.set_loaded_model(Some(spec.id.clone()));
            on_ready(margins.unwrap_or_default());
            if let Some(old) = old {
                let id = old.id.clone();
                let _ = guarded("unloading the old model", || drop(old));
                if id != spec.id {
                    report(&id, ModelState::Downloaded, None);
                }
            }
            report(&spec.id, ModelState::Ready, None);
        }
        Err(error) => {
            tracing::error!(model = %spec.id, %error, "cannot load the speech model");
            report(&spec.id, ModelState::Failed, Some(error));
        }
    }
}

fn transcribe(
    out: &Emitter,
    model: Option<&mut Model>,
    utterance: Utterance,
    options: &TranscribeOptions,
    keep_audio: bool,
) {
    let Some(model) = model else {
        return out.dropped(&utterance, DropReason::NoModel, None);
    };
    out.send(EngineEvent::Transcribing {
        utterance: utterance.id,
        channel: utterance.channel,
    });
    let result = guarded("transcription", || {
        model.transcriber.transcribe(&utterance.samples, options)
    });
    let transcript = match result {
        Ok(Ok(transcript)) => transcript,
        Ok(Err(SttError::Cancelled)) if options.cancel.is_cancelled() => {
            return out.dropped(&utterance, DropReason::Cancelled, None);
        }
        Ok(Err(error)) => {
            tracing::error!(channel = %utterance.channel, %error, "transcription failed");
            return out.dropped(&utterance, DropReason::EngineError, Some(error.to_string()));
        }
        Err(panic) => return out.dropped(&utterance, DropReason::EngineError, Some(panic)),
    };
    if let Some(reason) = transcript.rejected {
        let detail = format!("{reason:?}: {}", transcript.text);
        return out.dropped(&utterance, DropReason::Filtered, Some(detail));
    }
    if transcript.text.trim().is_empty() {
        return out.dropped(&utterance, DropReason::Filtered, Some("empty".into()));
    }
    out.send(EngineEvent::Transcribed(TranscribedUtterance {
        utterance: utterance.id,
        channel: utterance.channel,
        started_at: utterance.started_at,
        duration_ms: utterance.duration_ms,
        latency_ms: millis(utterance.delay_before + utterance.queued_at.elapsed()),
        transcript,
        continued: utterance.continued,
        audio: keep_audio.then(|| utterance.samples.into()),
    }));
}
