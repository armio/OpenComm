//! Real models on recorded comms. Needs `OPENCOMM_TEST_MODELS` (folder with the GGUF files) and
//! `OPENCOMM_TEST_CORPUS`. Run with `--nocapture` to see the numbers.

mod common;

use common::{canon, edits};
use opencomm_core::{
    status::ModelBackend,
    traits::{
        CancelToken, ModelSpec, RejectReason, SegmentMargins, SpeechMeasures, SttError,
        TranscribeOptions, Transcriber, TranscriberLoader,
    },
};
use opencomm_stt::{SpeechLoader, registry};
use std::{
    env,
    f32::consts::TAU,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

/// One model at a time: they are large, and the processor time is measured.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const VOCABULARY: &[&str] = &[
    "FOH",
    "LX",
    "LX cue",
    "cue",
    "standby",
    "A2",
    "RF",
    "in-ears",
    "playback",
    "go",
    "stage left",
    "stage right",
    "intermission",
    "blackout",
    "copy",
    "copiado",
    "telón",
    "inalámbrico",
    "micrófono",
    "monitor",
    "feedback",
    "wireless",
    "handheld",
    "sonido",
    "house lights",
];

/// Hard even without noise, because a Spanish voice reads English jargon (corpus README).
const NOT_GATED: &[&str] = &["mx02_lx_go", "mx07_a2_rf", "mx09_copy_foh"];

#[derive(serde::Deserialize)]
struct Manifest {
    utterances: Vec<Utterance>,
}

#[derive(serde::Deserialize)]
struct Utterance {
    id: String,
    lang: String,
    text_norm: String,
}

fn folder(variable: &str) -> Option<PathBuf> {
    let folder = env::var_os(variable).map(PathBuf::from);
    if folder.is_none() {
        eprintln!("skipped: {variable} is not set");
    }
    folder
}

/// `None` when the folder does not have this model.
fn load(models: &Path, id: &str) -> Option<Box<dyn Transcriber>> {
    let entry = registry::find(id).unwrap();
    let path = models.join(entry.file);
    if !path.exists() {
        eprintln!("skipped: {} does not exist", path.display());
        return None;
    }
    let spec = ModelSpec {
        id: id.into(),
        path,
        threads: 2,
    };
    let started = Instant::now();
    let model = SpeechLoader.load(&spec).unwrap();
    println!("{id}: loaded and warm after {:?}", started.elapsed());
    Some(model)
}

fn wav(path: &Path) -> Vec<f32> {
    let reader = hound::WavReader::open(path).unwrap();
    assert_eq!(
        (reader.spec().sample_rate, reader.spec().channels),
        (16_000, 1)
    );
    reader
        .into_samples::<i16>()
        .map(|s| f32::from(s.unwrap()) / 32_768.0)
        .collect()
}

fn cpu_seconds() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: the pointer is valid, and all zero is a valid `rusage`.
    let usage = unsafe {
        libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr());
        usage.assume_init()
    };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    seconds(usage.ru_utime) + seconds(usage.ru_stime)
}

