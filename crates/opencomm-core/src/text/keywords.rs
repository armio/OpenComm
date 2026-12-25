//! Finds the alert keywords in what the speech model wrote.
//!
//! The model does not spell in one way: "standby" also comes as "Stand by" and "stand-by", cue 42 as
//! "Q-42", "Q forty two" and "cue cuarenta y dos", LX as "L. X.". The keyword and the text are
//! therefore compared letter by letter, and [`joins`] decides where a gap between two words may be
//! left out on one side.

use super::{Token, tokens};
use crate::{config::Keyword, model::KeywordHit};
use std::{cmp::Reverse, collections::HashMap};

/// The configured keywords, prepared once for each configuration.
pub struct KeywordMatcher {
    patterns: Vec<Pattern>,
    /// The patterns by the first character of their first word. Only these can match at a word, and
    /// with the longest list allowed there are 2100.
    by_first: HashMap<char, Vec<usize>>,
    /// The patterns that can match at a cue: `q`, `cue`, `queue` and `pie` are the same there.
    at_cue: Vec<usize>,
    /// Entries with [`Keyword::exact`].
    exact: Vec<Exact>,
}

/// An entry that matches only as it is written.
struct Exact {
    words: Vec<Token>,
    keyword: String,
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
        let mut exact = Vec::new();
        for keyword in keywords {
            let mut is_standby = false;
            for spelling in std::iter::once(&keyword.word).chain(&keyword.aliases) {
                if keyword.exact {
                    exact.push(Exact {
                        words: tokens(spelling),
                        keyword: keyword.word.clone(),
                    });
                    continue;
                }
                patterns.push(Pattern::new(spelling, keyword, false));
                is_standby |= super::normalize(spelling).replace(' ', "") == "standby";
            }
            if is_standby {
                let calls = STANDBY_IN_SPANISH.iter();
                in_spanish.extend(
                    calls.map(|(word, only_as_call)| Pattern::new(word, keyword, *only_as_call)),
                );
            }
        }
        patterns.append(&mut in_spanish);
        patterns.retain(|pattern| !pattern.words.is_empty());
        exact.retain(|entry| !entry.words.is_empty());

        let mut by_first: HashMap<char, Vec<usize>> = HashMap::new();
        let mut at_cue = Vec::new();
        for (at, pattern) in patterns.iter().enumerate() {
            let Some(first) = pattern.words.first() else {
                continue;
            };
            let letter = first.token.word.chars().next();
            if first.is_cue || letter.is_some_and(|c| matches!(c, 'q' | 'c' | 'p')) {
                at_cue.push(at);
            }
            if let Some(letter) = letter {
                by_first.entry(letter).or_default().push(at);
            }
        }
        Self {
            patterns,
            by_first,
            at_cue,
            exact,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty() && self.exact.is_empty()
    }

