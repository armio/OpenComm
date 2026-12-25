//! `transcribe-cpp` behind the `Transcriber` trait.
//!
//! On a Mac the model runs on the graphics processor (Metal), elsewhere on the processor.

use crate::{
    filter::{self, FilterConfig, Verdict},
    registry,
};
use opencomm_core::{
    SAMPLE_RATE_HZ,
    status::ModelBackend,
    traits::{
        CancelToken, ModelSpec, RejectReason, SpeechMargins, SttError, TranscribeOptions,
        Transcriber, TranscriberLoader, Transcript,
    },
};
use std::{
    fs::File,
    io::Read,
    path::Path,
    sync::{Once, mpsc},
    time::{Duration, Instant},
};
use transcribe_cpp as tc;

/// The model needs half a second. More padding makes it invent words.
const MIN_SAMPLES: usize = SAMPLE_RATE_HZ as usize / 2;
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// Silence before and after the audio for the second opinion.
const MARGIN: usize = SAMPLE_RATE_HZ as usize / 2;
/// Taken off the silence before and after the speech for [`SpeechEngine::is_stable`]. The margins of
/// the models that need it are longer.
const TRIM_START: usize = SAMPLE_RATE_HZ as usize / 4;
const TRIM_END: usize = SAMPLE_RATE_HZ as usize / 5;
/// The check of the text may add about this much to the delay of a message. A slow computer has no
/// time for it, and neither has a busy one.
const CHECK_BUDGET: Duration = Duration::from_secs(1);
/// Audio up to this length runs with [`SHORT_CONTEXT`].
const SHORT_AUDIO_MS: u32 = 8_000;
/// Tokens that a short utterance can use, several times more than anyone can say. Cohere sometimes
/// repeats itself until the context is full, and the other channels wait for it.
const SHORT_CONTEXT: i32 = 160;

/// Loads GGUF models. Chooses the filter thresholds from the registry entry of the model.
///
/// Messages of the native library go to the `log` crate with the target `transcribe_cpp`. Limit
/// that target to warnings: loading a model writes hundreds of lines at the info level.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpeechLoader;

impl TranscriberLoader for SpeechLoader {
    fn load(&self, spec: &ModelSpec) -> Result<Box<dyn Transcriber>, SttError> {
        Ok(Box::new(SpeechEngine::load(spec, tc::Backend::Auto)?))
    }

    fn load_on_processor(&self, spec: &ModelSpec) -> Result<Box<dyn Transcriber>, SttError> {
        Ok(Box::new(SpeechEngine::load(spec, tc::Backend::Cpu)?))
    }
}

/// The library gives the name of the first device, which is "MTL0" on a Mac and "CPU" elsewhere.
/// `None` for a name that a later version may bring.
fn backend_kind(name: &str) -> Option<ModelBackend> {
    let kind = name.trim_end_matches(|c: char| c.is_ascii_digit());
    match kind.to_ascii_lowercase().as_str() {
        "metal" | "mtl" | "vulkan" | "cuda" => Some(ModelBackend::Gpu),
        "cpu" | "blas" | "accel" => Some(ModelBackend::Processor),
        _ => {
            tracing::warn!(name, "unknown backend of the speech model");
            None
        }
    }
}

struct SpeechEngine {
    session: tc::Session,
    /// For short utterances, with a smaller context. Only for models that have a context.
    short_session: Option<tc::Session>,
    id: String,
    filter: FilterConfig,
    /// Token rows carry the probability of each token. Families without them refuse the request.
    token_rows: bool,
    vocabulary: bool,
    margins: SpeechMargins,
    backend: Option<ModelBackend>,
}

