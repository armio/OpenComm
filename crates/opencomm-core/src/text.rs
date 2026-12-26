//! Text utilities: normalization, alert keywords, language guess, shortening. Pure functions.

mod keywords;

pub use keywords::KeywordMatcher;

use crate::model::Language;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Lower case, without accents, with every run of other characters than letters and digits as one
/// space, trimmed. `"¡Súbele, F.O.H.!"` gives `"subele f o h"`. The letter ñ becomes n.
pub fn normalize(text: &str) -> String {
    let words: Vec<String> = tokens(text).into_iter().map(|token| token.word).collect();
    words.join(" ")
}

/// One word of a text.
#[derive(Clone)]
struct Token {
    /// Normalized.
    word: String,
    /// Byte range in the original text.
    start: usize,
    end: usize,
    /// Joined to the word before by `.`, `-` and the like without a space, as in "F-O-H".
    tight: bool,
    /// Directly behind an apostrophe, as the s in "FOH's".
    suffix: bool,
    /// Only white space between this and the word before.
    spaced: bool,
    /// The character before it when only one is between this and the word before, as in "42.5".
    joined_by: Option<char>,
    /// The first word, or a punctuation mark such as `.` or `,` is before it.
    starts_clause: bool,
    /// Only a comma or "...", with or without spaces, is before it.
    after_pause: bool,
}

impl Token {
    /// The only character of a word such as the F in "F.O.H.".
    fn single(&self) -> Option<char> {
        let mut chars = self.word.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if !self.suffix => Some(c),
            _ => None,
        }
    }
}

fn tokens(text: &str) -> Vec<Token> {
    let mut tokens: Vec<Token> = Vec::new();
    // Characters between the last word and the current position.
    let mut separator = String::new();
    for (start, c) in text.char_indices() {
        let end = start + c.len_utf8();
        if is_combining_mark(c) {
            // Belongs to the letter before it.
            if let Some(token) = tokens.last_mut().filter(|_| separator.is_empty()) {
                token.end = end;
            }
            continue;
        }
        if !c.is_alphanumeric() {
            separator.push(c);
            continue;
        }
        if tokens.is_empty() || !separator.is_empty() {
            let mut marks = separator.chars();
            let joined_by = marks.next().filter(|_| marks.next().is_none());
            let pause = separator.trim();
            tokens.push(Token {
                word: String::new(),
                start,
                end,
                tight: !tokens.is_empty() && separator.chars().all(is_joiner),
                suffix: separator.ends_with(['\'', '\u{2019}']),
                spaced: !separator.is_empty() && separator.chars().all(char::is_whitespace),
                joined_by,
                starts_clause: tokens.is_empty()
                    || separator.contains(['.', ',', ';', ':', '!', '?', '¡', '¿', '…', '\n']),
                after_pause: matches!(pause, "," | "…")
                    || (pause.len() > 1 && pause.bytes().all(|b| b == b'.')),
            });
            separator.clear();
        }
        if let Some(token) = tokens.last_mut() {
            let letters = c.to_lowercase().nfd().filter(|c| !is_combining_mark(*c));
            token.word.extend(letters);
            token.end = end;
        }
    }
    tokens
}

fn is_joiner(c: char) -> bool {
    matches!(
        c,
        '.' | '-' | '_' | '/' | '\u{b7}' | '\u{2010}'..='\u{2014}'
    )
}

/// Clear evidence for English. Words that also exist in Spanish are left out, and so is the jargon
/// that Spanish-speaking crews use too: go, copy, standby, cue, feedback, playback, click, stage.
const ENGLISH: &[&str] = &[
    "about",
    "after",
    "again",
    "all",
    "and",
    "any",
    "are",
    "around",
    "because",
    "been",
    "before",
    "but",
    "can",
    "check",
    "could",
    "did",
    "do",
    "does",
    "down",
    "everybody",
    "everyone",
    "for",
    "from",
    "get",
    "give",
    "going",
    "good",
    "got",
    "hang",
    "have",
    "hear",
    "hearing",
    "her",
    "here",
    "his",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "just",
    "keep",
    "know",
    "let",
    "lets",
    "little",
    "minutes",
    "more",
    "my",
    "need",
    "next",
    "not",
    "now",
    "of",
    "off",
    "okay",
    "on",
    "our",
    "out",
    "over",
    "please",
    "put",
    "ready",
    "right",
    "she",
    "should",
    "some",
    "take",
    "thank",
    "thanks",
    "that",
    "the",
    "their",
    "them",
    "then",
    "there",
    "they",
    "this",
    "to",
    "turn",
    "two",
    "up",
    "us",
    "waiting",
    "want",
    "wants",
    "was",
    "we",
    "what",
    "when",
    "where",
    "which",
    "who",
    "why",
    "will",
    "with",
    "would",
    "yes",
    "you",
    "your",
];