    /// Finds whole words and phrases, compared after [`normalize`](super::normalize), in the text and
    /// in the aliases.
    ///
    /// - Spelled letters count as one word on both sides: `FOH` matches `F-O-H`, `F.O.H.`, `F O H`
    ///   and `foh`, but not `fohn`.
    /// - A long word matches its two halves, and the other way around: `standby`, `stand-by` and
    ///   `stand by` are the same. A half that is a common short word does not count, so `consola`
    ///   does not match "con sola".
    /// - A number behind letters matches as digits and in words, English or Spanish: `CH12` matches
    ///   `CH-12`, `CH 12` and `CH twelve`. `A2` matches `A-2` but not "a 2".
    /// - Such a number is read whole before it is compared: digit by digit ("four two"), in pairs
    ///   ("one twenty"), with hundreds and thousands ("fifteen hundred", "mil quince"), and with a
    ///   decimal part ("42.5", "four point five", "cuatro y medio"). So `Q1` is not in "cue one
    ///   twenty" and `Q4` not in "cue four point five".
    /// - Before a number, `Q`, `cue`, `queue` and `pie` are the same, also when the Q hangs on the
    ///   letters before it: `Q42` matches `cue cuarenta y dos` and `cue number 42`, and `LX` and
    ///   `cue 17` match in `LXQ17`.
    /// - A cue is not a cue when the number counts something: "the cue one more time", "al pie dos
    ///   segundos". In "cue four two minutes" the count is "two minutes", and the cue is 4.
    /// - `standby` also matches the Spanish calls "prevenidos" and, at the start of a sentence or
    ///   after a comma, "atentos".
    /// - A keyword with [`Keyword::exact`] has none of these spellings: its words must be in the text
    ///   as they are, in the same order. Case, accents and punctuation do not count here either.
    ///
    /// The hits are sorted and do not overlap (the longest wins), and their byte ranges refer to the
    /// original `text`, on character boundaries, from the first to the last matched letter or digit.
    pub fn find(&self, text: &str) -> Vec<KeywordHit> {
        if self.is_empty() {
            return Vec::new();
        }
        let tokens = tokens(text);
        let mut hits: Vec<KeywordHit> = Vec::new();
        for entry in &self.exact {
            find_exact(entry, &tokens, &mut hits);
        }
        let words = words(text, tokens);
        for (first, word) in words.iter().enumerate() {
            let candidates = if word.is_cue {
                Some(&self.at_cue)
            } else {
                let letter = word.token.word.chars().next();
                letter.and_then(|letter| self.by_first.get(&letter))
            };
            let candidates = candidates.into_iter().flatten();
            for pattern in candidates.filter_map(|at| self.patterns.get(*at)) {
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

impl Pattern {
    fn new(spelling: &str, keyword: &Keyword, only_as_call: bool) -> Self {
        Self {
            words: words(spelling, tokens(spelling)),
            keyword: keyword.word.clone(),
            only_as_call,
        }
    }
}

fn find_exact(entry: &Exact, text: &[Token], hits: &mut Vec<KeywordHit>) {
    for (first, found) in text.windows(entry.words.len()).enumerate() {
        let same = found
            .iter()
            .zip(&entry.words)
            .all(|(a, b)| a.word == b.word);
        let ([start, ..], [.., last]) = (found, found) else {
            continue;
        };
        let before = first.checked_sub(1).and_then(|at| text.get(at));
        let after = text.get(first + found.len());
        // "F" is not in "F.O.H.".
        let spelled = |left: &Token, right: &Token| {
            right.tight && left.single().is_some() && right.single().is_some()
        };
        let cut = |left: &Token, right: &Token| spelled(left, right) || in_number(left, right);
        if same
            && !before.is_some_and(|before| cut(before, start))
            && !after.is_some_and(|after| cut(last, after))
        {
            hits.push(KeywordHit {
                keyword: entry.keyword.clone(),
                start: start.start,
                end: last.end,
            });
        }
    }
}

struct Word {
    token: Token,
    /// "Q", "cue", "queue" or "pie" before a number that counts nothing.
    is_cue: bool,
    /// "number" between a cue and its number.
    is_filler: bool,
    /// The number that starts here, in digits or in words, and the position behind it.
    number: Option<(Number, usize)>,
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
    matches!(word, "q" | "cue" | "queue")
}

fn words(text: &str, tokens: Vec<Token>) -> Vec<Word> {
    let tokens = split_cues(text, tokens);
    let numbers: Vec<_> = (0..tokens.len()).map(|at| number(&tokens, at)).collect();
    let word = |at: usize| tokens.get(at).map_or("", |token| token.word.as_str());
    let connected = |at: usize| tokens.get(at).is_some_and(Token::is_connected);
    // The position behind the filler, if there is one at `at`.
    let behind_filler = |at: usize| at + usize::from(matches!(word(at), "number" | "numero"));
    let is_cue: Vec<bool> = (0..tokens.len())
        .map(|at| {
            let number_at = behind_filler(at + 1);
            let is_number = numbers
                .get(number_at)
                .is_some_and(|number| matches!(number, Some(number) if !number.counts));
            // "Cue, 12, go." is a cue, but "me duele el pie, 42 personas" is not.
            is_number
                && (is_q(word(at))
                    || (word(at) == "pie" && connected(at + 1) && connected(number_at)))
        })
        .collect();
    let is_filler: Vec<bool> = (0..tokens.len())
        .map(|at| {
            let after_cue = at.checked_sub(1).and_then(|before| is_cue.get(before));
            after_cue == Some(&true) && behind_filler(at) > at
        })
        .collect();
    tokens
        .into_iter()
        .zip(numbers)
        .zip(is_cue.into_iter().zip(is_filler))
        .map(|((token, number), (is_cue, is_filler))| Word {
            token,
            is_cue,
            is_filler,
            number: number.map(|reading| (reading.number, reading.end)),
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
            _ if letters == "queue" => ("", letters),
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
                joined_by: token.joined_by.filter(|_| i == 0),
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
                    let behind = |words: &[Word], at: usize| {
                        at + 1 + usize::from(words.get(at + 1).is_some_and(|word| word.is_filler))
                    };
                    (p, t) = (behind(pattern, p), behind(text, t));
                    continue;
                }
                // "Q 2 minutes" is not cue 2.
                if wanted.is_cue {
                    return None;
                }
                // A keyword that begins with a number means what is written: "one" is not "1".
                if p > 0
                    && let (Some((wanted, p_next)), Some((number, t_next))) =
                        (&wanted.number, &word.number)
                {
                    if wanted != number {
                        return None;
                    }
                    (p, t) = (*p_next, *t_next);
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
    let number = right.number.as_ref();
    let number = number.filter(|(value, _)| value.is_whole(rest));
    if !joins(left, right, number.is_some()) {
        return None;
    }
    Some(match number {
        Some((_, next)) => Next::Number(*next),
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
/// monitores", and so is the Q of a cue: "L. X. Q. Seventeen". "CH12" is not in "CH12.5" either.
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
    let more_number = |left: Option<&Word>, right: Option<&Word>| {
        left.zip(right)
            .is_some_and(|(left, right)| in_number(&left.token, &right.token))
    };
    cut_before
        || cut_after
        || more_number(before, matched.first())
        || more_number(matched.last(), words.get(end))
}

/// Whether `right` goes on with a number in digits that `left` ends with: "42.5", "1,500".
fn in_number(left: &Token, right: &Token) -> bool {
    left.word.ends_with(|c: char| c.is_ascii_digit())
        && right.word.starts_with(|c: char| c.is_ascii_digit())
        && matches!(right.joined_by, Some('.' | ','))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Number {
    whole: u64,
    /// The digits behind the decimal point, without zeros at the end.
    fraction: String,
}

impl Number {
    fn is_whole(&self, digits: &str) -> bool {
        self.fraction.is_empty() && digits.parse() == Ok(self.whole)
    }
}

/// What [`number`] found.
struct Reading {
    number: Number,
    /// The position behind it.
    end: usize,
    /// It tells how many: "two minutes", "one more".
    counts: bool,
}

/// More digits than this, spoken one by one, are no cue and no channel.
const MAX_SPOKEN_DIGITS: usize = 12;

impl Token {
    /// Whether it belongs to the word before: "cue cuarenta, dos minutos" is cue 40.
    fn is_connected(&self) -> bool {
        self.spaced || self.tight
    }

    fn is_digits(&self) -> bool {
        self.word.bytes().all(|b| b.is_ascii_digit())
    }
}

/// The word at `at`, when it belongs to the word before.
fn connected(tokens: &[Token], at: usize) -> Option<&str> {
    let token = tokens.get(at).filter(|token| token.is_connected());
    token.map(|token| token.word.as_str())
}

/// The whole number that starts at `at`, in digits or in English or Spanish words. `None` also when
/// it cannot be read to its end.
fn number(tokens: &[Token], at: usize) -> Option<Reading> {
    let (whole, end, shorter) = whole(tokens, at)?;
    let (fraction, end) = fraction(tokens, end)?;
    let number = Number { whole, fraction };
    let counts = connected(tokens, end).is_some_and(|next| {
        let one = number.whole == 1 && number.fraction.is_empty();
        COUNTED.contains(&next) || (one && COUNTED_ONCE.contains(&next))
    });
    // "cue four two minutes": cue 4, and two minutes.
    if let Some((whole, end)) = shorter.filter(|_| counts) {
        return Some(Reading {
            number: Number {
                whole,
                fraction: String::new(),
            },
            end,
            counts: false,
        });
    }
    Some(Reading {
        number,
        end,
        counts,
    })
}

/// What follows a number that is no cue.
const COUNTED: &[&str] = &[
    "seconds", "minutes", "hours", "times", "more", "of", "segundos", "minutos", "horas", "veces",
];

/// The same after "one". "Cue 42, second verse" is a cue.
const COUNTED_ONCE: &[&str] = &[
    "second", "minute", "hour", "time", "segundo", "minuto", "hora", "vez",
];

/// A number and the position behind it.
type Part = (u64, usize);

/// Without the decimal part. The second [`Part`] is the number without its last group when it was
/// spoken in groups, such as "one twenty" and "four two".
fn whole(tokens: &[Token], at: usize) -> Option<(u64, usize, Option<Part>)> {
    // "four two", "one oh five", "4 2".
    let mut digits = String::new();
    while let Some(digit) = digit(tokens, at + digits.len(), digits.is_empty()) {
        digits.push(digit);
        if digits.len() > MAX_SPOKEN_DIGITS {
            return None;
        }
    }
    if digits.len() >= 2 {
        let end = at + digits.len();
        let shorter = digits[..digits.len() - 1].parse().ok()?;
        return Some((digits.parse().ok()?, end, Some((shorter, end - 1))));
    }
    let (first, end) = up_to_thousands(tokens, at)?;
    // "one twenty", "ten fifteen", "1 20". But "10 15" is two numbers.
    let is_digits = tokens.get(at)?.is_digits();
    let can_go_on = end == at + 1 && first >= 1 && first < if is_digits { 10 } else { 20 };
    let next = tokens.get(end).filter(|next| {
        can_go_on && (next.spaced || (next.tight && !is_digits && !next.is_digits()))
    });
    if next.is_some()
        && let Some((second @ 10..=99, second_end)) = up_to_thousands(tokens, end)
    {
        return Some((first * 100 + second, second_end, Some((first, end))));
    }
    Some((first, end, None))
}

/// One digit, written or spoken, that stands alone.
fn digit(tokens: &[Token], at: usize, is_first: bool) -> Option<char> {
    let token = tokens.get(at)?;
    if token.is_digits() {
        let alone = token.word.len() == 1 && (is_first || token.spaced);
        return token.word.chars().next().filter(|_| alone);
    }
    if !is_first && !token.is_connected() {
        return None;
    }
    if token.word == "oh" {
        return (!is_first).then_some('0');
    }
    let value = value(&token.word).and_then(|value| char::from_digit(value, 10))?;
    // "one two hundred" is not 12.
    let is_scale = matches!(
        connected(tokens, at + 1),
        Some("hundred" | "thousand" | "mil")
    );
    (!is_scale).then_some(value)
}

/// "42", "1,500", "fifteen hundred", "two thousand and five", "mil quinientos".
fn up_to_thousands(tokens: &[Token], at: usize) -> Option<Part> {
    let token = tokens.get(at)?;
    let (mut value, mut end) = if token.is_digits() {
        let mut digits = token.word.clone();
        let mut end = at + 1;
        // In English and in Spanish, three digits behind the mark are thousands.
        while digits.len() <= 15
            && (end > at + 1 || (digits.len() <= 3 && !digits.starts_with('0')))
            && let Some(next) = tokens.get(end)
            && next.is_digits()
            && next.word.len() == 3
            && matches!(next.joined_by, Some('.' | ','))
        {
            digits.push_str(&next.word);
            end += 1;
        }
        (digits.parse().ok()?, end)
    } else if token.word == "mil" {
        return below_thousand(tokens, at + 1)
            .filter(|_| connected(tokens, at + 1).is_some())
            .map(|(rest, end)| (1000 + rest, end))
            .or(Some((1000, at + 1)));
    } else {
        below_thousand(tokens, at)?
    };
    if token.is_digits() && value < 100 && connected(tokens, end) == Some("hundred") {
        (value, end) = (value * 100, end + 1);
    }
    if matches!(connected(tokens, end), Some("thousand" | "mil")) {
        (value, end) = (value.checked_mul(1000)?, end + 1);
        if let Some((rest, rest_end)) = rest(tokens, end, below_thousand) {
            (value, end) = (value.checked_add(rest)?, rest_end);
        }
    }
    Some((value, end))
}

/// What follows a hundred or a thousand, with or without "and".
fn rest(tokens: &[Token], at: usize, read: fn(&[Token], usize) -> Option<Part>) -> Option<Part> {
    let next = connected(tokens, at)?;
    let at = at + usize::from(next == "and");
    connected(tokens, at)?;
    read(tokens, at)
}

/// "one hundred and seventeen", "fifteen hundred", "doscientos dos", "forty two". Only words.
fn below_thousand(tokens: &[Token], at: usize) -> Option<Part> {
    let first = u64::from(value(&tokens.get(at)?.word)?);
    let (hundreds, end) = if first >= 100 {
        (first, at + 1)
    } else {
        let (value, end) = below_hundred(tokens, at)?;
        if value == 0 || connected(tokens, end) != Some("hundred") {
            return Some((value, end));
        }
        (value * 100, end + 1)
    };
    let rest = rest(tokens, end, below_hundred).map(|(rest, end)| (hundreds + rest, end));
    rest.or(Some((hundreds, end)))
}

/// "forty two", "forty-two", "cuarenta y dos", "twelve".
fn below_hundred(tokens: &[Token], at: usize) -> Option<Part> {
    let first = value(&tokens.get(at)?.word).filter(|value| *value < 100)?;
    if first >= 20
        && first % 10 == 0
        && let Some(next) = connected(tokens, at + 1)
    {
        let unit_at = at + 1 + usize::from(next == "y");
        if let Some(unit @ 1..=9) = connected(tokens, unit_at).and_then(value) {
            return Some((u64::from(first + unit), unit_at + 1));
        }
    }
    Some((u64::from(first), at + 1))
}

/// The decimal part at `at`, empty when there is none, and the position behind it. `None` for
/// something like "4.5.1".
fn fraction(tokens: &[Token], at: usize) -> Option<(String, usize)> {
    let goes_on = |at: usize| {
        let before = at.checked_sub(1).and_then(|before| tokens.get(before));
        let pair = before.zip(tokens.get(at));
        pair.is_some_and(|(left, right)| in_number(left, right))
    };
    let trimmed = |digits: &str| digits.trim_end_matches('0').to_owned();
    if goes_on(at) {
        let digits = tokens.get(at).filter(|token| token.is_digits())?;
        return (!goes_on(at + 1)).then(|| (trimmed(&digits.word), at + 1));
    }
    let word = |ahead: usize| connected(tokens, at + ahead);
    match (word(0), word(1), word(2)) {
        (Some("and"), Some("a"), Some("half")) => return Some(("5".into(), at + 3)),
        (Some("y"), Some("medio" | "media"), _) => return Some(("5".into(), at + 2)),
        (Some("point" | "punto" | "coma"), Some(_), _) => {}
        _ => return Some((String::new(), at)),
    }
    let start = at + 1;
    let mut digits = String::new();
    while digits.len() < MAX_SPOKEN_DIGITS
        && let Some(digit) = digit(tokens, start + digits.len(), false)
    {
        digits.push(digit);
    }
    if !digits.is_empty() {
        return Some((trimmed(&digits), start + digits.len()));
    }
    if let Some(token) = tokens.get(start).filter(|token| token.is_digits()) {
        return Some((trimmed(&token.word), start + 1));
    }
    Some(match below_hundred(tokens, start) {
        Some((value, end)) => (trimmed(&value.to_string()), end),
        // "Cue cuarenta y dos punto."
        None => (String::new(), at),
    })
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
        "doscientos" | "doscientas" => 200,
        "trescientos" | "trescientas" => 300,
        "cuatrocientos" | "cuatrocientas" => 400,
        "quinientos" | "quinientas" => 500,
        "seiscientos" | "seiscientas" => 600,
        "setecientos" | "setecientas" => 700,
        "ochocientos" | "ochocientas" => 800,
        "novecientos" | "novecientas" => 900,
        _ => return None,
    })
}
