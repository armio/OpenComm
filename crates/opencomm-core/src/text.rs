//! Text utilities: normalization, alert keywords, language guess, shortening. Pure functions.

use crate::{
    config::Keyword,
    model::{KeywordHit, Language},
};
use std::cmp::Reverse;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Lower case, without accents, with every run of other characters than letters and digits as one
/// space, trimmed. `"¡Súbele, F.O.H.!"` gives `"subele f o h"`. The letter ñ becomes n.
pub fn normalize(text: &str) -> String {
    let words: Vec<String> = tokens(text).into_iter().map(|token| token.word).collect();
    words.join(" ")
}

/// One word of a text.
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
            tokens.push(Token {
                word: String::new(),
                start,
                end,
                tight: !tokens.is_empty() && separator.chars().all(is_joiner),
                suffix: separator.ends_with(['\'', '\u{2019}']),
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

/// The configured keywords, prepared once for each configuration.
pub struct KeywordMatcher {
    /// Normalized words of each keyword and alias, with the keyword as configured.
    patterns: Vec<(Vec<String>, String)>,
}

impl KeywordMatcher {
    /// Entries without a letter or digit are ignored.
    pub fn new(keywords: &[Keyword]) -> Self {
        let patterns = keywords
            .iter()
            .flat_map(|keyword| {
                std::iter::once(&keyword.word)
                    .chain(&keyword.aliases)
                    .map(|spelling| (pattern(spelling), keyword.word.clone()))
            })
            .filter(|(words, _)| !words.is_empty())
            .collect();
        Self { patterns }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Finds whole words and phrases, compared after [`normalize`], in the text and in the aliases.
    ///
    /// Spelled letters count as one word on both sides: `FOH` matches `F-O-H`, `F.O.H.`, `F O H` and
    /// `foh`, but not `fohn`. A keyword of several words needs them in a row. The hits are sorted
    /// and do not overlap (the longest wins), and their byte ranges refer to the original `text`,
    /// on character boundaries, from the first to the last matched letter or digit.
    pub fn find(&self, text: &str) -> Vec<KeywordHit> {
        if self.is_empty() {
            return Vec::new();
        }
        let tokens = tokens(text);
        let mut hits: Vec<KeywordHit> = Vec::new();
        for first in 0..tokens.len() {
            for (words, keyword) in &self.patterns {
                if let Some(end) = match_words(&tokens, first, words) {
                    hits.push(KeywordHit {
                        keyword: keyword.clone(),
                        start: tokens[first].start,
                        end: tokens[end - 1].end,
                    });
                }
            }
        }
        // The sort is stable: with equal ranges, the keyword that is configured first wins.
        hits.sort_by_key(|hit| (Reverse(hit.end - hit.start), hit.start));
        let mut kept: Vec<KeywordHit> = Vec::new();
        for hit in hits {
            if kept
                .iter()
                .all(|other| hit.end <= other.start || other.end <= hit.start)
            {
                kept.push(hit);
            }
        }
        kept.sort_by_key(|hit| hit.start);
        kept
    }
}

/// The words of a keyword, with spelled letters joined: "F.O.H. left" gives "foh", "left".
fn pattern(spelling: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut spelling_out = false;
    for token in tokens(spelling) {
        // Digits join only without a space: "A-2" is one word, "Q 4 2" may be a count.
        let single = token
            .single()
            .is_some_and(|c| c.is_alphabetic() || token.tight);
        match words.last_mut() {
            Some(word) if single && spelling_out => word.push_str(&token.word),
            _ => words.push(token.word.clone()),
        }
        spelling_out =
            token.single().is_some_and(|c| c.is_alphabetic()) || (spelling_out && single);
    }
    words
}

/// The position behind the last matched token.
fn match_words(tokens: &[Token], first: usize, words: &[String]) -> Option<usize> {
    words.iter().try_fold(first, |at, word| {
        let token = tokens.get(at)?;
        if token.word == *word {
            // The F of "F.O.H." is a part of a longer word.
            let next_is_tight = tokens
                .get(at + 1)
                .is_some_and(|next| next.tight && next.single().is_some());
            let previous_is_tight = token.tight && at > 0 && tokens[at - 1].single().is_some();
            let is_part = token.single().is_some() && (next_is_tight || previous_is_tight);
            return (!is_part).then_some(at + 1);
        }
        match_spelled(tokens, at, word)
    })
}

/// Matches "F O H", "F-O-H" or "F.O.H." to `foh`.
fn match_spelled(tokens: &[Token], first: usize, word: &str) -> Option<usize> {
    let mut at = first;
    for letter in word.chars() {
        let token = tokens.get(at)?;
        if token.single() != Some(letter) {
            return None;
        }
        // "a 2" is not A2, but "A-2" is.
        let after_space = at > first && !token.tight;
        if after_space && !(letter.is_alphabetic() && tokens[at - 1].single()?.is_alphabetic()) {
            return None;
        }
        at += 1;
    }
    if at - first < 2 {
        return None;
    }
    // The letters must not be cut out of a longer spelled word: "RF" is not in "R.F.I.D.". Beside a
    // space, words of one letter are allowed: "avísale a F O H", "F O H y monitores".
    let blocks = |neighbor: &Token, tight: bool| {
        neighbor
            .single()
            .is_some_and(|c| tight || (c.is_alphabetic() && !"aeiouy".contains(c)))
    };
    let before = first.checked_sub(1).map(|i| &tokens[i]);
    let after = tokens.get(at);
    let cut = before.is_some_and(|token| blocks(token, tokens[first].tight))
        || after.is_some_and(|token| blocks(token, token.tight));
    (!cut).then_some(at)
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
            word: "FOH".into(),
            aliases: vec!["front of house".into(), "iPhone H".into(), "!".into()],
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