/// Weaker evidence: English words that sometimes appear in a Spanish sentence.
const SOME_ENGLISH: &[&str] = &[
    "at",
    "be",
    "by",
    "drummer",
    "house",
    "intermission",
    "left",
    "lights",
    "loaded",
    "places",
    "singer",
    "so",
    "stage",
    "track",
    "wireless",
];

const SPANISH: &[&str] = &[
    "abre",
    "ahi",
    "ahora",
    "alla",
    "antes",
    "apaga",
    "aqui",
    "avisa",
    "avisale",
    "baja",
    "bajale",
    "bien",
    "buenas",
    "buenos",
    "cierra",
    "cinco",
    "como",
    "con",
    "copiado",
    "cuando",
    "cuatro",
    "dale",
    "del",
    "desde",
    "despues",
    "dice",
    "donde",
    "dos",
    "el",
    "ella",
    "ellos",
    "en",
    "entonces",
    "entre",
    "es",
    "esa",
    "ese",
    "eso",
    "espera",
    "esta",
    "estamos",
    "estan",
    "este",
    "esto",
    "estoy",
    "falta",
    "favor",
    "gracias",
    "hacer",
    "hacia",
    "hasta",
    "hay",
    "hola",
    "hoy",
    "las",
    "le",
    "les",
    "listo",
    "listos",
    "los",
    "luces",
    "mas",
    "microfono",
    "mientras",
    "mucho",
    "muchas",
    "muy",
    "nada",
    "ninguna",
    "nos",
    "nosotros",
    "ocho",
    "otra",
    "otro",
    "para",
    "pero",
    "poco",
    "pon",
    "por",
    "porque",
    "prevenidos",
    "puede",
    "puedes",
    "que",
    "quedan",
    "queda",
    "quien",
    "quiere",
    "quita",
    "revisa",
    "sala",
    "se",
    "seis",
    "senal",
    "si",
    "siete",
    "sobre",
    "sonido",
    "sube",
    "subele",
    "su",
    "sus",
    "tambien",
    "telon",
    "tenemos",
    "tengo",
    "tiene",
    "tienes",
    "toda",
    "todo",
    "todos",
    "tres",
    "tu",
    "un",
    "una",
    "uno",
    "vamos",
    "vas",
    "vez",
    "voy",
    "ya",
    "yo",
];

const SOME_SPANISH: &[&str] = &["al", "de", "la", "lo", "mi", "ok", "te", "y"];

/// Guesses the language from common words, accents and `¿ ¡ ñ`. `Mixed` when both languages have
/// clear evidence. `Unknown` when there is none, for example for "Copy" or "FOH": show no label
/// then, because a wrong one is worse.
pub fn guess_language(text: &str) -> Language {
    let (mut english, mut spanish) = (0_u32, 0_u32);
    let tokens = tokens(text);
    for (i, token) in tokens.iter().enumerate() {
        let word = token.word.as_str();
        // The parts of "in-ears" or "I-O" say nothing, and neither does a spelled letter.
        let next_is_tight = tokens.get(i + 1).is_some_and(|next| next.tight);
        if (token.tight || next_is_tight) && word.len() <= 2 {
            continue;
        }
        if token.suffix {
            // don't, we're, I'll, I've, that's
            english += if matches!(word, "t" | "re" | "ll" | "ve" | "m") {
                2
            } else {
                0
            };
        } else if ENGLISH.contains(&word) {
            english += 2;
        } else if SPANISH.contains(&word) {
            spanish += 2;
        } else if SOME_ENGLISH.contains(&word) {
            english += 1;
        } else if SOME_SPANISH.contains(&word) {
            // "ok" is written in both, but only counts beside other Spanish words.
            spanish += u32::from(word != "ok");
        } else if text[token.start..token.end]
            .contains(['á', 'é', 'í', 'ó', 'ú', 'Á', 'É', 'Í', 'Ó', 'Ú'])
        {
            spanish += 1;
        }
    }
    if text.contains(['¿', '¡', 'ñ', 'Ñ']) {
        spanish += 2;
    }
    // One English word in a long Spanish announcement does not make it mixed, and vice versa.
    let clear = |own: u32, other: u32| own >= 2 && own * 10 >= other;
    match (english, spanish) {
        (0, 0) => Language::Unknown,
        (_, 0) => Language::En,
        (0, _) => Language::Es,
        _ if clear(english, spanish) && clear(spanish, english) => Language::Mixed,
        _ if english > spanish => Language::En,
        _ if spanish > english => Language::Es,
        _ => Language::Unknown,
    }
}