/// Clips without speech: silence, noises, clicks, beeps, and music that leaks from the PA.
fn nonspeech(corpus: &Path) -> Vec<(&'static str, Vec<f32>)> {
    let bleed = wav(&corpus.join("nonspeech/pa_bleed_60s_16k.wav"));
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    };
    let mut clips = Vec::new();
    for (i, seconds) in [0.6f32, 1.5, 3.0, 6.0].into_iter().enumerate() {
        for take in 0..2 {
            let n = (seconds * 16_000.0) as usize;
            let time = |j: usize| j as f32 / 16_000.0 * TAU;
            clips.push(("silence", vec![0.0; n]));
            clips.push(("quiet noise", (0..n).map(|_| noise() * 0.0055).collect()));
            clips.push(("loud noise", (0..n).map(|_| noise() * 0.097).collect()));
            let mut low = 0.0;
            let brown = (0..n).map(|_| {
                low = 0.98 * low + 0.05 * noise();
                low
            });
            clips.push(("rumble", brown.collect()));
            let hum = |j| {
                let t = time(j) * 60.0;
                (t.sin() + 0.5 * (3.0 * t).sin() + 0.25 * (5.0 * t).sin()) * 0.056
            };
            clips.push(("hum", (0..n).map(|j| hum(j) + noise() * 0.002).collect()));
            let mut clicks: Vec<f32> = (0..n).map(|_| noise() * 0.001).collect();
            for k in 0..=(i + take) {
                let at = (k * 7919 + 1000 * take) % (n - 400);
                for j in 0..400 {
                    clicks[at + j] += noise() * 0.8 * (-(j as f32) / 60.0).exp();
                }
            }
            clips.push(("clicks", clicks));
            let beep =
                |j: usize| f32::from((j / 4000).is_multiple_of(2)) * (time(j) * 1000.0).sin() * 0.1;
            clips.push(("beep", (0..n).map(|j| beep(j) + noise() * 0.001).collect()));
            for k in 0..2 {
                let at = (i * 4 + take * 2 + k) * 52_000;
                clips.push(("music", bleed[at..at + n].to_vec()));
            }
        }
    }
    clips
}

fn check_model(id: &str, max_wer: f64) {
    let (Some(models), Some(corpus)) = (
        folder("OPENCOMM_TEST_MODELS"),
        folder("OPENCOMM_TEST_CORPUS"),
    ) else {
        return;
    };
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut model) = load(&models, id) else {
        return;
    };
    assert_eq!(model.model_id(), id);
    let options = TranscribeOptions {
        vocabulary: VOCABULARY.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    let manifest = std::fs::read(corpus.join("manifest.json")).unwrap();
    let manifest: Manifest = serde_json::from_slice(&manifest).unwrap();
    assert!(manifest.utterances.len() > 30);

    let (mut cpu, mut audio_s) = (0.0, 0.0);
    let (mut gate_errors, mut gate_words) = (0, 0);
    let (mut hidden, mut doubted) = (Vec::new(), 0);
    for variant in ["clean16k", "noisy10"] {
        for lang in ["en", "es", "mixed"] {
            let (mut errors, mut words) = (0, 0);
            for item in manifest.utterances.iter().filter(|u| u.lang == lang) {
                let audio = wav(&corpus.join(format!("utterances/{variant}/{}.wav", item.id)));
                let before = cpu_seconds();
                let transcript = model.transcribe(&audio, &options).unwrap();
                cpu += cpu_seconds() - before;
                audio_s += audio.len() as f64 / 16_000.0;
                let spanish = lang != "en";
                let expected = canon(&item.text_norm, spanish);
                let heard = canon(&transcript.text, spanish);
                let wrong = edits(&expected, &heard);
                let wrong = if transcript.rejected.is_some() {
                    expected.len()
                } else {
                    wrong
                };
                if transcript.unclear {
                    println!(
                        "  unclear {variant}/{}: {:?} {:?}",
                        item.id, transcript.text, transcript.confidence
                    );
                    doubted += usize::from(wrong == 0);
                }
                if let Some(reason) = transcript.rejected {
                    println!(
                        "  hidden {variant}/{}: {reason:?} {:?} {:?}",
                        item.id, transcript.text, transcript.confidence
                    );
                    if expected == heard {
                        hidden.push(format!("{variant}/{}", item.id));
                    }
                } else if wrong > 0 {
                    println!(
                        "  {wrong} wrong in {variant}/{}: {:?} {:?}",
                        item.id, transcript.text, transcript.confidence
                    );
                }
                errors += wrong;
                words += expected.len();
                if !NOT_GATED.contains(&item.id.as_str()) {
                    gate_errors += wrong;
                    gate_words += expected.len();
                }
            }
            println!(
                "{id} {variant} {lang}: WER {:.1} % of {words} words",
                percent(errors, words)
            );
        }
    }
    let wer = percent(gate_errors, gate_words);
    println!(
        "{id}: gated WER {wer:.1} %, {:.2} CPU s per second of audio ({audio_s:.0} s)",
        cpu / audio_s
    );

    let clips = nonspeech(&corpus);
    let (mut invented, mut unclear) = (0, 0);
    let mut shown = Vec::new();
    for (kind, audio) in &clips {
        let transcript = model.transcribe(audio, &options).unwrap();
        invented += usize::from(!transcript.text.is_empty());
        unclear += usize::from(transcript.unclear);
        if transcript.rejected.is_none() {
            shown.push(format!(
                "{kind}: {:?} {:?}",
                transcript.text, transcript.confidence
            ));
        }
    }
    println!(
        "{id}: {} clips without speech, {invented} with text, {} after the filter ({unclear} marked unclear): {shown:?}",
        clips.len(),
        shown.len()
    );

    assert!(
        wer <= max_wer,
        "word error rate {wer:.1} % is above {max_wer} %"
    );
    println!("{id}: {doubted} correct lines marked unclear");
    assert!(hidden.is_empty(), "correct text was hidden: {hidden:?}");
    assert!(shown.is_empty(), "text without speech: {shown:?}");
}

