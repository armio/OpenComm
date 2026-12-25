//! Finds the alert keywords in what the speech model wrote.
//!
//! The model does not spell in one way: "standby" also comes as "Stand by" and "stand-by", cue 42 as
//! "Q-42", "Q forty two" and "cue cuarenta y dos", LX as "L. X.". The keyword and the text are
//! therefore compared letter by letter, and [`joins`] decides where a gap between two words may be
//! left out on one side.

use super::{Token, tokens};
use crate::{config::Keyword, model::KeywordHit};
use std::cmp::Reverse;

/// The configured keywords, prepared once for each configuration.
pub struct KeywordMatcher {
    patterns: Vec<Pattern>,
}

struct Pattern {
    words: Vec<Word>,
    /// As configured.
    keyword: String,
    /// Counts only at the start of a sentence or after a punctuation mark.
    only_as_call: bool,
}

/// What a caller says in Spanish for "standby", and whether it is a common word too: "el público
/// estaba atento" is no call, "Atentos, luces" is one.
const STANDBY_IN_SPANISH: &[(&str, bool)] = &[
    ("prevenidos", false),
    ("prevenidas", false),
    ("prevenido", false),
    ("prevenida", false),
    ("atentos", true),
    ("atentas", true),
    ("atento", true),
    ("atenta", true),
];

impl KeywordMatcher {
    /// Entries without a letter or digit are ignored.
    pub fn new(keywords: &[Keyword]) -> Self {
        let mut patterns = Vec::new();
        // At the end, so that an entry of the user with the same word goes first.
        let mut in_spanish = Vec::new();
        for keyword in keywords {
            for spelling in std::iter::once(&keyword.word).chain(&keyword.aliases) {
                let pattern = |spelling: &str, only_as_call| Pattern {
                    words: words(spelling),
                    keyword: keyword.word.clone(),
                    only_as_call,
                };
                patterns.push(pattern(spelling, false));
                if super::normalize(spelling).replace(' ', "") == "standby" {
                    let calls = STANDBY_IN_SPANISH.iter();
                    in_spanish
                        .extend(calls.map(|(word, only_as_call)| pattern(word, *only_as_call)));
                }
            }
        }
        patterns.append(&mut in_spanish);
        patterns.retain(|pattern| !pattern.words.is_empty());
        Self { patterns }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Finds whole words and phrases, compared after [`normalize`](super::normalize), in the text and
    /// in the aliases.
    ///
    /// - Spelled letters count as one word on both sides: `FOH` matches `F-O-H`, `F.O.H.`, `F O H`
    ///   and `foh`, but not `fohn`.
    /// - A long word matches its two halves, and the other way around: `standby`, `stand-by` and
    ///   `stand by` are the same. A half that is a common short word does not count, so `consola`
    ///   does not match "con sola".
    /// - A number behind letters matches as digits and in words, English or Spanish, up to 999:
    ///   `CH12` matches `CH-12`, `CH 12` and `CH twelve`. `A2` matches `A-2` but not "a 2".
    /// - Before a number, `Q`, `cue` and `pie` are the same, also when the Q hangs on the letters
    ///   before it: `Q42` matches `cue cuarenta y dos`, and `LX` and `cue 17` match in `LXQ17`.
    /// - `standby` also matches the Spanish calls "prevenidos" and, at the start of a sentence or
    ///   after a comma, "atentos".
    ///
    /// The hits are sorted and do not overlap (the longest wins), and their byte ranges refer to the
    /// original `text`, on character boundaries, from the first to the last matched letter or digit.
    pub fn find(&self, text: &str) -> Vec<KeywordHit> {
        if self.is_empty() {
            return Vec::new();
        }
        let words = words(text);
        let mut hits: Vec<KeywordHit> = Vec::new();
        for (first, word) in words.iter().enumerate() {
            for pattern in &self.patterns {
                if pattern.only_as_call && !word.token.starts_clause {
                    continue;
                }
                if let Some(last) =
                    match_words(&pattern.words, &words, first).and_then(|end| words[..end].last())
                {
                    hits.push(KeywordHit {
                        keyword: pattern.keyword.clone(),
                        start: word.token.start,
                        end: last.token.end,
                    });
                }
            }
        }
        // The sort is stable: with equal ranges, the keyword that is configured first wins.
        hits.sort_by_key(|hit| (Reverse(hit.end - hit.start), hit.start));
        // Sorted by position and without overlaps, so only the two neighbors can be in the way.
        let mut kept: Vec<KeywordHit> = Vec::new();
        for hit in hits {
            let at = kept.partition_point(|other| other.start < hit.start);
            let after_previous = kept[..at].last().is_none_or(|other| other.end <= hit.start);
            if after_previous && kept.get(at).is_none_or(|next| hit.end <= next.start) {
                kept.insert(at, hit);
            }
        }
        kept
    }
}

struct Word {
    token: Token,
    /// "Q", "cue" or "pie" before a number.
    is_cue: bool,
    /// The number that starts here, in digits or in words, and the position behind it.
    number: Option<(u32, usize)>,
}

impl Word {
    fn is_letter(&self) -> bool {
        self.token.single().is_some_and(char::is_alphabetic)
    }

