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
    /// - A number that is one by its writing or its grammar is read whole: "42", "forty two", "ciento
    ///   cinco", "fifteen hundred", "mil quince", and with a decimal part "42.5", "four point five",
    ///   "cuatro y medio". So `Q4` is neither in "cue forty two" nor in "cue four point five".
    /// - Separate numbers in a row can be one number ("four two", "one twenty", "one oh five") or
    ///   several. The longest beginning that is the number of a keyword counts: "cue four two" is
    ///   `Q42`, and `Q4` when there is no `Q42`. A countdown to one at the end does not belong to it
    ///   ("cue five three two one" is `Q5`), and neither does a count: in "cue four two minutes" the
    ///   count is "two minutes", and the cue is 4. The first number always belongs to the cue. A
    ///   countdown is a part of the number only when no other keyword matches there: `Q321` in "cue
    ///   three two one".
    /// - A model can write a cue and its countdown in one: "Q5321 go". From four digits on, `Q5` is
    ///   found there when no other keyword is.
    /// - Before a number, `Q`, `cue`, `queue` and `pie` are the same, also when the Q hangs on the
    ///   letters before it: `Q42` matches `cue cuarenta y dos`, `cue number 42` and `cue no. 42`, and
    ///   `LX` and `cue 17` match in `LXQ17`. In "cues 42, 43 and 44" all three are cues.
    /// - A cue is not a cue when a single number counts something: "the cue one more time", "al pie
    ///   dos segundos", "cue two of them". "Cue 42 more light", "cue 42 of the second act" and "cue
    ///   one second verse" are cues.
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
        // Numbers with their countdown. They count only where nothing else does.
        let mut doubtful: Vec<KeywordHit> = Vec::new();
        let words = words(text, tokens);
        for (first, word) in words.iter().enumerate() {
            let letter = word.token.word.chars().next();
            let by_first = letter.filter(|_| !word.is_cue);
            let by_first = by_first.and_then(|letter| self.by_first.get(&letter));
            let at_cue = (word.is_cue || word.after_cues).then_some(&self.at_cue);
            let candidates = by_first.into_iter().chain(at_cue).flatten();
            for pattern in candidates.filter_map(|at| self.patterns.get(*at)) {
                if pattern.only_as_call && !word.token.starts_clause {
                    continue;
                }
                if let Some(found) = match_words(&pattern.words, &words, first)
                    && let Some(last) = words.get(..found.end).and_then(<[Word]>::last)
                {
                    let hit = KeywordHit {
                        keyword: pattern.keyword.clone(),
                        start: word.token.start,
                        end: last.token.end,
                    };
                    if found.with_countdown {
                        doubtful.push(hit);
                    } else {
                        hits.push(hit);
                    }
                }
            }
        }
        // The sort is stable: with equal ranges, the keyword that is configured first wins.
        for hits in [&mut hits, &mut doubtful] {
            hits.sort_by_key(|hit| (Reverse(hit.end - hit.start), hit.start));
        }
        // Sorted by position and without overlaps, so only the two neighbors can be in the way.
        let mut kept: Vec<KeywordHit> = Vec::new();
        for hit in hits.into_iter().chain(doubtful) {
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
    /// A further number of "cues 42 and 43": it is a cue without a word of its own.
    after_cues: bool,
    /// The number that starts here, in digits or in words.
    number: Option<Reading>,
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
    let behind_filler = |at: usize| {
        let is_filler = match word(at) {
            "number" | "numero" | "nº" => true,
            // "Cue no. 42", but not "cue? No, 42".
            "no" | "num" => {
                let end = tokens.get(at).map_or(text.len(), |token| token.end);
                connected(at) && text.get(end..).is_some_and(|rest| rest.starts_with('.'))
            }
            _ => false,
        };
        at + usize::from(is_filler)
    };
    // The position behind the number of a cue at `at`.
    let cue_number = |at: usize| {
        let reading = numbers.get(at)?.as_ref()?;
        (!reading.counts).then_some(reading.end)
    };
    let is_plural = |at: usize| matches!(word(at), "cues" | "queues");
    let is_cue: Vec<bool> = (0..tokens.len())
        .map(|at| {
            let number_at = behind_filler(at + 1);
            // "Cue, 12, go." is a cue, but "me duele el pie, 42 personas" is not.
            cue_number(number_at).is_some()
                && (is_q(word(at))
                    || is_plural(at)
                    || (word(at) == "pie" && connected(at + 1) && connected(number_at)))
        })
        .collect();
    let mut after_cues = vec![false; tokens.len()];
    for at in (0..tokens.len()).filter(|at| is_cue[*at] && is_plural(*at)) {
        // Found since the last "and". What only commas separate can be a countdown.
        let mut open = Vec::new();
        let mut end = cue_number(behind_filler(at + 1));
        while let Some(next) = end {
            let is_and = matches!(word(next), "and" | "y");
            let is_listed = tokens.get(next).is_some_and(|token| token.after_comma);
            if !is_and && !is_listed {
                break;
            }
            let number_at = next + usize::from(is_and);
            end = cue_number(number_at).filter(|_| !is_and || connected(number_at));
            if end.is_some() {
                open.push(number_at);
                if is_and {
                    for listed in open.drain(..) {
                        if let Some(flag) = after_cues.get_mut(listed) {
                            *flag = true;
                        }
                    }
                }
            }
        }
    }
    let is_filler: Vec<bool> = (0..tokens.len())
        .map(|at| {
            let after_cue = at.checked_sub(1).and_then(|before| is_cue.get(before));
            after_cue == Some(&true) && behind_filler(at) > at
        })
        .collect();
    tokens
        .into_iter()
        .zip(numbers)
        .zip(is_cue.into_iter().zip(is_filler).zip(after_cues))
        .map(
            |((token, number), ((is_cue, is_filler), after_cues))| Word {
                token,
                is_cue,
                is_filler,
                after_cues,
                number,
            },
        )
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
                after_comma: i == 0 && token.after_comma,
            });
            start += part.len();
        }
    }
    split
}