fn percent(part: usize, whole: usize) -> f64 {
    100.0 * part as f64 / whole.max(1) as f64
}

#[test]
fn cohere_transcribe_2_understands_comms() {
    check_model("cohere-transcribe-2", 7.0);
}

#[test]
fn parakeet_ultra_understands_comms() {
    check_model("parakeet-ultra", 5.0);
}

#[test]
fn cohere_nano_understands_comms() {
    check_model("cohere-nano", 7.0);
}

#[test]
fn odd_input_and_cancellation() {
    let (Some(models), Some(corpus)) = (
        folder("OPENCOMM_TEST_MODELS"),
        folder("OPENCOMM_TEST_CORPUS"),
    ) else {
        return;
    };
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let speech = wav(&corpus.join("utterances/clean16k/es13_long_director.wav"));
    for id in ["cohere-transcribe-2", "parakeet-ultra", "cohere-nano"] {
        let Some(mut model) = load(&models, id) else {
            continue;
        };
        let options = TranscribeOptions {
            // The model must survive entries that make no sense.
            vocabulary: vec![
                "FOH".into(),
                String::new(),
                "a\0b".into(),
                "ñ\u{1f39a}".into(),
                "x".repeat(5000),
            ],
            ..Default::default()
        };
        for (audio, expected) in [
            (vec![], RejectReason::TooShort),
            (vec![0.01], RejectReason::TooShort),
            (vec![0.0; 16_000], RejectReason::Silent),
            (vec![f32::NAN; 16_000], RejectReason::Silent),
        ] {
            let transcript = model.transcribe(&audio, &options).unwrap();
            assert_eq!(transcript.rejected, Some(expected));
        }
        let mut broken = speech[..64_000].to_vec();
        broken[1000] = f32::NAN;
        broken[2000] = f32::INFINITY;
        broken[3000] = -1e30;
        assert!(!model.transcribe(&broken, &options).unwrap().text.is_empty());

        // 30 s, the longest input.
        let mut long = speech.clone();
        long.extend_from_slice(&speech);
        long.truncate(30 * 16_000);
        let started = Instant::now();
        let transcript = model.transcribe(&long, &options).unwrap();
        let full = started.elapsed();
        assert_eq!(transcript.audio_ms, 30_000);
        assert!(!transcript.text.contains('\n') && transcript.text.len() > 100);

        let cancelled = |after: Duration, model: &mut dyn Transcriber| {
            let options = TranscribeOptions {
                cancel: CancelToken::default(),
                ..options.clone()
            };
            let token = options.cancel.clone();
            let canceller = std::thread::spawn(move || {
                std::thread::sleep(after);
                token.cancel();
            });
            let started = Instant::now();
            let result = model.transcribe(&long, &options);
            canceller.join().unwrap();
            (result, started.elapsed())
        };
        let (result, elapsed) = cancelled(Duration::from_millis(200), &mut *model);
        println!("{id}: 30 s take {full:?}, cancelled after {elapsed:?}");
        assert_eq!(result, Err(SttError::Cancelled));
        // The model works after a cancelled run.
        assert!(!model.transcribe(&speech, &options).unwrap().text.is_empty());
    }
}

