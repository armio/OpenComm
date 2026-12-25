//! Decides whether a transcript is invented or unreliable text. Pure functions.
//!
//! Speech models write something for noise, music and very short sounds. The rules here come from
//! measurements on non-speech clips and on noisy comms. There are two answers besides "good":
//!
//! - rejected: nobody spoke, so there is no message
//! - unclear: somebody spoke, but the words are not reliable. The message is shown with a mark, so
//!   that the engineer knows that the channel spoke. Without any usable word its text is empty
//!
//! When in doubt the rules choose the weaker answer: hiding a real "go" is worse than showing one
//! stray "yeah".

use opencomm_core::{
    SAMPLE_RATE_HZ,
    config::Keyword,
    text::KeywordMatcher,
    traits::{RejectReason, SpeechMeasures},
};

/// From this confidence of the voice detection on, somebody spoke, also when the model finds no
/// words. Measured: music, singing, applause and crowds without a clear voice reach 0.75 at most (23
/// stretches that the detection took for speech), and 12 of 14 spoken lines that the filter dropped
/// are at 0.93 or above.
pub const CONFIDENT_SPEECH: f32 = 0.85;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Good,
    Unclear,
    Rejected(RejectReason),
}

/// Letters that a reliable transcript can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Letters {
    SpanishEnglish,
    Latin,
}

/// Thresholds for one model family.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilterConfig {
    /// Shorter audio is not transcribed.
    pub min_ms: u32,
    /// Audio whose loudest 20 ms are below this level is not transcribed. Only digital silence: how
    /// quiet speech can be is the decision of the gate of the channel.
    pub min_peak_rms_dbfs: f32,
    /// Below this confidence a text is unclear. Ignored for models that give no confidence.
    pub min_confidence: f32,
    /// Lowest confidence of a courtesy phrase that models also invent ("Thank you.").
    pub min_courtesy_confidence: f32,
    /// A text with other letters is unclear: on short sounds the models change to Russian,
    /// Japanese or Polish.
    pub letters: Letters,
    /// More is unclear. Audio shorter than one second counts as one second.
    pub max_words_per_s: f32,
    /// This many times the same word in a row is a loop, which is unclear.
    pub word_repeats: usize,
    /// This many times the same phrase of 2 to 8 words in a row is a loop, which is unclear.
    pub phrase_repeats: usize,
}

impl FilterConfig {
    /// The confidence is the mean probability of the tokens with a letter or a digit. The limit of
    /// 0.80 catches about a third of the misleading lines and no correct short command.
    pub const fn parakeet() -> Self {
        Self {
            min_ms: 200,
            min_peak_rms_dbfs: -90.0,
            min_confidence: 0.80,
            min_courtesy_confidence: 0.90,
            letters: Letters::SpanishEnglish,
            max_words_per_s: 7.0,
            word_repeats: 7,
            phrase_repeats: 5,
        }
    }

    /// Cohere gives no confidence, so only the text itself is judged. It gets into loops more
    /// easily than Parakeet, so the limits are lower.
    pub const fn cohere() -> Self {
        Self {
            letters: Letters::Latin,
            word_repeats: 4,
            phrase_repeats: 4,
            ..Self::parakeet()
        }
    }
}

/// Subtitle credits and video endings. Never said on comms; found anywhere in the text.
const CREDITS: &[&str] = &[
    "amara org",
    "subtitulos realizados",
    "subtitulos por la comunidad",
    "subtitulado por",
    "subtitles by",
    "subtitled by",
    "captioned by",
    "captioning by",
    "transcribed by",
    "transcription by",
    "gracias por ver el video",
    "gracias por ver este video",
    "thanks for watching",
    "thank you for watching",
    "thank you so much for watching",
    "suscribete al canal",
    "suscribete a nuestro canal",
    "like and subscribe",
    "please subscribe",
    "dont forget to subscribe",
    "nos vemos en el proximo video",
    "nos vemos en el siguiente video",
    "hasta el proximo video",
    "see you in the next video",
    "activa la campanita",
    "www alimmenta com",
    "all rights reserved",
];

/// Said on comms, but also invented. Compared with the whole text, and only rejected with a low
/// confidence. "Sí", "no", "ok" and "gracias" are not here: they are common answers.
const COURTESY: &[&str] = &[
    "thank you",
    "thank you very much",
    "thank you so much",
    "bye",
    "bye bye",
    "you",
    "so",
    "i",
    "the end",
    "yeah",
    "oh yeah",
    "hasta la proxima",
    "music",
    "musica",
    "applause",
    "aplausos",
];