    fn is_consonant(&self) -> bool {
        self.token
            .single()
            .is_some_and(|c| c.is_alphabetic() && !is_vowel(c))
    }
}

fn is_vowel(c: char) -> bool {
    "aeiouy".contains(c)
}

fn is_q(word: &str) -> bool {
    matches!(word, "q" | "cue")
}

fn words(text: &str) -> Vec<Word> {
    let tokens = split_cues(text, tokens(text));
    let numbers: Vec<_> = (0..tokens.len()).map(|at| number(&tokens, at)).collect();
    let is_cue: Vec<bool> = (0..tokens.len())
        .map(|at| match (tokens.get(at + 1), numbers.get(at + 1)) {
            (Some(next), Some(Some(_))) => {
                let word = tokens[at].word.as_str();
                // "Cue, 12, go." is a cue, but "me duele el pie, 42 personas" is not.
                is_q(word) || (word == "pie" && (next.spaced || next.tight))
            }
            _ => false,
        })
        .collect();
    tokens
        .into_iter()
        .zip(numbers)
        .zip(is_cue)
        .map(|((token, number), is_cue)| Word {
            token,
            is_cue,
            number,
        })
        .collect()
}

/// Takes the cue out of "Q42", "LXQ17" and "LXQ quince", as if it was written "LX-Q-17".
fn split_cues(text: &str, tokens: Vec<Token>) -> Vec<Token> {
    let mut split = Vec::with_capacity(tokens.len());
    for at in 0..tokens.len() {
        let token = &tokens[at];
        let digits = token.word.bytes().rev().take_while(u8::is_ascii_digit);
        let (letters, digits) = token.word.split_at(token.word.len() - digits.count());
        let (prefix, cue) = match letters.strip_suffix("cue") {
            Some("") => ("", letters),
            _ => letters.split_at(letters.strip_suffix('q').map_or(0, str::len)),
        };
        let has_cue = is_q(cue)
            // A short name without a vowel, such as LX: "Iraq 12" is no cue.
            && prefix.len() <= 3
            && prefix.bytes().all(|b| b.is_ascii_alphabetic() && !is_vowel(b.into()))
            && !(prefix.is_empty() && digits.is_empty())
            && (!digits.is_empty() || number(&tokens, at + 1).is_some())
            // Then the positions in the word are the positions in the text.
            && text[token.start..token.end].is_ascii();
        if !has_cue {
            split.push(token.clone());
            continue;
        }
        let mut start = token.start;
        for (i, part) in [prefix, cue, digits]
            .into_iter()
            .filter(|part| !part.is_empty())
            .enumerate()
        {
            split.push(Token {
                word: part.to_owned(),
                start,
                end: start + part.len(),
                tight: i > 0 || token.tight,
                suffix: i == 0 && token.suffix,
                spaced: i == 0 && token.spaced,
                starts_clause: i == 0 && token.starts_clause,
            });
            start += part.len();
        }
    }
    split
}

/// The position in `text` behind the match that starts at `first`.
fn match_words(pattern: &[Word], text: &[Word], first: usize) -> Option<usize> {
    // The next word on each side, and what is left of the word before it.
    let (mut p, mut t) = (0, first);
    let (mut p_rest, mut t_rest) = ("", "");
    loop {
        match (p_rest.is_empty(), t_rest.is_empty()) {
            (true, true) => {
                let Some(wanted) = pattern.get(p) else {
                    return (!is_cut(text, first, t)).then_some(t);
                };
                let word = text.get(t)?;
                let same_cue = word.is_cue
                    && (wanted.is_cue || (is_q(&wanted.token.word) && is_q(&word.token.word)));
                if same_cue {
                    (p, t) = (p + 1, t + 1);
                    continue;
                }
                // A keyword that begins with a number means what is written: "one" is not "1".
                if p > 0
                    && let (Some((wanted, p_next)), Some((number, t_next))) =
                        (wanted.number, word.number)
                {
                    if wanted != number {
                        return None;
                    }
                    (p, t) = (p_next, t_next);
                    continue;
                }
                (p_rest, t_rest) = (&wanted.token.word, &word.token.word);
                (p, t) = (p + 1, t + 1);
            }
            (true, false) => match go_on(pattern, p, t_rest)? {
                Next::Number(next) => (p, t_rest) = (next, ""),
                Next::Word(word) => (p, p_rest) = (p + 1, word),
            },
            (false, true) => match go_on(text, t, p_rest)? {
                Next::Number(next) => (t, p_rest) = (next, ""),
                Next::Word(word) => (t, t_rest) = (t + 1, word),
            },
            (false, false) => {}
        }
        if p_rest.len() <= t_rest.len() {
            (p_rest, t_rest) = ("", t_rest.strip_prefix(p_rest)?);
        } else {
            (p_rest, t_rest) = (p_rest.strip_prefix(t_rest)?, "");
        }
    }
}

enum Next<'a> {
    /// The number is all that was left on the other side. Holds the position behind it.
    Number(usize),
    Word(&'a str),
}

/// The word at `at` when the other side, with `rest` left, has no gap before it.
fn go_on<'a>(words: &'a [Word], at: usize, rest: &str) -> Option<Next<'a>> {
    let (left, right) = (words.get(at.checked_sub(1)?)?, words.get(at)?);
    let number = right.number.filter(|(value, _)| rest.parse() == Ok(*value));
    if !joins(left, right, number.is_some()) {
        return None;
    }
    Some(match number {
        Some((_, next)) => Next::Number(next),
        None => Next::Word(&right.token.word),
    })
}

