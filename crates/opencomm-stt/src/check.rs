//! The second opinion on a text from a model that gives no confidence value.
//!
//! A model that guesses gives another answer when the audio is cut a little differently. For Cohere
//! this is the only measure found that separates wrong messages from correct ones.

use crate::{engine::MIN_SAMPLES, filter};
use opencomm_core::{
    SAMPLE_RATE_HZ,
    traits::{SegmentMargins, TranscribeOptions},
};
use std::time::Duration;

/// Taken off the audio before and after the speech at most. The Cohere models get 700 and 500 ms.
const TRIM_START_MS: u32 = 250;
const TRIM_END_MS: u32 = 200;
/// Stays on each side in any case. The first sound of a word can lie before the first speech frame: with
/// a pre-roll of 100 ms and nothing kept, "Listo." became "store.".
const KEEP_MS: u32 = 300;
/// A smaller cut hardly changes the answer, so the check would only cost time.
const MIN_TRIM_MS: u32 = 200;
/// Silence before and after the audio for [`padded`].
const PADDING: usize = SAMPLE_RATE_HZ as usize / 2;
/// Share of the letters that may differ between two answers that say the same.
const MAX_DIFFERENCE: f32 = 1.0 / 3.0;
/// The same for the third answer, which is nearly always the same text when the first one is correct.
const MAX_DIFFERENCE_THIRD: f32 = 0.1;
/// A text of so few words is marked only when a third decode does not confirm it.
const SHORT_WORDS: usize = 4;
/// The second decode begins only when the first one took no longer than this: a slow computer has no
/// time for it. The third one has twice the time, because both together take as long as two decodes.
const BUDGET: Duration = Duration::from_secs(1);

/// The same speech with a little less audio around it. `None` when there is too little to cut.
fn trimmed(audio: &[f32], margins: SegmentMargins) -> Option<&[f32]> {
    let start = margins.before_ms.saturating_sub(KEEP_MS).min(TRIM_START_MS);
    let end = margins.after_ms.saturating_sub(KEEP_MS).min(TRIM_END_MS);
    if start + end < MIN_TRIM_MS {
        return None;
    }
    let samples = |ms: u32| ms as usize * SAMPLE_RATE_HZ as usize / 1000;
    audio
        .get(samples(start)..audio.len().saturating_sub(samples(end)))
        .filter(|audio| audio.len() >= MIN_SAMPLES)
}

/// With silence before and after it.
pub(crate) fn padded(audio: &[f32]) -> Vec<f32> {
    let mut padded = vec![0.0; audio.len() + 2 * PADDING];
    padded[PADDING..PADDING + audio.len()].copy_from_slice(audio);
    padded
}