/// Sounds, not words. Rejected when the text has nothing else.
const VOCAL: &[&str] = &[
    "uh", "um", "uhm", "mm", "hm", "hmm", "mhm", "ah", "oh", "eh", "ha", "huh",
];

/// Before the model runs.
pub fn check_audio(audio: &[f32], config: &FilterConfig) -> Option<RejectReason> {
    if audio.is_empty() || samples_to_ms(audio.len()) < config.min_ms {
        return Some(RejectReason::TooShort);
    }
    let frame = SAMPLE_RATE_HZ as usize / 50;
    let peak = audio
        .chunks(frame)
        .map(|f| f.iter().map(|x| x * x).sum::<f32>() / f.len() as f32)
        .fold(0.0, f32::max);
    (peak <= 0.0 || 10.0 * peak.log10() < config.min_peak_rms_dbfs).then_some(RejectReason::Silent)
}

/// After the model ran. `confidence` is `None` for models that do not give one.
pub fn check_text(
    text: &str,
    audio_ms: u32,
    confidence: Option<f32>,
    config: &FilterConfig,
) -> Verdict {
    if !text.chars().any(char::is_alphanumeric) {
        return Verdict::Rejected(RejectReason::Empty);
    }
    let words = words(text);
    let line = words.join(" ");
    let padded = format!(" {line} ");
    if CREDITS.iter().any(|c| padded.contains(&format!(" {c} "))) {
        return Verdict::Rejected(RejectReason::Blocklist);
    }
    if words.iter().all(|w| is_vocal(w)) {
        return Verdict::Rejected(RejectReason::Vocalization);
    }
    let below = |limit: f32| confidence.is_some_and(|c| c < limit);
    if below(config.min_courtesy_confidence) && COURTESY.contains(&line.as_str()) {
        return Verdict::Rejected(RejectReason::Blocklist);
    }
    let seconds = audio_ms.max(1000) as f32 / 1000.0;
    let unclear = below(config.min_confidence)
        || text.chars().any(|c| is_foreign(c, config.letters))
        || repeats(&words, config)
        || words.len() as f32 > config.max_words_per_s * seconds;
    if unclear {
        Verdict::Unclear
    } else {
        Verdict::Good
    }
}

/// The voice detection is sure that somebody spoke.
pub fn is_confident(speech: Option<SpeechMeasures>) -> bool {
    speech.is_some_and(|s| s.confidence >= CONFIDENT_SPEECH)
}

/// What to do when the model gave no usable text. Speech that disappears without a trace is worse
/// than a line that says "not understood", but only when it was speech. A sound such as "uh" is
/// neither: it was heard correctly and says nothing.
pub fn was_not_understood(reason: RejectReason, speech: Option<SpeechMeasures>) -> bool {
    matches!(reason, RejectReason::Empty | RejectReason::Blocklist) && is_confident(speech)
}

/// Most letters are Japanese, Russian and the like: an invention for a short sound, which says
/// nothing to anybody.
pub fn is_foreign_script(text: &str) -> bool {
    let letters = || text.chars().filter(|c| c.is_alphabetic());
    let foreign = letters().filter(|c| is_foreign(*c, Letters::Latin)).count();
    2 * foreign > letters().count()
}

/// A short phrase that models without a confidence invent for music and applause, but that is also a
/// real answer on comms. The text alone cannot tell, so the engine asks the model a second time.
pub(crate) fn needs_second_opinion(text: &str) -> bool {
    let line = words(text).join(" ");
    COURTESY.contains(&line.as_str())
        || ["ok", "okay", "はい"].contains(&line.as_str())
        || (!line.is_empty() && line.chars().all(|c| "うん".contains(c)))
}

/// Share of the letters that may differ between two decodes of the same speech.
///
/// Neither the voice detection nor the level nor the length of a text separates a wrong message from
/// a correct one. This does: a model that guesses gives another answer when the audio is cut a
/// little differently.
///
/// Measured with Cohere Transcribe 2 on 538 noisy and clean clips: marks 33 of 66 messages with half
/// of the words wrong or more, and 3 of 357 correct ones (three of 165 in the set that this value was
/// chosen on, none of 192 in the other). It does not find a wrong word that the model hears the same
/// way twice, such as "Yeah." for "Go.".
const MAX_DIFFERENCE: f32 = 1.0 / 3.0;

/// Whether two decodes of the same speech are different texts. Compares letters and digits without
/// spaces, so "stand by" and "Standby." are equal, and so are "Q42" and "cue forty two".
pub(crate) fn are_different(first: &str, second: &str) -> bool {
    let letters = |text: &str| words(text).concat().chars().collect::<Vec<_>>();
    let length = letters(first).len();
    let (first, second) = without_equal_numbers(first, second);
    let (second, first) = without_equal_numbers(&second, &first);
    distance(&letters(&first), &letters(&second)) as f32 >= MAX_DIFFERENCE * length.max(1) as f32
}