/// One line of at most `max_chars` characters for notifications and other small places. Line breaks
/// and runs of spaces become one space. Control characters and marks that change the direction of
/// the writing are removed. A shortened text ends with `…`, after a whole word when possible, and
/// never cuts a letter from its accent or an emoji sequence in two.
pub fn truncate(text: &str, max_chars: usize) -> String {
    let mut line = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_whitespace() {
            if !line.is_empty() && !line.ends_with(' ') {
                line.push(' ');
            }
        } else if !c.is_control() && !is_direction_mark(c) {
            line.push(c);
        }
    }
    line.truncate(line.trim_end().len());
    let Some(room) = max_chars.checked_sub(1) else {
        return String::new();
    };
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= max_chars {
        return line;
    }
    let mut cut = room;
    while cut > 0 && (extends_previous(chars[cut]) || chars[cut - 1] == '\u{200d}') {
        cut -= 1;
    }
    if chars[cut] != ' '
        && let Some(space) = chars[..cut].iter().rposition(|c| *c == ' ')
        // A very long word is cut, because an almost empty line helps nobody.
        && space * 2 >= cut
    {
        cut = space;
    }
    let mut short: String = chars[..cut].iter().collect();
    short.truncate(short.trim_end_matches([' ', ',', ';', ':']).len());
    short.push('…');
    short
}