/// Whether two words may stand for one. `number`: the right one is compared as a number.
fn joins(left: &Word, right: &Word, number: bool) -> bool {
    let (l, r) = (&left.token, &right.token);
    if r.tight {
        return true;
    }
    if r.suffix || !l.word.chars().all(char::is_alphabetic) {
        return false;
    }
    if number {
        // "CH 12" and "C. H. 12", but not "a 2" or "en 10".
        return (r.spaced || left.is_letter()) && !SHORT_WORDS.contains(&l.word.as_str());
    }
    if right.is_cue {
        return r.spaced && l.word.len() <= 3 && !l.word.contains(is_vowel);
    }
    if left.is_letter() && right.is_letter() {
        return true;
    }
    let (l_len, r_len) = (l.word.chars().count(), r.word.chars().count());
    r.spaced
        && l_len >= 3
        && r_len >= 2
        && l_len + r_len >= 6
        && !SHORT_WORDS.contains(&l.word.as_str())
}

/// Words that often stand before another word or a number without being a part of it.
const SHORT_WORDS: &[&str] = &[
    "a", "al", "all", "an", "and", "any", "as", "at", "be", "but", "by", "con", "de", "del", "do",
    "e", "el", "en", "es", "fin", "for", "he", "her", "his", "i", "if", "in", "is", "it", "la",
    "las", "le", "lo", "los", "mas", "me", "mi", "muy", "my", "no", "not", "o", "of", "on", "or",
    "para", "por", "que", "se", "si", "sin", "so", "son", "su", "sus", "tan", "te", "the", "to",
    "tu", "u", "un", "una", "uno", "up", "us", "we", "y", "ya",
];

/// Whether the match is a part of a longer spelled word: "RF" is not in "R.F.I.D.", and the F of
/// "F.O.H." is not "F". Beside a space, words of one letter are allowed: "avísale a F O H", "F O H y
/// monitores", and so is the Q of a cue: "L. X. Q. Seventeen".
fn is_cut(words: &[Word], first: usize, end: usize) -> bool {
    let matched = words.get(first..end).unwrap_or_default();
    let is_single = |word: &Word| word.token.single().is_some();
    let before = first.checked_sub(1).and_then(|at| words.get(at));
    let cut_before = match (before, matched) {
        (Some(before), [start, rest @ ..]) if !start.is_cue && is_single(start) => {
            let spelled = start.is_letter() && rest.first().is_some_and(is_single);
            (start.token.tight && is_single(before)) || (spelled && before.is_consonant())
        }
        _ => false,
    };
    let cut_after = match (matched, words.get(end)) {
        ([rest @ .., last], Some(after)) if !after.is_cue && is_single(last) => {
            let spelled = last.is_letter() && rest.last().is_some_and(is_single);
            (after.token.tight && is_single(after)) || (spelled && after.is_consonant())
        }
        _ => false,
    };
    cut_before || cut_after
}