struct Match {
    /// The position behind it.
    end: usize,
    /// See [`Reading::with_countdown`].
    with_countdown: bool,
}

/// The match in `text` that starts at `first`.
fn match_words(pattern: &[Word], text: &[Word], first: usize) -> Option<Match> {
    let behind_cue = |words: &[Word], at: usize| {
        at + 1 + usize::from(words.get(at + 1).is_some_and(|word| word.is_filler))
    };
    // The next word on each side, and what is left of the word before it.
    let (mut p, mut t) = (0, first);
    let (mut p_rest, mut t_rest) = ("", "");
    let mut with_countdown = false;
    if text.get(first)?.after_cues && pattern.first()?.is_cue {
        // The word for a cue stands before the first number of the list.
        p = behind_cue(pattern, 0);
    }
    loop {
        match (p_rest.is_empty(), t_rest.is_empty()) {
            (true, true) => {
                let Some(wanted) = pattern.get(p) else {
                    return (!is_cut(text, first, t)).then_some(Match {
                        end: t,
                        with_countdown,
                    });
                };
                let word = text.get(t)?;
                let same_cue = word.is_cue
                    && (wanted.is_cue || (is_q(&wanted.token.word) && is_q(&word.token.word)));
                if same_cue {
                    (p, t) = (behind_cue(pattern, p), behind_cue(text, t));
                    continue;
                }
                // "Q 2 minutes" is not cue 2.
                if wanted.is_cue {
                    return None;
                }
                // A keyword that begins with a number means what is written: "one" is not "1".
                if p > 0
                    && let (Some(wanted), Some(number)) = (&wanted.number, &word.number)
                {
                    let (wanted, p_next) = wanted.longest()?;
                    let after_cue = pattern
                        .get(p - 1)
                        .is_some_and(|word| word.is_cue || word.is_filler);
                    let glued = || {
                        let (before, end) = number.glued.as_ref().filter(|_| after_cue)?;
                        (before == wanted).then_some((*end, true))
                    };
                    let (t_next, countdown) =
                        number.end_of(|number| number == wanted).or_else(glued)?;
                    with_countdown |= countdown;
                    (p, t) = (*p_next, t_next);
                    continue;
                }
                (p_rest, t_rest) = (&wanted.token.word, &word.token.word);
                (p, t) = (p + 1, t + 1);
            }
            (true, false) => match go_on(pattern, p, t_rest, |number, rest| {
                let (number, next) = number.longest()?;
                number.is_whole(rest).then_some((*next, false))
            })? {
                Next::Number(next, _) => (p, t_rest) = (next, ""),
                Next::Word(word) => (p, p_rest) = (p + 1, word),
            },
            (false, true) => match go_on(text, t, p_rest, |number, rest| {
                number.end_of(|number| number.is_whole(rest))
            })? {
                Next::Number(next, countdown) => {
                    with_countdown |= countdown;
                    (t, p_rest) = (next, "");
                }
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
    /// The number is all that was left on the other side. Holds the position behind it, and whether
    /// a countdown is a part of it.
    Number(usize, bool),
    Word(&'a str),
}

/// The word at `at` when the other side, with `rest` left, has no gap before it. `same` compares
/// a number with the rest.
fn go_on<'a>(
    words: &'a [Word],
    at: usize,
    rest: &str,
    same: impl Fn(&Reading, &str) -> Option<(usize, bool)>,
) -> Option<Next<'a>> {
    let (left, right) = (words.get(at.checked_sub(1)?)?, words.get(at)?);
    let number = right.number.as_ref().and_then(|number| same(number, rest));
    if !joins(left, right, number.is_some()) {
        return None;
    }
    Some(match number {
        Some((next, countdown)) => Next::Number(next, countdown),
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

impl From<u64> for Number {
    fn from(whole: u64) -> Self {
        Self {
            whole,
            fraction: String::new(),
        }
    }
}

impl Number {
    fn is_whole(&self, digits: &str) -> bool {
        self.fraction.is_empty() && digits.parse() == Ok(self.whole)
    }
}

/// What [`number`] found.
struct Reading {
    /// What the words can mean, each with the position behind it, from the shortest to the longest.
    /// One entry when it is one number by its writing or its grammar. Separate numbers in a row have
    /// one for each beginning that can be read as one number: 4 and 42 for "four two". Never empty.
    numbers: Vec<(Number, usize)>,
    /// All of the row when it ends with a countdown: 5321 for "five three two one". Hardly ever meant.
    with_countdown: Option<(Number, usize)>,
    /// What stands before a countdown in the digits of one number: 5 for "5321". Hardly ever meant
    /// after anything but a cue.
    glued: Option<(Number, usize)>,
    /// The position behind the longest of `numbers`.
    end: usize,
    /// A single number that tells how many: "two minutes", "one more time".
    counts: bool,
}

impl Reading {
    /// The meaning in a keyword, which nobody writes with a countdown or a count behind it.
    fn longest(&self) -> Option<&(Number, usize)> {
        self.with_countdown.as_ref().or(self.numbers.last())
    }

    /// The position behind the longest number that `is_wanted`, and whether a countdown is a part of
    /// it.
    fn end_of(&self, is_wanted: impl Fn(&Number) -> bool) -> Option<(usize, bool)> {
        let find = |(number, end): &(Number, usize)| is_wanted(number).then_some(*end);
        let end = self.numbers.iter().rev().find_map(find);
        let with_countdown = || self.with_countdown.as_ref().and_then(find);
        end.map(|end| (end, false))
            .or_else(|| with_countdown().map(|end| (end, true)))
    }
}

/// More digits than this, spoken one by one, are no cue and no channel.
const MAX_SPOKEN_DIGITS: usize = 12;

/// More separate numbers than this are not looked at. A countdown from twenty has twenty.
const MAX_GROUPS: usize = 24;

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

/// A number and the position behind it.
type Part = (u64, usize);

/// One of several numbers in a row.
struct Group {
    /// All numbers up to here as one, and `None` when they cannot be one: "forty two forty three".
    joined: Option<Number>,
    /// The position behind it.
    end: usize,
    /// Its own value. For a decimal part, which is never in a countdown, `u64::MAX`.
    value: u64,
}

/// The number that starts at `at`, in digits or in English or Spanish words, see [`Reading`]. `None`
/// also when it cannot be read to its end.
fn number(tokens: &[Token], at: usize) -> Option<Reading> {
    let mut groups = groups(tokens, at)?;
    let last = groups.last()?;
    let mut counts = false;
    let mut with_countdown = None;
    if counts_something(tokens, last.end, last.value, groups.len() == 1) {
        // "Cue four two minutes": cue 4, and two minutes.
        counts = groups.len() == 1;
        if !counts {
            groups.pop();
        }
    } else {
        let in_steps = groups.iter().rev().zip(1..);
        let steps = in_steps.take_while(|(group, step)| group.value == *step);
        // The first number is what is called.
        let countdown = steps.count().min(groups.len() - 1);
        if countdown >= 2 {
            let all = groups.last_mut()?;
            with_countdown = all.joined.take().map(|number| (number, all.end));
            groups.truncate(groups.len() - countdown);
        }
    }
    let numbers: Vec<_> = groups
        .into_iter()
        .filter_map(|group| Some((group.joined?, group.end)))
        .collect();
    let end = numbers.last()?.1;
    let glued = before_countdown(tokens.get(at)?)
        .filter(|_| end == at + 1 && !counts)
        .map(|number| (number, end));
    Some(Reading {
        numbers,
        with_countdown,
        glued,
        end,
        counts,
    })
}

/// 5 for "5321" and 42 for "42321". Shorter ones, such as "421", are more likely one number.
fn before_countdown(token: &Token) -> Option<Number> {
    if token.word.len() < 4 || !token.is_digits() {
        return None;
    }
    let steps = token.word.bytes().rev().zip(b'1'..=b'9');
    let steps = steps.take_while(|(digit, step)| digit == step).count();
    // The first digit is what is called.
    let countdown = steps.min(token.word.len() - 1);
    let (before, _) = token.word.split_at_checked(token.word.len() - countdown)?;
    let number: u64 = before.parse().ok().filter(|_| countdown >= 3)?;
    Some(number.into())
}

/// The numbers that follow each other from `at` without a mark between them.
fn groups(tokens: &[Token], at: usize) -> Option<Vec<Group>> {
    let (first, end) = up_to_thousands(tokens, at)?;
    // What is said in one word, or written with one digit.
    let is_digit = |value: u64, from: usize, end: usize| {
        let long = tokens
            .get(from)
            .is_some_and(|t| t.is_digits() && t.word.len() > 1);
        value < 10 && end == from + 1 && !long
    };
    let is_written = tokens.get(at)?.is_digits();
    // "One twenty", "ten fifteen", "1 20". But "10 15" is two numbers.
    let mut can_pair = end == at + 1 && first < if is_written { 10 } else { 100 };
    let mut only_digits = is_digit(first, at, end);
    let mut whole = Some(first);
    let mut groups = vec![Group {
        joined: whole.map(Number::from),
        end,
        value: first,
    }];
    let mut end = end;
    while groups.len() < MAX_GROUPS
        && let Some((value, next)) = next_group(tokens, end)
    {
        if only_digits && is_digit(value, end, next) {
            whole = whole.map(|whole| whole * 10 + value);
            if groups.len() >= MAX_SPOKEN_DIGITS {
                return None;
            }
        } else {
            whole = whole.filter(|_| can_pair && (10..=99).contains(&value));
            whole = whole.map(|whole| whole * 100 + value);
            only_digits = false;
        }
        can_pair = false;
        end = next;
        groups.push(Group {
            joined: whole.map(Number::from),
            end,
            value,
        });
    }
    // A decimal part belongs to the last one.
    let Some(parts) = fraction(tokens, end) else {
        // "Cue 5 4.5.1": nobody knows what the last one is.
        groups.pop();
        return (!groups.is_empty()).then_some(groups);
    };
    // "Cue 42 y media luz": more light, or cue 42.5.
    let is_half_of_next =
        connected(tokens, end + 1) == Some("media") && connected(tokens, end + 2).is_some();
    if !parts.is_empty() && !is_half_of_next {
        groups.pop();
    }
    for (i, (fraction, end, value)) in parts.into_iter().enumerate() {
        groups.push(Group {
            joined: whole.map(|whole| Number { whole, fraction }),
            end,
            // "Point three" belongs to the number, whatever follows.
            value: value.filter(|_| i > 0).unwrap_or(u64::MAX),
        });
    }
    Some(groups)
}

/// The next number of a row, at `at`.
fn next_group(tokens: &[Token], at: usize) -> Option<Part> {
    let token = tokens.get(at)?;
    // "4 2" and the "4-2" of a model that spells, but not "4/2".
    let follows =
        token.spaced || (token.tight && (!token.is_digits() || token.joined_by == Some('-')));
    if !follows {
        return None;
    }
    if token.word == "oh" || is_spoken_o(tokens, at) {
        return Some((0, at + 1));
    }
    up_to_thousands(tokens, at)
}

/// The o of "one o five". In "cuatro o cinco" and "4 o 5" it is a word.
fn is_spoken_o(tokens: &[Token], at: usize) -> bool {
    let is_english = |word: Option<&str>| word.is_some_and(|w| ENGLISH_DIGITS.contains(&w));
    let before = at.checked_sub(1).and_then(|before| tokens.get(before));
    tokens.get(at).is_some_and(|token| token.word == "o")
        && is_english(before.map(|token| token.word.as_str()))
        && is_english(connected(tokens, at + 1))
}

const ENGLISH_DIGITS: [&str; 9] = [
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
];

/// Whether what follows a number, at `end`, makes it a count. `alone`: no other number is before it.
/// Then a miss costs a call, so a doubtful word does not count.
fn counts_something(tokens: &[Token], end: usize, value: u64, alone: bool) -> bool {
    let word = |ahead: usize| connected(tokens, end + ahead);
    // Whether the clause ends before this word.
    let ends = |ahead: usize| {
        let next = tokens.get(end + ahead);
        next.is_none_or(|token| token.starts_clause)
    };
    let few = value < 10;
    match word(0) {
        Some(next) if COUNTED.contains(&next) => true,
        // "Cue one second verse" is a cue, and so is "cue three one second verse".
        Some("second" | "segundo") => value == 1 && ends(1),
        Some(next) if COUNTED_ONCE.contains(&next) => value == 1 && (!alone || ends(1)),
        // "One more time", "two more", but "cue 42 more light".
        Some("more" | "mas") => match word(1) {
            Some("people" | "personas") => false,
            Some("second" | "segundo") => value == 1,
            Some(next) => COUNTED.contains(&next) || COUNTED_ONCE.contains(&next),
            None => few && ends(1),
        },
        // "Two of them", "1 of 3", but "cue 42 of the second act".
        Some("of" | "de") => match word(1) {
            Some(next) if PRONOUNS.contains(&next) => true,
            Some(_) => few && up_to_thousands(tokens, end + 1).is_some(),
            None => false,
        },
        _ => false,
    }
}

/// What a number counts, whatever it is.
const COUNTED: &[&str] = &[
    "seconds", "minutes", "hours", "times", "bars", "beats", "measures", "people", "segundos",
    "minutos", "horas", "veces", "compases", "tiempos", "personas",
];

/// The same after "one", besides "second" and "segundo".
const COUNTED_ONCE: &[&str] = &[
    "minute", "hour", "time", "bar", "beat", "measure", "person", "minuto", "hora", "vez",
    "compas", "tiempo", "persona",
];

const PRONOUNS: &[&str] = &[
    "them", "us", "you", "ellos", "ellas", "nosotros", "nosotras", "ustedes",
];

/// One digit behind a decimal point, written or spoken, that stands alone.
fn digit(tokens: &[Token], at: usize) -> Option<char> {
    let token = tokens.get(at)?;
    if token.is_digits() {
        let alone = token.word.len() == 1 && token.spaced;
        return token.word.chars().next().filter(|_| alone);
    }
    if !token.is_connected() {
        return None;
    }
    if token.word == "oh" {
        return Some('0');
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
    // "Cue a hundred".
    let first = match tokens.get(at)?.word.as_str() {
        "a" if connected(tokens, at + 1) == Some("hundred") => {
            let rest = rest(tokens, at + 2, below_hundred);
            return Some(rest.map_or((100, at + 2), |(rest, end)| (100 + rest, end)));
        }
        word => u64::from(value(word)?),
    };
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

/// The digits behind a decimal point, the position behind them, and the value of the last one when it
/// was spoken alone.
type Decimals = (String, usize, Option<u64>);

/// The decimal part at `at`, empty when there is none. Spoken digit by digit it can end after each of
/// them, because "four point five three two one" is 4.5 and a countdown. `None` for something like
/// "4.5.1".
fn fraction(tokens: &[Token], at: usize) -> Option<Vec<Decimals>> {
    let goes_on = |at: usize| {
        let before = at.checked_sub(1).and_then(|before| tokens.get(before));
        let pair = before.zip(tokens.get(at));
        pair.is_some_and(|(left, right)| in_number(left, right))
    };
    let trimmed = |digits: &str| digits.trim_end_matches('0').to_owned();
    if goes_on(at) {
        let digits = tokens.get(at).filter(|token| token.is_digits())?;
        return (!goes_on(at + 1)).then(|| vec![(trimmed(&digits.word), at + 1, None)]);
    }
    let word = |ahead: usize| connected(tokens, at + ahead);
    match (word(0), word(1), word(2)) {
        (Some("and"), Some("a"), Some("half")) => return Some(vec![("5".into(), at + 3, None)]),
        (Some("y"), Some("medio" | "media"), _) => return Some(vec![("5".into(), at + 2, None)]),
        (Some("point" | "punto" | "coma"), Some(_), _) => {}
        _ => return Some(Vec::new()),
    }
    let start = at + 1;
    let mut digits = String::new();
    let mut parts = Vec::new();
    while digits.len() < MAX_SPOKEN_DIGITS
        && let Some(digit) = digit(tokens, start + digits.len())
    {
        digits.push(digit);
        let value = digit.to_digit(10).map(u64::from);
        parts.push((trimmed(&digits), start + digits.len(), value));
    }
    if !parts.is_empty() {
        return Some(parts);
    }
    if let Some(token) = tokens.get(start).filter(|token| token.is_digits()) {
        return Some(vec![(trimmed(&token.word), start + 1, None)]);
    }
    Some(match below_hundred(tokens, start) {
        Some((value, end)) => vec![(trimmed(&value.to_string()), end, None)],
        // "Cue cuarenta y dos punto."
        None => Vec::new(),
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