fn is_direction_mark(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn extends_previous(c: char) -> bool {
    is_combining_mark(c)
        || matches!(c, '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Keyword;

    fn matcher(keywords: &[&str]) -> KeywordMatcher {
        let keywords: Vec<_> = keywords.iter().map(|word| Keyword::new(*word)).collect();
        KeywordMatcher::new(&keywords)
    }

    /// The matched parts of the text.
    fn found<'a>(keywords: &[&str], text: &'a str) -> Vec<&'a str> {
        let hits = matcher(keywords).find(text);
        hits.iter().map(|hit| &text[hit.start..hit.end]).collect()
    }

    #[test]
    fn normalizing_removes_case_accents_and_punctuation() {
        for (text, expected) in [
            ("¡Súbele, F.O.H.!", "subele f o h"),
            ("  El TELÓN\n(ya) ", "el telon ya"),
            ("Señal nº 2", "senal nº 2"),
            ("cafe\u{301}", "cafe"),
            ("don't", "don t"),
            ("... ¿?", ""),
            ("\u{301}a", "a"),
            ("İ", "i"),
        ] {
            assert_eq!(normalize(text), expected, "{text}");
        }
    }

    #[test]
    fn spelled_letters_match_in_every_form() {
        for text in [
            "FOH, can you bring it up?",
            "copy f-o-h",
            "Copy, sube el monitor y avísale a F.O.H.",
            "avísale a F O H y a monitores",
            "F, O, H, adelante",
            "(FOH)",
            "FOH's console",
            "F.O.H.'s console",
            "f–o–h",
        ] {
            for keyword in ["FOH", "f.o.h.", "F-O-H", "F O H"] {
                assert_eq!(found(&[keyword], text).len(), 1, "{keyword} in {text}");
            }
        }
        assert_eq!(found(&["foh"], "a F.O.H., ya"), ["F.O.H"]);
        for text in [
            "fohn", "the FOHs", "F.O.H.X.", "R F O H", "F O", "of oh", "fo h",
        ] {
            assert_eq!(found(&["FOH"], text), [""; 0], "{text}");
        }
        assert_eq!(found(&["RF"], "R.F.I.D. tag"), [""; 0]);
        assert_eq!(found(&["RF"], "hay R.F. aquí"), ["R.F"]);
        assert_eq!(found(&["H"], "F.O.H."), [""; 0]);
    }

    #[test]
    fn letters_with_digits_need_a_tight_join() {
        for text in ["A2, revisa el RF", "A-2 please", "a.2"] {
            assert_eq!(found(&["A2"], text).len(), 1, "{text}");
            assert_eq!(found(&["A-2"], text).len(), 1, "{text}");
        }
        assert_eq!(found(&["A2"], "sube a 2 decibeles"), [""; 0]);
        assert_eq!(found(&["A2"], "A22"), [""; 0]);
    }

    /// What the default model wrote for the calls of a show, and what must be marked in it.
    #[test]
    fn calls_match_in_the_spellings_of_the_model() {
        let keywords = ["standby", "Q42", "LX"];
        for (text, expected) in [
            // The lines of a run with 16 channels.
            (
                "Stand by lights Q forty two.",
                &["Stand by", "Q forty two"][..],
            ),
            ("L. X. Q. Seventeen. Go.", &["L. X"]),
            ("House lights to half stand by curtain.", &["stand by"]),
            (
                "House lights a la mitad y stand-by con el telón.",
                &["stand-by"],
            ),
            ("Standby para el Q-42.", &["Standby", "Q-42"]),
            // Lines of the benchmark with the same model.
            ("LXQ17 Go", &["LX"]),
            ("LXQ-15, COV, Luces, Dale.", &["LX"]),
            ("LXQ quince, COV, Luces, Dale.", &["LX"]),
            ("L x, q diecisiete, ¡adelante!", &["L x"]),
            ("L X Q seventeen. Go.", &["L X"]),
            ("Mantén la luz Q cuarenta y dos.", &["Q cuarenta y dos"]),
            // What a caller says in Spanish.
            (
                "Prevenidos, cue cuarenta y dos.",
                &["Prevenidos", "cue cuarenta y dos"],
            ),
            ("Atentos con el pie 42", &["Atentos", "pie 42"]),
            (
                "Luces, prevenidas para el pie cuarenta y dos",
                &["prevenidas", "pie cuarenta y dos"],
            ),
            ("Listo, ¡atentos!", &["atentos"]),
            ("LX cue 42, va", &["LX", "cue 42"]),
            ("LXQ42", &["LX", "Q42"]),
            ("Cue, 42, go.", &["Cue, 42"]),
        ] {
            assert_eq!(found(&keywords, text), expected, "{text}");
        }
        let hits = matcher(&keywords).find("Prevenidos, cue cuarenta y dos.");
        let names: Vec<&str> = hits.iter().map(|hit| hit.keyword.as_str()).collect();
        assert_eq!(names, ["standby", "Q42"]);
        // An entry of the user goes before the built-in one.
        let own = matcher(&["standby", "prevenidos"]).find("Prevenidos");
        assert_eq!(own[0].keyword, "prevenidos");
    }

    #[test]
    fn letters_and_numbers_match_in_every_form() {
        for (keyword, texts) in [
            (
                "CH12",
                &[
                    "CH-12 is dead",
                    "CH 12",
                    "ch.12",
                    "C. H. 12",
                    "CH twelve",
                    "CH doce",
                ][..],
            ),
            ("CH-12", &["CH12 is dead", "CH 12"]),
            ("A10", &["A-10 please", "a10"]),
            (
                "cue 42",
                &["Q42", "Q-42", "Q. 42", "cue42", "cue forty-two", "pie 42"],
            ),
            ("pie 42", &["cue 42", "Q cuarenta y dos"]),
            ("cámara 2", &["Cámara dos, dale", "camera, cámara two"]),
            ("cámara dos", &["cámara 2"]),
            (
                "Q117",
                &[
                    "cue ciento diecisiete",
                    "Q one hundred seventeen",
                    "Q one hundred and seventeen",
                ],
            ),
            ("cue veintidós", &["Q22", "cue 22", "cue twenty two"]),
            ("cue", &["Q 15, go", "LXQ15", "cue"]),
            ("LX Q17", &["LXQ17", "L. X. Q. Seventeen.", "LX cue 17"]),
            ("in-ears", &["inears", "in ears", "in-ears"]),
            ("stand by", &["standby", "Stand-by", "Prevenido el telón"]),
            ("blackout", &["black out", "black-out"]),
        ] {
            for text in texts {
                assert_eq!(found(&[keyword], text).len(), 1, "{keyword} in {text}");
            }
        }
    }

    #[test]
    fn ordinary_words_do_not_match() {
        for (keyword, text) in [
            // Another number.
            ("Q42", "Q forty, Q 4, Q 420, Q forty three, cue 142, pie 2"),
            ("Q40", "cue cuarenta y dos, Q forty-two"),
            ("Q4", "Q 42, Q-42, cue cuarenta"),
            ("Q100", "cue ciento dos"),
            // A number that belongs to the next part of the sentence.
            ("Q42", "Q forty. Two minutes. Cue cuarenta, dos minutos"),
            // A word and a number, not a name.
            ("A2", "sube a 2 decibeles, a two, a dos"),
            ("A10", "sube a 10, a ten, a diez"),
            ("EN10", "listos en 10"),
            // Two words that only look like the keyword together.
            ("consola", "con sola una mano"),
            ("sonido", "se han son ido"),
            ("contacto", "con tacto"),
            ("entonces", "en tonces"),
            ("audio", "au dio"),
            ("FOH", "fo h, f oh"),
            ("consola", "consolas, la con sola"),
            ("standby", "stand, by the way stand"),
            ("standby", "stand up, standing by, bystand"),
            // The same words in a sentence, not as a call.
            (
                "standby",
                "el público estaba atento, hay que estar atentos al micrófono",
            ),
            ("standby", "atentamente, prevención"),
            // A foot, a stand, the letter.
            ("Q42", "me duele el pie, 42 personas"),
            ("Q", "cue, go. pie 42"),
            ("pie 42", "a pie, piel 42, pies 42"),
            ("LX", "LXR, L X R, F L X, flex, LXQ"),
            ("ira", "Iraq 12"),
            // A keyword that is only a number is taken as it is written.
            ("dos", "two, 2"),
            ("one", "uno, 1"),
        ] {
            assert_eq!(found(&[keyword], text), [""; 0], "{keyword} in {text}");
        }
    }

    #[test]
    fn an_exact_keyword_matches_only_as_it_is_written() {
        let exact = |word: &str, aliases: &[&str]| {
            KeywordMatcher::new(&[Keyword {
                aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
                exact: true,
                ..Keyword::new(word)
            }])
        };
        let standby = exact("standby", &["atención luces"]);
        for (text, expected) in [
            ("Standby, please", 1),
            ("STANDBY. Standby!", 2),
            ("Atencion, luces", 1),
            ("I stand by what I said", 0),
            ("Put the stand by the drum riser", 0),
            ("Atento, que viene el cliente", 0),
            ("Ya están prevenidos los de seguridad", 0),
        ] {
            assert_eq!(standby.find(text).len(), expected, "{text}");
        }
        for (word, text, expected) in [
            ("Q42", "Q42, go", 1),
            ("Q42", "cue 42", 0),
            ("Q42", "Q forty two", 0),
            ("CH 12", "CH-12", 1),
            ("CH 12", "CH 12.5", 0),
            ("CH 12", "CH twelve", 0),
            ("F", "F.O.H.", 0),
            ("12", "12,500 people", 0),
            ("a a", "a a a", 1),
            ("", "a", 0),
        ] {
            assert_eq!(
                exact(word, &[]).find(text).len(),
                expected,
                "{word}: {text}"
            );
        }
        // Beside other keywords.
        let both = KeywordMatcher::new(&[
            Keyword {
                exact: true,
                ..Keyword::new("audio")
            },
            Keyword::new("Q42"),
        ]);
        assert_eq!(both.find("Audio, cue 42").len(), 2);
    }

    /// The controller thread searches every message, also with the longest list that is allowed.
    /// Prints the time; the limit only finds an accident such as a square of the length.
    #[test]
    fn the_search_stays_quick_with_the_longest_list() {
        use crate::config::{MAX_ALIASES, MAX_KEYWORDS};
        let keywords: Vec<Keyword> = (0..MAX_KEYWORDS)
            .map(|i| Keyword {
                aliases: (0..MAX_ALIASES)
                    .map(|j| format!("standby cue {i} mic {j} and more of the same"))
                    .collect(),
                ..Keyword::new(format!("Q{i}"))
            })
            .collect();
        let start = std::time::Instant::now();
        let matcher = KeywordMatcher::new(&keywords);
        println!("prepared in {:?}", start.elapsed());
        // 30 s of quick speech has about 100 words.
        for (name, text) in [
            (
                "one message",
                "standby cue forty two point five and more ".repeat(12),
            ),
            (
                "100 messages",
                "standby cue forty two point five and more ".repeat(1200),
            ),
            ("only digits", "1 ".repeat(5000)),
            ("only cues", "cue 1 20 ".repeat(3000)),
            ("only lists of cues", "cues 1 2 and 3, 4 ".repeat(1500)),
            ("only countdowns", "cue 5 3 2 1 ".repeat(3000)),
            ("only rows", "cue 1, 2 3, 4 and 5, ".repeat(1500)),
            (
                "one row",
                format!("the cue is {} and 1", "7, 1 ".repeat(5000)),
            ),
            (
                "a row without its end",
                "cue 7, 1, 7 and 1, ".repeat(1500) + &"7, 1 ".repeat(5000),
            ),
        ] {
            let start = std::time::Instant::now();
            let hits = matcher.find(&text).len();
            let time = start.elapsed();
            println!("{name}: {hits} hits in {time:?}");
            assert!(time.as_secs() < 20, "{name}: {time:?}");
        }
    }

    /// A missed call is worse than a doubtful alert, so a change of the matcher must not lose one of
    /// these without a reason.
    #[test]
    fn keywords_are_found_in_calls() {
        let mut wrong = Vec::new();
        let mut count = 0;
        let lines = include_str!("text/keyword_calls.txt").lines();
        for line in lines.filter(|line| !line.is_empty() && !line.starts_with('#')) {
            let [keywords, text, expected] = line.split('|').collect::<Vec<_>>()[..] else {
                panic!("not three parts: {line}");
            };
            let (hundred, keywords) = match keywords.strip_prefix("Q1..120;") {
                Some(others) => (120, others),
                None => (0, keywords),
            };
            // "=" stands before a keyword that is searched exactly.
            let named = keywords
                .split(';')
                .map(|word| match word.strip_prefix('=') {
                    Some(word) => Keyword {
                        exact: true,
                        ..Keyword::new(word)
                    },
                    None => Keyword::new(word),
                });
            let hundred = (1..=hundred).map(|number| Keyword::new(format!("Q{number}")));
            let hits = KeywordMatcher::new(&hundred.chain(named).collect::<Vec<_>>()).find(text);
            let hits: Vec<_> = hits.iter().map(|hit| hit.keyword.as_str()).collect();
            let expected: Vec<_> = expected.split(';').filter(|name| *name != "-").collect();
            if hits != expected {
                wrong.push(format!("{line}: found {hits:?}"));
            }
            count += 1;
        }
        assert!(count > 2700, "{count}");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The same hits at the same place, with each word for "and" before any of the steps.
    #[test]
    fn an_and_before_a_step_of_a_countdown_changes_nothing() {
        let numbers = (1..=120).map(|number| format!("Q{number}"));
        let numbers: Vec<_> = numbers.chain(["Q42A".into()]).collect();
        let keywords = matcher(&numbers.iter().map(String::as_str).collect::<Vec<_>>());
        let called = [
            "cue 5",
            "Q12",
            "cue twenty five",
            "pie cuarenta y dos",
            "cue 42 A",
        ];
        let steps = [
            ["three", "two", "one"],
            ["tres", "dos", "uno"],
            ["3", "2", "1"],
        ];
        for (called, steps) in called
            .iter()
            .flat_map(|c| steps.iter().map(move |s| (c, s)))
        {
            for mark in ["", ",", "..."] {
                for and in [" and", " y", " &"] {
                    let plain = format!("{called}{mark} {} go", steps.join(&format!("{mark} ")));
                    let expected = keywords.find(&plain);
                    assert_eq!(expected.len(), 1, "{plain}");
                    for places in 1..8 {
                        let mut text = (*called).to_owned();
                        for (i, step) in steps.iter().enumerate() {
                            let and = if places & (1 << i) > 0 { and } else { "" };
                            text += &format!("{mark}{and} {step}");
                        }
                        assert_eq!(keywords.find(&(text + " go")), expected, "{plain}");
                    }
                }
            }
        }
    }

    /// The hits of the list alone, with and without a word for "and" before any of the steps.
    #[test]
    fn a_countdown_behind_a_complete_list_changes_nothing() {
        let numbers: Vec<_> = (1..=120).map(|number| format!("Q{number}")).collect();
        let keywords = matcher(&numbers.iter().map(String::as_str).collect::<Vec<_>>());
        for (list, count) in [
            ("cues 5 and 6", 2),
            ("cues five and six", 2),
            ("Standby cues 5, 6 & 7", 3),
            ("cues twenty and forty two", 2),
            ("pies cinco y seis", 2),
            ("Qs 42 to 45", 4),
        ] {
            let expected = keywords.find(list);
            assert_eq!(expected.len(), count, "{list}");
            for steps in [
                ["three", "two", "one"],
                ["tres", "dos", "uno"],
                ["3", "2", "1"],
            ] {
                for (first, mark) in [("", ""), (",", ","), (".", ","), ("...", "...")] {
                    for and in [" and", " y", " &"] {
                        for places in 0..8 {
                            let mut text = list.to_owned();
                            for (i, step) in steps.iter().enumerate() {
                                let mark = if i == 0 { first } else { mark };
                                let and = if places & (1 << i) > 0 { and } else { "" };
                                text += &format!("{mark}{and} {step}");
                            }
                            assert_eq!(keywords.find(&text), expected, "{text}");
                        }
                    }
                }
            }
        }
    }

    /// How people and models say a number, and what it must not be taken for.
    #[test]
    fn numbers_are_read_whole() {
        let keywords = ["Q1", "Q4", "Q42", "Q120", "Q1015", "Q1500", "Q4.5", "CH12"];
        let matcher = matcher(&keywords);
        for (text, expected) in [
            // Digit by digit, and in pairs.
            ("cue four two", &["Q42"][..]),
            ("cue cuatro dos, va", &["Q42"]),
            ("cue one two zero", &["Q120"]),
            ("cue one two oh", &["Q120"]),
            ("cue one twenty", &["Q120"]),
            ("cue uno veinte", &["Q120"]),
            ("cue 1 20", &["Q120"]),
            ("cue ciento veinte", &["Q120"]),
            ("cue ten fifteen", &["Q1015"]),
            // Hundreds and thousands.
            ("cue fifteen hundred", &["Q1500"]),
            ("cue one thousand five hundred", &["Q1500"]),
            ("cue mil quinientos", &["Q1500"]),
            ("cue mil quince", &["Q1015"]),
            ("cue one thousand and fifteen", &["Q1015"]),
            ("cue 1,500", &["Q1500"]),
            ("cue fifteen hundred and one", &[]),
            ("cue quince mil", &[]),
            ("cue cuarenta y dos mil", &[]),
            ("cue doscientas cuarenta y dos", &[]),
            // A decimal part.
            ("cue four point five", &["Q4.5"]),
            ("cue cuatro punto cinco", &["Q4.5"]),
            ("cue cuatro coma cinco", &["Q4.5"]),
            ("cue cuatro y medio", &["Q4.5"]),
            ("cue four and a half", &["Q4.5"]),
            ("Q 4.5, go", &["Q4.5"]),
            ("cue 4,50", &["Q4.5"]),
            ("cue 42.5", &[]),
            ("cue 42,5", &[]),
            ("cue forty two point five", &[]),
            ("cue 4.5.1", &[]),
            ("CH 12.5", &[]),
            ("CH twelve point five", &[]),
            ("CH-12", &["CH12"]),
            // A number that ends here, and another one.
            ("cue 42. 5 minutos", &["Q42"]),
            ("cue forty two, five minutes", &["Q42"]),
            ("cue 42 43", &["Q42"]),
            ("cue 42 y 43", &["Q42"]),
            ("cue cuarenta y dos punto", &["Q42"]),
            ("cue 4 o 5", &["Q4"]),
            ("cue 4, 2", &["Q4"]),
            // Other words for a cue.
            ("queue 42", &["Q42"]),
            ("queue42", &["Q42"]),
            ("cue number 42", &["Q42"]),
            ("cue número cuarenta y dos", &["Q42"]),
            ("Q #42", &["Q42"]),
            // A number longer than any cue.
            ("cue 99999999999999999999 1", &[]),
            ("cue 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1", &[]),
            // A count, not a cue.
            ("Pon el soporte al pie dos segundos", &[]),
            ("give the cue one more time", &[]),
            ("dame el pie cuatro minutos antes", &[]),
            ("repeat the cue four times", &[]),
            ("cue 42 seconds", &[]),
            ("repite el pie cuatro veces", &[]),
            ("cue 1 of 3", &[]),
            ("pie una vez", &[]),
            ("Q42. Minutes later", &["Q42"]),
            ("cue 42, more light", &["Q42"]),
        ] {
            let hits = matcher.find(text);
            let names: Vec<_> = hits.iter().map(|hit| hit.keyword.as_str()).collect();
            assert_eq!(names, expected, "{text}");
        }
    }

    #[test]
    fn hits_are_on_character_boundaries_for_any_text() {
        // An accent on a digit, and a letter of a cue behind it.
        assert_eq!(found(&["42é"], "cues 42\u{301}é"), ["42\u{301}é"]);
        let keywords = matcher(&[
            "standby",
            "Q42",
            "Q12",
            "Q41",
            "Q42A",
            "CH-12",
            "LX",
            "¿qué?",
            "cámara dos",
            "ñ",
        ]);
        let parts = [
            "cues ",
            " to ",
            "A",
            "a",
            "Q",
            "q",
            "42",
            "4",
            "LXQ",
            "ñ",
            "n\u{303}",
            " ",
            "-",
            ". ",
            "stand",
            "by",
            "cuarenta",
            " y ",
            "dos",
            "ß",
            "İ",
            "４２",
            "²",
            "c\u{301}",
            "\u{301}",
            "'",
            "🎤",
            "que",
            "ch",
            "12",
            "hundred",
            "cien",
            ", ",
            " and ",
            "kiu",
            "Hugh ",
            " is ",
            " es el ",
            " numbers ",
            ".A",
            " & ",
            "… y ",
            ", tres, dos",
            " 3 and 2 and 1",
            "’",
        ];
        // A simple generator is enough, and gives the same texts each time.
        let mut state = 1_u32;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..8 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                text += parts[(state >> 16) as usize % parts.len()];
            }
            let mut before = 0..0;
            for hit in keywords.find(&text) {
                // The cues of a range share one place.
                let place = hit.start..hit.end;
                assert!(place.start >= before.end || place == before, "{text}");
                assert!(
                    text.get(place.clone()).is_some_and(|hit| !hit.is_empty()),
                    "{text}"
                );
                before = place;
            }
        }
    }

    #[test]
    fn only_whole_words_match() {
        assert_eq!(
            found(&["audio"], "Audio, tenemos AUDIO?"),
            ["Audio", "AUDIO"]
        );
        assert_eq!(found(&["audio"], "audiovisual audios"), [""; 0]);
        assert_eq!(found(&["sonido"], "¿Sonido?"), ["Sonido"]);
        assert_eq!(found(&["son"], "sonido"), [""; 0]);
        assert_eq!(found(&["telon"], "Prevenidos con el telón."), ["telón"]);
        assert_eq!(found(&["telón"], "TELO\u{301}N"), ["TELO\u{301}N"]);
        assert_eq!(found(&["montaña"], "la MONTAÑA"), ["MONTAÑA"]);
    }

    #[test]
    fn phrases_and_aliases_match() {
        let matcher = KeywordMatcher::new(&[Keyword {
            aliases: vec!["front of house".into(), "iPhone H".into(), "!".into()],
            ..Keyword::new("FOH")
        }]);
        for text in [
            "Front of  house, go",
            "iPhone H, tenemos feedback",
            "front-of-house",
        ] {
            let hits = matcher.find(text);
            assert_eq!(hits.len(), 1, "{text}");
            assert_eq!(hits[0].keyword, "FOH");
        }
        assert!(matcher.find("front of the house, iPhone 12").is_empty());
        assert_eq!(
            found(&["stage left"], "stage right, stage. Left!"),
            ["stage. Left"]
        );
    }

    #[test]
    fn hits_do_not_overlap_and_the_longest_wins() {
        assert_eq!(
            found(
                &["house", "front of house", "front"],
                "house, front of house front"
            ),
            ["house", "front of house", "front"]
        );
        let twice = matcher(&["Audio", "AUDIO"]).find("audio");
        assert_eq!(twice.len(), 1);
        assert_eq!(twice[0].keyword, "Audio");
    }

    #[test]
    fn empty_keywords_are_ignored() {
        assert!(matcher(&[]).is_empty());
        assert!(matcher(&["", " - "]).is_empty());
        assert_eq!(found(&["", "x"], ""), [""; 0]);
        assert_eq!(found(&["x"], "... \u{1f3a4} é"), [""; 0]);
    }

    #[test]
    fn languages_are_recognized() {
        use Language::{En, Es, Mixed, Unknown};
        for (text, expected) in [
            ("", Unknown),
            ("Copy.", Unknown),
            ("FOH", Unknown),
            ("Go.", Unknown),
            ("OK", Unknown),
            ("LX 42", Unknown),
            ("Audio", Unknown),
            ("FOH, can you bring up the lead vocal a little bit?", En),
            ("Audio, we have an RF dropout on wireless 2.", En),
            ("Monitors, the drummer wants more click in his in-ears.", En),
            ("House lights to half. Standby curtain.", En),
            ("Don't touch it", En),
            (
                "A2, please check the handheld backstage before the next song.",
                En,
            ),
            ("Copiado.", Es),
            ("Dale.", Es),
            ("¡Adiós!", Es),
            ("Prevenidos con el telón.", Es),
            ("Sube el monitor del cantante, por favor.", Es),
            ("El micrófono tres no está llegando, revisa el cable.", Es),
            ("Audio, el bajista no tiene señal en los in-ears.", Es),
            ("LX cue 15, go. Luces, dale.", Es),
            ("Standby para el cue 42.", Es),
            ("House lights a la mitad y standby con el telón.", Mixed),
            (
                "Quedan diez minutos de intermission, avísale a stage left.",
                Mixed,
            ),
            ("Can you check el micrófono de Ana?", Mixed),
            ("Sube the vocal, please", Mixed),
        ] {
            assert_eq!(guess_language(text), expected, "{text}");
        }
    }

    #[test]
    fn long_texts_are_shortened_between_words() {
        assert_eq!(truncate("Sube el monitor", 40), "Sube el monitor");
        assert_eq!(truncate("Sube el monitor", 15), "Sube el monitor");
        assert_eq!(
            truncate("Sube el monitor, por favor", 18),
            "Sube el monitor…"
        );
        assert_eq!(truncate("Sube el monitor", 14), "Sube el…");
        assert_eq!(truncate("Supercalifragilistico", 6), "Super…");
        assert_eq!(
            truncate("one\n two\t\u{7}three \u{202e}x ", 40),
            "one two three x"
        );
        assert_eq!(truncate("abc", 0), "");
        assert_eq!(truncate("abc", 1), "…");
        assert_eq!(truncate("", 5), "");
    }

    #[test]
    fn shortening_keeps_letters_and_emoji_whole() {
        assert_eq!(truncate("cafe\u{301}s", 5), "caf…");
        let family = "ab\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} x";
        assert_eq!(truncate(family, 5), "ab…");
        for text in [
            "ñandú señal \u{1f3a4}\u{1f3a4}\u{1f3a4}",
            "e\u{301}e\u{301}e\u{301}",
            "¿¡\u{1f44d}\u{1f3fd}\u{1f44d}\u{1f3fd}",
        ] {
            for max in 0..12 {
                assert!(truncate(text, max).chars().count() <= max, "{text} {max}");
            }
        }
    }
}