/// Whether the model says something else when it hears the same speech again.
///
/// `text` is its answer for `audio`, and `decode` runs it on other audio until its second argument
/// says that it must stop. `decode` gives `None` when the run failed or was stopped, which says nothing
/// about the text. `spent` is the time since the first decode began.
///
/// Other speech is more important than this check: as soon as some waits, a running decode is told to stop
/// and no other one begins. The text then counts as if there had been no check.
///
/// Measured with Cohere Transcribe 2 through the engine on 1256 clips, most of them noisy: marks 60 of
/// 149 messages with half of the words wrong or more, and 3 of 788 correct ones. All 3 are among the
/// 429 correct short commands. Without the third decode it is 67, and 20 short commands. The check
/// does not find a wrong word that the model hears the same way twice, such as "Yeah." for "Go.".
pub(crate) fn is_doubtful(
    text: &str,
    audio: &[f32],
    options: &TranscribeOptions,
    spent: impl Fn() -> Duration,
    mut decode: impl FnMut(&[f32], &(dyn Fn() -> bool + Sync)) -> Option<String>,
) -> bool {
    let other_speech_waits = || options.other_speech.is_waiting();
    let must_stop = || options.cancel.is_cancelled() || other_speech_waits();
    if !options.double_check || other_speech_waits() || spent() > BUDGET {
        return false;
    }
    let Some(trimmed) = trimmed(audio, options.margins) else {
        return false;
    };
    let mut differs = |audio: &[f32], limit: f32| {
        decode(audio, &must_stop).is_some_and(|other| {
            // Now and then the model writes a correct Spanish call in Japanese letters by its sound.
            !filter::is_foreign_script(&other) && filter::difference(text, &other) >= limit
        })
    };
    if !differs(trimmed, MAX_DIFFERENCE) {
        return false;
    }
    if filter::word_count(text) > SHORT_WORDS {
        return true;
    }
    // One other sound is a large part of a short text, so there a single different answer is weak.
    if other_speech_waits() {
        return false;
    }
    // Without time for a third one it counts.
    spent() > 2 * BUDGET || differs(&padded(audio), MAX_DIFFERENCE_THIRD)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencomm_core::traits::SpeechWaiting;

    const WIDE: SegmentMargins = SegmentMargins {
        before_ms: 700,
        after_ms: 500,
    };

    fn options(margins: SegmentMargins) -> TranscribeOptions {
        TranscribeOptions {
            double_check: true,
            margins,
            ..Default::default()
        }
    }

    /// Two seconds; each sample is its own index.
    fn audio() -> Vec<f32> {
        (0..32_000).map(|i| i as f32).collect()
    }

    /// Runs the check with these answers. Returns the result and how many of them were used.
    fn check(text: &str, options: &TranscribeOptions, answers: &[Option<&str>]) -> (bool, usize) {
        let mut used = 0;
        let doubtful = is_doubtful(
            text,
            &audio(),
            options,
            || Duration::ZERO,
            |_, _| {
                used += 1;
                answers[used - 1].map(str::to_owned)
            },
        );
        (doubtful, used)
    }

    #[test]
    fn only_a_part_of_the_real_margins_is_cut() {
        let audio = audio();
        let cut = |before_ms, after_ms| {
            let margins = SegmentMargins {
                before_ms,
                after_ms,
            };
            trimmed(&audio, margins).map(|a| (a[0] as usize / 16, (32_000 - a.len()) / 16))
        };
        // Taken off before the speech, and in total.
        assert_eq!(cut(700, 500), Some((250, 450)));
        assert_eq!(cut(1000, 1000), Some((250, 450)));
        assert_eq!(cut(400, 500), Some((100, 300)));
        assert_eq!(cut(100, 500), Some((0, 200)));
        assert_eq!(cut(700, 0), Some((250, 250)));
        for (before, after) in [(0, 0), (100, 200), (300, 200), (300, 499), (350, 400)] {
            assert_eq!(cut(before, after), None, "{before} {after}");
        }
        for (before, after) in (0..=1000).step_by(50).flat_map(|b| [(b, 500), (b, 1000)]) {
            if let Some((start, total)) = cut(before, after) {
                assert!(start == 0 || start + KEEP_MS as usize <= before as usize);
                assert!(total - start + KEEP_MS as usize <= after as usize);
            }
        }
        // The model needs half a second, and lying margins must not panic.
        assert_eq!(trimmed(&audio[..15_000], WIDE), None);
        assert_eq!(trimmed(&audio[..100], WIDE), None);
        assert_eq!(trimmed(&[], WIDE), None);
    }

    #[test]
    fn a_different_answer_makes_a_text_doubtful() {
        let long = "Go away, Ken. Sorry, man.";
        let wide = options(WIDE);
        assert_eq!(
            check(long, &wide, &[Some("Go away, James. Love it, all.")]),
            (true, 1)
        );
        assert_eq!(
            check(long, &wide, &[Some("go away ken, sorry man")]),
            (false, 1)
        );
        assert_eq!(check(long, &wide, &[Some("")]), (true, 1));
        // A run that failed says nothing.
        assert_eq!(check(long, &wide, &[None]), (false, 1));
    }

    #[test]
    fn a_short_text_gets_a_third_decode() {
        let wide = options(WIDE);
        for (third, doubtful) in [
            (Some("Copiado"), false),
            (Some("Cuidado."), true),
            (Some("Yeah."), true),
            (Some(""), true),
            (Some("コピアド。"), false),
            (None, false),
        ] {
            let result = check("Copiado.", &wide, &[Some("Could be out."), third]);
            assert_eq!(result, (doubtful, 2), "{third:?}");
        }
        assert_eq!(check("Copiado.", &wide, &[Some("copiado")]), (false, 1));
        for (text, runs) in [
            ("Cambia la batería, dale.", 2),
            ("Cambia la batería ya, dale.", 1),
        ] {
            let (_, used) = check(text, &wide, &[Some(""), Some("")]);
            assert_eq!(used, runs, "{text}");
        }
    }

    #[test]
    fn the_same_call_in_japanese_letters_is_no_other_text() {
        let wide = options(WIDE);
        for (text, second) in [
            ("Copiado. Stand by.", "コピアドスタンバイ。"),
            ("Stand by para el Q-42.", "スタンバイからEQ42."),
            ("Recibido.", "よし、ビール。"),
        ] {
            assert_eq!(check(text, &wide, &[Some(second)]), (false, 1), "{text}");
        }
    }

    #[test]
    fn the_check_is_left_out_when_it_may_not_run() {
        let other = &[Some("something else"), Some("something else")][..];
        assert_eq!(check("Listo.", &options(WIDE), other), (true, 2));
        let off = TranscribeOptions {
            double_check: false,
            ..options(WIDE)
        };
        assert_eq!(check("Listo.", &off, other), (false, 0));
        let busy = options(WIDE);
        busy.other_speech.set(true);
        assert_eq!(check("Listo.", &busy, other), (false, 0));
        let short_margins = options(SegmentMargins {
            before_ms: 100,
            after_ms: 200,
        });
        assert_eq!(check("Listo.", &short_margins, other), (false, 0));
        let slow = is_doubtful(
            "Listo.",
            &audio(),
            &options(WIDE),
            || BUDGET + Duration::from_millis(1),
            |_, _| unreachable!("no time"),
        );
        assert!(!slow);
    }

    /// Speech arrives while decode number `during` runs. A decode that is told to stop gives no answer,
    /// like the model; one that `finishes` had its answer just before. Returns the result and the number
    /// of decodes that began.
    fn interrupted(text: &str, during: usize, finishes: bool) -> (bool, usize) {
        let waiting = SpeechWaiting::default();
        let options = TranscribeOptions {
            other_speech: waiting.clone(),
            ..options(WIDE)
        };
        let mut runs = 0;
        let doubtful = is_doubtful(
            text,
            &audio(),
            &options,
            || Duration::ZERO,
            |_, must_stop| {
                runs += 1;
                assert!(!must_stop(), "nothing waits yet");
                if runs == during {
                    waiting.set(true);
                    assert!(must_stop(), "decode {runs} goes on although speech waits");
                }
                (finishes || !must_stop()).then(|| "store.".into())
            },
        );
        (doubtful, runs)
    }

    #[test]
    fn a_check_gives_way_to_other_speech() {
        let long = "Cambia la batería ya, dale.";
        // A stopped decode is no answer, so the text stays as it is.
        assert_eq!(interrupted("Listo.", 1, false), (false, 1));
        assert_eq!(interrupted("Listo.", 2, false), (false, 2));
        assert_eq!(interrupted(long, 1, false), (false, 1));
        // The second answer came in time. A long text needs no other one, a short text does not get it.
        assert_eq!(interrupted(long, 1, true), (true, 1));
        assert_eq!(interrupted("Listo.", 1, true), (false, 1));
        // Nothing arrived.
        assert_eq!(interrupted("Listo.", 0, false), (true, 2));
    }

    #[test]
    fn a_cancelled_transcription_stops_its_check() {
        let options = options(WIDE);
        let doubtful = is_doubtful(
            "Listo.",
            &audio(),
            &options,
            || Duration::ZERO,
            |_, must_stop| {
                assert!(!must_stop());
                options.cancel.cancel();
                assert!(must_stop());
                None
            },
        );
        assert!(!doubtful);
    }

    #[test]
    fn without_time_for_a_third_decode_the_second_one_counts() {
        let spent = std::cell::Cell::new(BUDGET);
        let mut runs = 0;
        let doubtful = is_doubtful(
            "Listo.",
            &audio(),
            &options(WIDE),
            || spent.get(),
            |_, _| {
                runs += 1;
                spent.set(2 * BUDGET + Duration::from_millis(1));
                Some("store.".into())
            },
        );
        assert_eq!((doubtful, runs), (true, 1));
    }
}