/// The check marks this text. When other speech begins to wait during the second decode, the check has no
/// answer: the text comes without the mark, and the model goes on working.
#[test]
fn a_running_check_gives_way_to_other_speech() {
    let (Some(models), Some(corpus)) = (
        folder("OPENCOMM_TEST_MODELS"),
        folder("OPENCOMM_TEST_CORPUS"),
    ) else {
        return;
    };
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut model) = load(&models, "cohere-nano") else {
        return;
    };
    let mut audio = vec![0.0; 700 * 16];
    audio.extend(wav(&corpus.join("utterances/noisy3/es01_copiado.wav")));
    audio.extend(vec![0.0; 500 * 16]);
    let mut run = |double_check: bool, speech_after: Option<Duration>| {
        let options = TranscribeOptions {
            double_check,
            margins: SegmentMargins {
                before_ms: 700,
                after_ms: 500,
            },
            ..Default::default()
        };
        let waiting = options.other_speech.clone();
        let arrival = speech_after.map(|after| {
            std::thread::spawn(move || {
                std::thread::sleep(after);
                waiting.set(true);
            })
        });
        let started = Instant::now();
        let transcript = model.transcribe(&audio, &options).unwrap();
        let elapsed = started.elapsed();
        if let Some(arrival) = arrival {
            arrival.join().unwrap();
        }
        (transcript.text, transcript.unclear, elapsed)
    };
    let (text, unclear, once) = run(false, None);
    assert!(!unclear, "{text}");
    let (_, unclear, checked) = run(true, None);
    if checked < once * 2 {
        eprintln!("skipped: no check, the first decode takes {once:?} on this computer");
        return;
    }
    assert!(
        unclear,
        "the check does not mark {text:?} any more: choose another clip"
    );
    // In the middle of the second decode.
    let (stopped_text, unclear, stopped) = run(true, Some(once * 3 / 2));
    println!("one decode {once:?}, with check {checked:?}, stopped {stopped:?}");
    assert_eq!((stopped_text, unclear), (text.clone(), false));
    assert!(stopped < checked, "the check went on");
    let (again, unclear, _) = run(true, None);
    assert_eq!((again, unclear), (text, true), "the model works after it");
}

/// The same audio without a word: nothing at all when nobody spoke, "not understood" when the voice
/// detection is sure of a voice.
#[test]
fn speech_without_words_is_not_lost_in_silence() {
    let Some(models) = folder("OPENCOMM_TEST_MODELS") else {
        return;
    };
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let entry = registry::find("cohere-nano").unwrap();
    let spec = ModelSpec {
        id: entry.id.into(),
        path: models.join(entry.file),
        threads: 2,
    };
    if !spec.path.exists() {
        eprintln!("skipped: {} does not exist", spec.path.display());
        return;
    }
    let mut model = SpeechLoader.load_on_processor(&spec).unwrap();
    assert_eq!(model.backend(), Some(ModelBackend::Processor));
    let mut seed = 1u32;
    let noise: Vec<f32> = (0..24_000)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as f32 / 65_536.0 * 0.02 - 0.01
        })
        .collect();
    for (confidence, unclear) in [(None, false), (Some(0.7), false), (Some(0.95), true)] {
        let options = TranscribeOptions {
            speech: confidence.map(|confidence| SpeechMeasures {
                confidence,
                peak_dbfs: -40.0,
                noise_floor_dbfs: -45.0,
            }),
            ..Default::default()
        };
        let transcript = model.transcribe(&noise, &options).unwrap();
        assert_eq!(transcript.unclear, unclear, "{confidence:?} {transcript:?}");
        assert_eq!(transcript.rejected.is_none(), unclear);
        assert!(!unclear || transcript.text.is_empty());
    }
}