impl SpeechEngine {
    fn load(spec: &ModelSpec, backend: tc::Backend) -> Result<Self, SttError> {
        static LOGGING: Once = Once::new();
        LOGGING.call_once(tc::init_logging);

        let fail = |reason: String| SttError::Load {
            path: spec.path.clone(),
            reason,
        };
        let failed = |error: tc::Error| match error {
            tc::Error::Backend(reason) => SttError::Backend(reason),
            error => fail(explain(&error)),
        };
        check_header(&spec.path).map_err(fail)?;
        let started = Instant::now();
        let options = tc::ModelOptions {
            backend,
            ..Default::default()
        };
        let model = tc::Model::load_with(&spec.path, &options).map_err(failed)?;
        let capabilities = model.capabilities().map_err(failed)?;
        let session = |n_ctx| {
            let options = tc::SessionOptions {
                n_threads: i32::from(spec.threads.clamp(1, 16)),
                n_ctx,
                ..Default::default()
            };
            model.session_with(&options).map_err(failed)
        };
        let writes_loops = model.arch().starts_with("cohere");
        let filter = match registry::find(&spec.id) {
            Some(entry) => entry.filter.config(),
            None if model.arch() == "parakeet" => FilterConfig::parakeet(),
            None => FilterConfig::cohere(),
        };
        let mut engine = Self {
            session: session(0)?,
            short_session: writes_loops.then(|| session(SHORT_CONTEXT)).transpose()?,
            id: spec.id.clone(),
            filter,
            token_rows: capabilities.max_timestamp_kind == tc::TimestampKind::Token,
            vocabulary: model.supports(tc::Feature::Vocabulary),
            margins: registry::find(&spec.id).map_or_else(Default::default, |e| e.margins),
            backend: backend_kind(&model.backend()),
        };
        engine.warm_up().map_err(failed)?;
        tracing::info!(
            model = spec.id,
            backend = model.backend(),
            threads = spec.threads,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "speech model loaded"
        );
        Ok(engine)
    }