/// Takes the numbers with digits in the first text, each with the letters or the word before it, out
/// of both texts when the second one has the same number, in digits or in words.
fn without_equal_numbers(first: &str, second: &str) -> (String, String) {
    let mut second = second.to_owned();
    let mut rest: Vec<&str> = Vec::new();
    for word in first.split_whitespace() {
        let has = |test: fn(&char) -> bool| word.chars().any(|c| test(&c));
        if has(char::is_ascii_digit) {
            let before = rest.last().copied().filter(|_| !has(|c| c.is_alphabetic()));
            let term = format!("{} {word}", before.unwrap_or_default());
            let matcher = KeywordMatcher::new(&[Keyword::new(term)]);
            if let Some(hit) = matcher.find(&second).first() {
                second.replace_range(hit.start..hit.end, " ");
                if before.is_some() {
                    rest.pop();
                }
                continue;
            }
        }
        rest.push(word);
    }
    (rest.join(" "), second)
}

/// Levenshtein distance.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let (mut diagonal, mut left) = (i, i + 1);
        for (cell, y) in row
            .iter_mut()
            .zip(std::iter::once(None).chain(b.iter().map(Some)))
        {
            let above = *cell;
            if let Some(y) = y {
                left = (above + 1)
                    .min(left + 1)
                    .min(diagonal + usize::from(x != y));
                diagonal = above;
            }
            *cell = left;
        }
    }
    row.last().copied().unwrap_or_default()
}

/// A loop can be thousands of characters long. Keeps as much as anyone can say in the time.
pub(crate) fn shorten(text: &mut String, audio_ms: u32) {
    let limit = (audio_ms as usize * 30 / 1000).max(200);
    if let Some((end, _)) = text.char_indices().nth(limit) {
        let end = text[..end].rfind(' ').unwrap_or(end);
        text.truncate(end);
        text.push('\u{2026}');
    }
}

pub(crate) fn samples_to_ms(samples: usize) -> u32 {
    u32::try_from(samples as u64 * 1000 / u64::from(SAMPLE_RATE_HZ)).unwrap_or(u32::MAX)
}

fn is_foreign(c: char, letters: Letters) -> bool {
    // "2º" and "1ª" are normal in Spanish.
    if !c.is_alphabetic() || c.is_ascii_alphabetic() || matches!(c, 'º' | 'ª') {
        return false;
    }
    match letters {
        Letters::SpanishEnglish => !"áéíóúüñç".contains(c) && !"ÁÉÍÓÚÜÑÇ".contains(c),
        Letters::Latin => !matches!(
            c,
            '\u{c0}'..='\u{24f}' | '\u{1e00}'..='\u{1eff}' | '\u{fb00}'..='\u{fb06}'
        ),
    }
}

/// Lower case words without accents and apostrophes.
fn words(text: &str) -> Vec<String> {
    let folded: String = text
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}' | '\u{300}'..='\u{36f}'))
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            c => c,
        })
        .collect();
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_vocal(word: &str) -> bool {
    let letters: Vec<char> = word.chars().collect();
    let drawn_out = letters.len() >= 4
        && letters.windows(3).any(|w| w[0] == w[1] && w[1] == w[2])
        && letters.iter().all(|c| "aeiouhm".contains(*c));
    drawn_out || VOCAL.contains(&word)
}