/// A number in digits, or in English or Spanish words up to 999, and the position behind it.
fn number(tokens: &[Token], at: usize) -> Option<(u32, usize)> {
    let word = tokens.get(at)?.word.as_str();
    if word.bytes().all(|b| b.is_ascii_digit()) {
        return Some((word.parse().ok()?, at + 1));
    }
    // "cue cuarenta, dos minutos" is cue 40.
    let next_is = |at: usize, wanted: &str| {
        let token = tokens.get(at).filter(|token| token.spaced || token.tight);
        token.is_some_and(|token| token.word == wanted)
    };
    let (hundreds, next) = match value(word)? {
        unit @ 1..=9 if next_is(at + 1, "hundred") => (unit * 100, at + 2),
        hundreds @ 100.. => (hundreds, at + 1),
        _ => return below_hundred(tokens, at),
    };
    let more = next + usize::from(next_is(next, "and"));
    let connected = |at: usize| (tokens.get(at)).is_some_and(|token| token.spaced || token.tight);
    match below_hundred(tokens, more).filter(|_| connected(next) && connected(more)) {
        Some((value, end)) => Some((hundreds + value, end)),
        None => Some((hundreds, next)),
    }
}

/// "forty two", "forty-two", "cuarenta y dos", "twelve".
fn below_hundred(tokens: &[Token], at: usize) -> Option<(u32, usize)> {
    let first = value(&tokens.get(at)?.word).filter(|value| *value < 100)?;
    let part = |at: usize| tokens.get(at).filter(|token| token.spaced || token.tight);
    if first >= 20 && first % 10 == 0 {
        let unit_at = at + 1 + usize::from(part(at + 1).is_some_and(|token| token.word == "y"));
        let connected = part(at + 1).is_some();
        if let Some(unit @ 1..=9) = part(unit_at).and_then(|token| value(&token.word))
            && connected
        {
            return Some((first + unit, unit_at + 1));
        }
    }
    Some((first, at + 1))
}

/// Normalized words, so without accents.
fn value(word: &str) -> Option<u32> {
    Some(match word {
        "zero" | "cero" => 0,
        "one" | "uno" => 1,
        "two" | "dos" => 2,
        "three" | "tres" => 3,
        "four" | "cuatro" => 4,
        "five" | "cinco" => 5,
        "six" | "seis" => 6,
        "seven" | "siete" => 7,
        "eight" | "ocho" => 8,
        "nine" | "nueve" => 9,
        "ten" | "diez" => 10,
        "eleven" | "once" => 11,
        "twelve" | "doce" => 12,
        "thirteen" | "trece" => 13,
        "fourteen" | "catorce" => 14,
        "fifteen" | "quince" => 15,
        "sixteen" | "dieciseis" => 16,
        "seventeen" | "diecisiete" => 17,
        "eighteen" | "dieciocho" => 18,
        "nineteen" | "diecinueve" => 19,
        "twenty" | "veinte" => 20,
        "veintiuno" => 21,
        "veintidos" => 22,
        "veintitres" => 23,
        "veinticuatro" => 24,
        "veinticinco" => 25,
        "veintiseis" => 26,
        "veintisiete" => 27,
        "veintiocho" => 28,
        "veintinueve" => 29,
        "thirty" | "treinta" => 30,
        "forty" | "cuarenta" => 40,
        "fifty" | "cincuenta" => 50,
        "sixty" | "sesenta" => 60,
        "seventy" | "setenta" => 70,
        "eighty" | "ochenta" => 80,
        "ninety" | "noventa" => 90,
        "cien" | "ciento" => 100,
        "doscientos" => 200,
        "trescientos" => 300,
        "cuatrocientos" => 400,
        "quinientos" => 500,
        "seiscientos" => 600,
        "setecientos" => 700,
        "ochocientos" => 800,
        "novecientos" => 900,
        _ => return None,
    })
}