    /// Metal compiles its shaders on the first run, which takes seconds.
    fn warm_up(&mut self) -> Result<(), tc::Error> {
        let mut noise = 1u32;
        let audio: Vec<f32> = (0..SAMPLE_RATE_HZ)
            .map(|_| {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (noise >> 16) as f32 / 65_536.0 * 0.002 - 0.001
            })
            .collect();
        let options = self.run_options(Vec::new());
        let session = self.short_session.as_mut().unwrap_or(&mut self.session);
        match session.run(&audio, &options) {
            Ok(_) | Err(tc::Error::OutputTruncated { .. } | tc::Error::OutputRepetition { .. }) => {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn run_options(&self, vocabulary: Vec<String>) -> tc::RunOptions {
        tc::RunOptions {
            timestamps: if self.token_rows {
                tc::TimestampKind::Token
            } else {
                // `Auto` would compute times that nobody uses.
                tc::TimestampKind::None
            },
            vocabulary,
            ..Default::default()
        }
    }

    /// Cohere answers short music and applause with "Thank you.", "Yeah." or Japanese. With half a
    /// second of silence around the same audio it answers nothing, while spoken phrases stay
    /// (measured on 190 clips without speech and 39 spoken ones, with both sizes of the model).
    fn stays_with_silence_around(
        &mut self,
        audio: &[f32],
        options: &TranscribeOptions,
    ) -> Result<bool, SttError> {
        let mut padded = vec![0.0; audio.len() + 2 * MARGIN];
        padded[MARGIN..MARGIN + audio.len()].copy_from_slice(audio);
        let result = self.run(&padded, options);
        if options.cancel.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        // In doubt the message is shown.
        Ok(result.map_or(true, |t| t.text.chars().any(char::is_alphanumeric)))
    }

    /// Whether the model gives about the same text for audio with a little less silence around it.
    ///
    /// Cohere has no confidence value, and this is the only measure found that separates its wrong
    /// messages from the correct ones.
    fn is_stable(
        &mut self,
        text: &str,
        audio: &[f32],
        options: &TranscribeOptions,
    ) -> Result<bool, SttError> {
        let end = audio.len().saturating_sub(TRIM_END);
        let Some(trimmed) = audio
            .get(TRIM_START..end)
            .filter(|a| a.len() >= MIN_SAMPLES)
        else {
            return Ok(true);
        };
        let result = self.run(trimmed, options);
        if options.cancel.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        Ok(result.map_or(true, |t| !filter::are_different(text, &t.text)))
    }

    fn run(&mut self, audio: &[f32], options: &TranscribeOptions) -> tc::Result<tc::Transcript> {
        let vocabulary = if self.vocabulary {
            usable_terms(&options.vocabulary)
        } else {
            Vec::new()
        };
        let boosted = !vocabulary.is_empty();
        let run = self.run_options(vocabulary);
        let short = filter::samples_to_ms(audio.len()) <= SHORT_AUDIO_MS;
        let session = match &mut self.short_session {
            Some(session) if short => session,
            _ => &mut self.session,
        };
        match run_cancellable(session, audio, &run, &options.cancel) {
            Err(
                error @ (tc::Error::InvalidArgument(_)
                | tc::Error::Unsupported(_)
                | tc::Error::NotImplemented(_)),
            ) if boosted => {
                // A strange entry in the list must not cost a message.
                tracing::warn!(%error, "the model refused the vocabulary; it is off until the next load");
                self.vocabulary = false;
                let run = tc::RunOptions {
                    vocabulary: Vec::new(),
                    ..run
                };
                run_cancellable(session, audio, &run, &options.cancel)
            }
            result => result,
        }
    }
}

impl Transcriber for SpeechEngine {
    fn model_id(&self) -> &str {
        &self.id
    }

    fn margins(&self) -> SpeechMargins {
        self.margins
    }

    fn backend(&self) -> Option<ModelBackend> {
        self.backend
    }

    fn transcribe(
        &mut self,
        audio: &[f32],
        options: &TranscribeOptions,
    ) -> Result<Transcript, SttError> {
        if options.cancel.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        let mut transcript = Transcript {
            audio_ms: filter::samples_to_ms(audio.len()),
            ..Default::default()
        };
        let mut samples: Vec<f32> = audio
            .iter()
            .map(|x| {
                if x.is_finite() {
                    x.clamp(-8.0, 8.0)
                } else {
                    0.0
                }
            })
            .collect();
        transcript.rejected = filter::check_audio(&samples, &self.filter);
        if transcript.rejected.is_some() {
            return Ok(transcript);
        }
        if samples.len() < MIN_SAMPLES {
            samples.resize(MIN_SAMPLES, 0.0);
        }

        let started = Instant::now();
        let result = self.run(&samples, options);
        if options.cancel.is_cancelled() {
            return Err(SttError::Cancelled);
        }
        let (output, truncated) = match result {
            Ok(output) => (output, false),
            // Speech of at most 30 s fits, so the model wrote in a circle until the limit.
            Err(
                tc::Error::OutputTruncated { partial, .. }
                | tc::Error::OutputRepetition { partial, .. },
            ) => (partial.map(|p| *p).unwrap_or_default(), true),
            Err(tc::Error::Aborted { .. }) => return Err(SttError::Cancelled),
            // The graphics processor. The engine loads the model again.
            Err(tc::Error::Backend(reason)) => return Err(SttError::Backend(reason)),
            Err(error) => return Err(SttError::Engine(error.to_string())),
        };
        transcript.text = output.text.split_whitespace().collect::<Vec<_>>().join(" ");
        transcript.confidence = confidence(&output.tokens);
        let foreign = filter::is_foreign_script(&transcript.text);
        let mut verdict = filter::check_text(
            &transcript.text,
            transcript.audio_ms,
            transcript.confidence,
            &self.filter,
        );
        if !matches!(verdict, Verdict::Rejected(_))
            && transcript.confidence.is_none()
            // The answer to foreign text would change nothing when somebody spoke.
            && (filter::needs_second_opinion(&transcript.text)
                || foreign && !filter::is_confident(options.speech))
            && !self.stays_with_silence_around(&samples, options)?
        {
            verdict = Verdict::Rejected(RejectReason::Blocklist);
        }
        if matches!(verdict, Verdict::Good)
            && !truncated
            && !foreign
            && transcript.confidence.is_none()
            && started.elapsed() <= CHECK_BUDGET
            && !self.is_stable(&transcript.text, &samples, options)?
        {
            verdict = Verdict::Unclear;
        }
        transcript.decode_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        match verdict {
            Verdict::Rejected(reason) if filter::was_not_understood(reason, options.speech) => {
                tracing::debug!(?reason, text = transcript.text, "speech was not understood");
                transcript.unclear = true;
                transcript.text.clear();
            }
            Verdict::Rejected(reason) => transcript.rejected = Some(reason),
            Verdict::Good | Verdict::Unclear if foreign => {
                tracing::debug!(text = transcript.text, "text in a foreign script");
                transcript.unclear = true;
                transcript.text.clear();
            }
            Verdict::Good if !truncated => {}
            Verdict::Good | Verdict::Unclear => {
                transcript.unclear = true;
                filter::shorten(&mut transcript.text, transcript.audio_ms);
            }
        }
        Ok(transcript)
    }
}

/// `transcribe-cpp` has its own cancel token, so a helper thread forwards ours during the run.
fn run_cancellable(
    session: &mut tc::Session,
    audio: &[f32],
    options: &tc::RunOptions,
    cancel: &CancelToken,
) -> tc::Result<tc::Transcript> {
    let native = tc::CancelToken::new();
    session.set_cancel_token(&native);
    let result = std::thread::scope(|scope| {
        let (done, finished) = mpsc::channel::<()>();
        let forward = move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) = finished.recv_timeout(CANCEL_POLL) {
                if cancel.is_cancelled() {
                    native.cancel();
                    return;
                }
            }
        };
        let helper = std::thread::Builder::new()
            .name("stt-cancel".into())
            .spawn_scoped(scope, forward);
        if let Err(error) = helper {
            tracing::warn!(%error, "this transcription cannot be cancelled");
        }
        let result = session.run(audio, options);
        drop(done);
        result
    });
    session.clear_cancel_token();
    result
}

/// Catches the common mistakes before the native parser reads the file.
fn check_header(path: &Path) -> Result<(), String> {
    let mut magic = [0; 4];
    match File::open(path).and_then(|mut f| f.read_exact(&mut magic)) {
        Ok(()) if is_gguf(&magic) => Ok(()),
        Ok(()) => {
            Err("this is not a GGUF model file. Delete it and download the model again".into())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err("the file does not exist. Download the model again".into())
        }
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err("the file is empty. Delete it and download the model again".into())
        }
        Err(error) => Err(format!(
            "{error}. Check the permissions of the models folder"
        )),
    }
}