fn repeats(words: &[String], config: &FilterConfig) -> bool {
    (1..=8).any(|n| {
        let limit = if n == 1 {
            config.word_repeats
        } else {
            config.phrase_repeats
        };
        (0..words.len()).any(|start| {
            let mut chunks = words[start..].chunks_exact(n);
            let Some(first) = chunks.next() else {
                return false;
            };
            1 + chunks.take_while(|c| *c == first).count() >= limit
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: FilterConfig = FilterConfig::parakeet();
    const C: FilterConfig = FilterConfig::cohere();

    #[test]
    fn keeps_short_commands_in_both_languages() {
        for text in [
            "Go.",
            "Copy.",
            "Standby.",
            "Hold, hold.",
            "Go, go, go!",
            "Q42, go.",
            "Clear",
            "No.",
            "Yes.",
            "Okay.",
            "Oh no",
            "Copiado.",
            "Dale.",
            "Listo.",
            "Sí.",
            "No, no, no.",
            "Dale, dale, dale.",
            "Gracias.",
            "¡Súbele!",
            "Ya.",
            "FOH",
            "2",
            "2º",
        ] {
            let parakeet = check_text(text, 500, Some(0.81), &P);
            assert_eq!(parakeet, Verdict::Good, "{text}");
            assert_eq!(check_text(text, 500, None, &C), Verdict::Good, "{text}");
        }
    }

    #[test]
    fn keeps_line_checks_and_near_misses() {
        for text in [
            "Check one two, check one two, check one two.",
            "Uno, dos, uno, dos, uno, dos.",
            "Nin\u{303}o al escenario",
            "Gracias por ver eso, ajústalo ya",
            "The house plays the copyright notice",
            "Ah, okay, the monitors",
        ] {
            let parakeet = check_text(text, 6000, Some(0.95), &P);
            assert_eq!(parakeet, Verdict::Good, "{text}");
            assert_eq!(check_text(text, 6000, None, &C), Verdict::Good, "{text}");
        }
    }

    #[test]
    fn rejects_text_without_speech() {
        use RejectReason::*;
        for (text, reason) in [
            ("", Empty),
            (" ... ", Empty),
            ("♪♪", Empty),
            ("Uh", Vocalization),
            ("Mm-hmm.", Vocalization),
            ("Aaaaaah", Vocalization),
            ("Ha ha", Vocalization),
            ("¡Gracias por ver el video!", Blocklist),
            (
                "Subtítulos realizados por la comunidad de Amara.org",
                Blocklist,
            ),
            ("Thanks for watching!", Blocklist),
        ] {
            let rejected = Verdict::Rejected(reason);
            assert_eq!(check_text(text, 4000, Some(0.99), &P), rejected, "{text}");
            assert_eq!(check_text(text, 4000, Some(0.5), &P), rejected, "{text}");
            assert_eq!(check_text(text, 4000, None, &C), rejected, "{text}");
        }
    }

    #[test]
    fn unreliable_text_is_unclear_and_not_hidden() {
        for text in [
            "la la la la la la la",
            "ya está listo ya está listo ya está listo ya está listo ya está listo",
            "Пяу.",
            "やれ。",
            "go go やれ",
        ] {
            let parakeet = check_text(text, 9000, Some(0.99), &P);
            assert_eq!(parakeet, Verdict::Unclear, "{text}");
            assert_eq!(check_text(text, 9000, None, &C), Verdict::Unclear, "{text}");
        }
    }

    #[test]
    fn the_families_have_their_own_limits() {
        // Four times is a loop for Cohere, five for a phrase from Parakeet.
        for text in ["Go, go, go, go.", "One two, one two, one two, one two."] {
            assert_eq!(check_text(text, 3000, Some(0.95), &P), Verdict::Good);
            assert_eq!(check_text(text, 3000, None, &C), Verdict::Unclear);
        }
        // Eight different words, four times.
        let phrase = "sube el monitor y baja la guitarra ahora ".repeat(4);
        assert_eq!(check_text(&phrase, 30_000, None, &C), Verdict::Unclear);
        // Parakeet changes to other languages with Latin letters.
        for text in ["Speram nie będzie.", "Björn al escenario"] {
            assert_eq!(check_text(text, 3000, Some(0.95), &P), Verdict::Unclear);
            assert_eq!(check_text(text, 3000, None, &C), Verdict::Good);
        }
    }

    #[test]
    fn more_words_than_anyone_can_say() {
        let words = |n: usize| (0..n).map(|i| format!("w{i} ")).collect::<String>();
        for (count, ms, expected) in [
            (7, 300, Verdict::Good),
            (8, 300, Verdict::Unclear),
            (14, 2000, Verdict::Good),
            (15, 2000, Verdict::Unclear),
        ] {
            assert_eq!(check_text(&words(count), ms, None, &C), expected);
            assert_eq!(check_text(&words(count), ms, Some(0.9), &P), expected);
        }
    }

    #[test]
    fn confidence_rules_need_a_confidence() {
        assert_eq!(
            check_text("Good beal", 500, Some(0.79), &P),
            Verdict::Unclear
        );
        assert_eq!(check_text("Good beal", 500, None, &P), Verdict::Good);
        assert_eq!(
            check_text("Yeah.", 500, Some(0.85), &P),
            Verdict::Rejected(RejectReason::Blocklist)
        );
        assert_eq!(check_text("Thank you.", 900, Some(0.95), &P), Verdict::Good);
        assert_eq!(check_text("Thank you.", 900, None, &C), Verdict::Good);
    }

    #[test]
    fn only_lone_courtesy_phrases_are_asked_twice() {
        for text in ["Thank you.", "Yeah!", "Okay.", "うん。", "うんうん。"] {
            assert!(needs_second_opinion(text), "{text}");
        }
        for text in [
            "",
            "...",
            "Go.",
            "Gracias.",
            "Okay, go.",
            "やれ。",
            "Yeah, copy",
        ] {
            assert!(!needs_second_opinion(text), "{text}");
        }
    }

    fn heard(confidence: f32) -> Option<SpeechMeasures> {
        Some(SpeechMeasures {
            confidence,
            peak_dbfs: -20.0,
            noise_floor_dbfs: -60.0,
        })
    }

    #[test]
    fn speech_without_words_is_kept_only_when_it_was_speech() {
        use RejectReason::*;
        for (reason, confidence, kept) in [
            (Empty, 0.94, true),
            (Blocklist, 0.96, true),
            (Empty, 0.75, false),
            (Blocklist, 0.75, false),
            (Vocalization, 0.96, false),
            (Silent, 0.96, false),
            (TooShort, 0.96, false),
            (Empty, f32::NAN, false),
        ] {
            let result = was_not_understood(reason, heard(confidence));
            assert_eq!(result, kept, "{reason:?} {confidence}");
        }
        assert!(!was_not_understood(Empty, None));
    }

    #[test]
    fn another_text_is_told_from_another_spelling() {
        for (first, second) in [
            ("Copiado. Stand by.", "Copiado, standby."),
            ("LX, Q17, go.", "L. X. Q. 17. Go."),
            ("LX, Q17, go.", "LX Q seventeen go."),
            ("Q twelve, go.", "Q12, go."),
            ("Standby para el Q-42.", "Standby para el Q cuarenta y dos."),
            ("Sube el canal 5.", "Sube el canal cinco."),
            ("¿Me copias en el escenario?", "Me copias en el escenario"),
            ("Mute al playback.", "Mutea el playback."),
            ("Yeah.", "yeah"),
        ] {
            assert!(!are_different(first, second), "{first} {second}");
        }
        for (first, second) in [
            ("Go away, Ken. Sorry.", "Go away, James. Love it."),
            ("Is that what we're doing?", ""),
            ("Yeah.", "Thank you."),
            ("Q12.", "Q forty."),
            ("Q12.", ""),
        ] {
            assert!(are_different(first, second), "{first} {second}");
        }
        let count = |a: &str, b: &str| {
            let list = |text: &str| text.chars().collect::<Vec<_>>();
            distance(&list(a), &list(b))
        };
        assert_eq!(count("kitten", "sitting"), 3);
        assert_eq!(
            (count("", "abc"), count("abc", ""), count("", "")),
            (3, 3, 0)
        );
    }

    #[test]
    fn foreign_script_is_told_from_foreign_words() {
        for text in [
            "本当に。",
            "ただいま!",
            "「ロンドンのうえん」",
            "Пяу.",
            "Q やれ",
        ] {
            assert!(is_foreign_script(text), "{text}");
        }
        for text in [
            "",
            "...",
            "42",
            "Speram nie będzie.",
            "¡Súbele!",
            "go go やれ",
        ] {
            assert!(!is_foreign_script(text), "{text}");
        }
    }

    #[test]
    fn long_loops_are_cut() {
        let mut text = "すごい".repeat(500);
        shorten(&mut text, 2600);
        assert_eq!(text.chars().count(), 201);
        let mut text = "go on ".repeat(500);
        shorten(&mut text, 10_000);
        assert!(text.ends_with(" go\u{2026}") || text.ends_with(" on\u{2026}"));
        assert!((250..=301).contains(&text.chars().count()));
        let mut text = "Copiado.".to_owned();
        shorten(&mut text, 500);
        assert_eq!(text, "Copiado.");
    }

    #[test]
    fn audio_that_cannot_be_speech() {
        assert_eq!(check_audio(&[], &P), Some(RejectReason::TooShort));
        assert_eq!(check_audio(&[0.1; 100], &P), Some(RejectReason::TooShort));
        assert_eq!(check_audio(&[0.0; 16_000], &P), Some(RejectReason::Silent));
        assert_eq!(
            check_audio(&[0.000_02; 16_000], &P),
            Some(RejectReason::Silent)
        );
        // -70 dBFS: the gate of the channel can be as low as this, so the filter must not say no.
        assert_eq!(check_audio(&[0.000_32; 16_000], &P), None);
        // One loud word in a quiet second is speech.
        let mut audio = vec![0.0; 16_000];
        audio[8_000..9_000].fill(0.05);
        assert_eq!(check_audio(&audio, &P), None);
    }
}