pub(crate) fn is_gguf(magic: &[u8]) -> bool {
    magic == b"GGUF"
}

fn explain(error: &tc::Error) -> String {
    let advice = match error {
        tc::Error::ModelFileNotFound(_) => "Download the model again",
        tc::Error::ModelLoad(_) | tc::Error::InvalidArgument(_) => {
            "The file is damaged or not a supported speech model. Delete it and download the model again"
        }
        tc::Error::OutOfMemory(_) => "Close other apps, or choose a smaller model",
        tc::Error::UnsupportedRole(_) => "This file is not a speech-to-text model. Choose another",
        _ => "Restart the app, or choose another model",
    };
    format!("{error}. {advice}")
}

fn usable_terms(vocabulary: &[String]) -> Vec<String> {
    vocabulary
        .iter()
        .map(|term| term.trim())
        .filter(|term| !term.is_empty() && !term.contains(char::is_control))
        .map(str::to_owned)
        .collect()
}

/// Mean probability of the tokens with a letter or a digit. Punctuation says nothing about the words.
fn confidence(tokens: &[tc::Token]) -> Option<f32> {
    let (sum, count) = tokens
        .iter()
        .filter(|t| t.p.is_finite() && t.text.chars().any(char::is_alphanumeric))
        .fold((0.0, 0u32), |(sum, n), t| {
            (sum + t.p.clamp(0.0, 1.0), n + 1)
        });
    (count > 0).then_some(sum / count as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_error(content: Option<&[u8]>) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        if let Some(content) = content {
            std::fs::write(&path, content).unwrap();
        }
        let spec = ModelSpec {
            id: "parakeet-ultra".into(),
            path,
            threads: 2,
        };
        match SpeechLoader.load(&spec) {
            Ok(_) => panic!("the file must not load"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn load_errors_say_what_to_do() {
        assert!(load_error(None).contains("does not exist. Download"));
        assert!(load_error(Some(b"")).contains("empty. Delete"));
        assert!(load_error(Some(b"<html>login</html>")).contains("not a GGUF"));
        let damaged = load_error(Some(b"GGUF\x03\0\0\0 and then nothing useful"));
        assert!(damaged.contains("download the model again"), "{damaged}");
    }

    #[test]
    fn a_backend_is_the_graphics_processor_or_the_processor() {
        for name in ["MTL0", "metal"] {
            assert_eq!(backend_kind(name), Some(ModelBackend::Gpu));
        }
        for name in ["CPU", "BLAS"] {
            assert_eq!(backend_kind(name), Some(ModelBackend::Processor));
        }
        assert_eq!(backend_kind("something new"), None);
    }

    #[test]
    fn vocabulary_entries_that_the_library_cannot_take_are_skipped() {
        let terms = [" FOH ", "", "a\0b", "in-ears"].map(String::from);
        assert_eq!(usable_terms(&terms), ["FOH", "in-ears"]);
    }

    #[test]
    fn the_engine_can_move_to_its_thread() {
        fn send<T: Send>() {}
        send::<SpeechEngine>();
    }
}
