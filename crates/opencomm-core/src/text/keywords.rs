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
    /// The patterns that can match at a cue: `q`, `cue`, `pie` and the rest are the same there.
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
    /// Has an "and" that is no part of a cue: "three, two and one" as a keyword.
    has_and: bool,
    /// The number of an entry that is only a cue, and whether a letter follows: 42 for "Q42A".
    cue: Option<(Number, bool)>,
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
            let is_like = letter.is_some_and(|c| matches!(c, 'q' | 'c' | 'p'))
                || begins_like_q(&first.token.word);
            if first.is_cue || is_like {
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
    ///   `Q42`, and `Q4` when there is no `Q42`. The first number always belongs to the cue.
    /// - A text that can be read in two ways, one of them a call of a keyword, is a hit: a missed call is
    ///   worse than a doubtful alert. When both ways are keywords, the likely one is found.
    /// - A countdown of three or more steps down to one does not belong to the cue, also when the
    ///   grammar takes its first step for a part of the number: "cue five three two one" is `Q5`, "cue
    ///   twenty three two one go" is `Q20`, "Q1 3, 2, 1" is `Q1`. The longer number, `Q23`, is found
    ///   when `Q20` is no keyword. But a countdown starts at three or at five, so an English "four" or
    ///   "six" stays: "cue twenty four three two one" is `Q24`, and `Q20` when there is no `Q24`. In the
    ///   same way as with 23, "cue twenty five minutes" is `Q20`. An "and", "y" or
    ///   "&" before a step changes nothing. After "cues" a countdown is one only behind a complete list,
    ///   one with an "and" or a range: "cues 5 and 6, 3, 2 and 1", but not "cues 5, 3, 2 and 1". The
    ///   last number of such a list is read as after one cue when the list goes up with that: "cues ten
    ///   and twenty five four three two one" is `Q10` and `Q20`, "cues twenty four and twenty five, four,
    ///   three, two, one" is `Q24` and `Q25`.
    /// - A model can write a cue and its countdown in one: "Q5321 go". From four digits on, `Q5` is
    ///   found there when no other keyword is.
    /// - Before a number, `Q`, `cue`, `queue` and `pie` are the same, also when the Q hangs on the
    ///   letters before it: `Q42` matches `cue cuarenta y dos`, and `LX` and `cue 17` match in `LXQ17`.
    ///   So are "kiu" and "kyu", which the models write for the Spanish "cue", and "Hugh" when nothing
    ///   is between it and the number.
    /// - "Number", "no.", "is", "es" and "es el" can stand between the cue and its number: "cue numbers
    ///   42 and 43", "the next cue is forty-two". After "is" and "es" a number that counts is never a
    ///   cue: "the cue is 8 bars long", "is five or six seconds late", "is one of the best". But "es
    ///   el 42 a dos minutos" and "is 42 or 2 minutes from now" name a cue.
    ///   With other words between them, "cue uh 42", there is no cue.
    /// - A single letter behind the number of a cue belongs to it: `Q42A`, `Q42 A`, "cue 42-A",
    ///   "Q42.A", "Q42/A" and "cue forty two A" are the same. Unless it hangs on a digit it must be a
    ///   capital, not before an apostrophe ("C'mon"), and "a", "y", "o", "e" and "I" are always words.
    ///   `Q42` is found in "cue 42A" too, unless `Q42A` is a keyword.
    /// - After "cues" or "pies" every number of a list is a cue: "cues 5, 6 and 7", "cues 42 & 43".
    ///   After one "cue", the numbers behind "and", "y" or "&" are too, and with them those before the
    ///   "and": "cue 5, 6 and 7". Without commas, "Q five six and seven" is `Q56` and `Q7` if there
    ///   is a `Q56`. Without the "and", "cue 5, 6, 7" is only `Q5`, and so is a count-in, "cue 5, one
    ///   and two and three". A range, "cues 42 to 45", "pies 5 al 8", "from cue 42 to cue 45", is each
    ///   keyword whose number lies in it, for up to 100 numbers.
    /// - A cue is not a cue when its number counts units of time or "times": "al pie dos segundos",
    ///   "cue 42 times". Other nouns, and "of" with a number, make a count only at the end of the
    ///   clause: "cue two of them" and "cue twelve people" are none, "cue twelve people are clear" is
    ///   one. "Cue one more time" is none, "cue 42 more light" is one.
    /// - `standby` also matches the Spanish calls "prevenidos" and, at the start of a sentence or
    ///   after a comma, "atentos".
    /// - A keyword with [`Keyword::exact`] has none of these spellings: its words must be in the text
    ///   as they are, in the same order. Case, accents and punctuation do not count here either.
    ///
    /// The hits are sorted and do not overlap (the longest wins), and their byte ranges refer to the
    /// original `text`, on character boundaries, from the first to the last matched letter or digit.
    /// Only the cues in a range share one place in the text, its end: "cues 42 to 45" gives `Q43` and
    /// `Q44` with the same byte range as `Q45`.
    ///
    /// Speech needs about a millisecond with the longest list of keywords. The worst texts and lists
    /// that anybody could make up, such as "q1 q1 q1" in both, need 1.5 s for 1,000 characters and 7.5 s
    /// for 5,000, on the thread that calls this.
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
        // The further numbers in the row of a single "cue". They take nothing from the others.
        let mut in_row: Vec<KeywordHit> = Vec::new();
        // Without the "and" in a countdown. Only a keyword that has one itself needs the text as it is.
        let is_cue = |number: &Number| {
            let mut cues = self
                .patterns
                .iter()
                .filter_map(|pattern| pattern.cue.as_ref());
            cues.any(|(cue, has_letter)| cue == number && !has_letter)
        };
        let without_and = without_and_in_countdowns(text, &tokens, &is_cue);
        let read = without_and.as_deref();
        let read = read.map(|text| (words(text, super::tokens(text)), true));
        let written = (words(text, tokens), read.is_none());
        // The cues in the ranges, each with the range in the text that marks them all.
        let mut ranges: Vec<(KeywordHit, Vec<String>)> = Vec::new();
        for (words, is_read) in read.iter().chain([&written]) {
            let is_read = *is_read;
            for (first, word) in words.iter().enumerate() {
                if let Some(range) = word.range.as_ref().filter(|_| is_read) {
                    ranges.extend(self.in_range(range, word, words));
                }
                // The A of "Q42A" is not the name "A".
                if word.is_glued_letter {
                    continue;
                }
                let letter = word.token.word.chars().next();
                let by_first = letter.filter(|_| !word.is_cue);
                let by_first = by_first.and_then(|letter| self.by_first.get(&letter));
                let at_cue = (word.is_cue || word.after_cues).then_some(&self.at_cue);
                let candidates = by_first.into_iter().chain(at_cue).flatten();
                for pattern in candidates.filter_map(|at| self.patterns.get(*at)) {
                    if without_and.is_some() && pattern.has_and == is_read {
                        continue;
                    }
                    if pattern.only_as_call && !word.token.starts_clause {
                        continue;
                    }
                    if let Some(found) = match_words(&pattern.words, words, first)
                        && let Some(last) = words.get(..found.end).and_then(<[Word]>::last)
                    {
                        let hit = KeywordHit {
                            keyword: pattern.keyword.clone(),
                            start: word.token.start,
                            end: last.token.end,
                        };
                        if word.in_row && pattern.starts_with_cue() {
                            in_row.push(hit);
                        } else if found.with_countdown {
                            doubtful.push(hit);
                        } else {
                            hits.push(hit);
                        }
                    }
                }
            }
        }
        // The sort is stable: with equal ranges, the keyword that is configured first wins, and
        // before it all the cues that end there.
        hits.splice(0..0, ranges.iter().map(|(hit, _)| hit.clone()));
        for hits in [&mut hits, &mut doubtful, &mut in_row] {
            hits.sort_by_key(|hit| (Reverse(hit.end - hit.start), hit.start));
        }
        // Sorted by position and without overlaps, so only the two neighbors can be in the way.
        let mut kept: Vec<KeywordHit> = Vec::new();
        for hit in hits.into_iter().chain(doubtful).chain(in_row) {
            let at = kept.partition_point(|other| other.start < hit.start);
            let after_previous = kept[..at].last().is_none_or(|other| other.end <= hit.start);
            if after_previous && kept.get(at).is_none_or(|next| hit.end <= next.start) {
                kept.insert(at, hit);
            }
        }
        if ranges.is_empty() {
            return kept;
        }
        let in_range = |hit: KeywordHit| {
            let range = ranges.iter().find(|(range, _)| *range == hit);
            let Some((range, keywords)) = range else {
                return vec![hit];
            };
            let each = keywords.iter().map(|keyword| KeywordHit {
                keyword: keyword.clone(),
                ..*range
            });
            each.collect()
        };
        kept.into_iter().flat_map(in_range).collect()
    }

    /// The keywords whose number is in the range that ends at `word`, in the order of the numbers.
    fn in_range(
        &self,
        range: &Range,
        word: &Word,
        words: &[Word],
    ) -> Option<(KeywordHit, Vec<String>)> {
        let cues = self
            .at_cue
            .iter()
            .filter_map(|at| self.patterns.get(*at))
            .filter_map(|pattern| Some((pattern.cue.as_ref()?, &pattern.keyword)));
        // The first number itself is found where it stands.
        let mut found: Vec<_> = cues
            .filter(|((number, letter), _)| {
                let above = number.whole > range.from || !number.fraction.is_empty() || *letter;
                let is_last = number.whole == range.to && number.fraction.is_empty();
                number.whole >= range.from && above && (number.whole < range.to || is_last)
            })
            .collect();
        found.sort_by(|((a, _), _), ((b, _), _)| {
            (a.whole, &a.fraction).cmp(&(b.whole, &b.fraction))
        });
        let mut keywords: Vec<String> = Vec::new();
        for (_, keyword) in found {
            if !keywords.contains(keyword) {
                keywords.push(keyword.clone());
            }
        }
        let hit = KeywordHit {
            keyword: keywords.first()?.clone(),
            start: word.token.start,
            end: words.get(range.end.checked_sub(1)?)?.token.end,
        };
        Some((hit, keywords))
    }
}

impl Pattern {
    fn new(spelling: &str, keyword: &Keyword, only_as_call: bool) -> Self {
        let words = words(spelling, tokens(spelling));
        let cue = only_cue(&words);
        let is_and = |word: &Word| matches!(&*word.token.word, "and" | "y");
        Self {
            has_and: cue.is_none() && words.iter().any(is_and),
            cue,
            words,
            keyword: keyword.word.clone(),
            only_as_call,
        }
    }

    fn starts_with_cue(&self) -> bool {
        self.words.first().is_some_and(|word| word.is_cue)
    }
}

/// The position behind the cue at `at` and the words before its number.
fn behind_cue(words: &[Word], at: usize) -> usize {
    let rest = words.get(at + 1..).unwrap_or_default();
    at + 1 + rest.iter().take_while(|word| word.is_filler).count()
}

fn only_cue(words: &[Word]) -> Option<(Number, bool)> {
    words.first().filter(|word| word.is_cue)?;
    let (number, end) = words
        .get(behind_cue(words, 0))?
        .number
        .as_ref()?
        .longest()?;
    let has_letter = words.get(*end).is_some_and(|word| word.is_cue_letter);
    (end + usize::from(has_letter) == words.len()).then(|| (number.clone(), has_letter))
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
    /// "Q", "cue", "pie" and the like before a number that counts nothing.
    is_cue: bool,
    /// "number", "is" or "es el" between a cue and its number.
    is_filler: bool,
    /// A further number of "cues 42 and 43": it is a cue without a word of its own.
    after_cues: bool,
    /// The same, and only because the row after one "cue" ends with "and": the 6 of "cue 5, 6 and 7".
    in_row: bool,
    /// The last number of a range of cues starts here, or the word for a cue before it.
    range: Option<Range>,
    /// The A of "cue 42 A", which belongs to the cue.
    is_cue_letter: bool,
    /// The A of "42A".
    is_glued_letter: bool,
    /// The number that starts here, in digits or in words.
    number: Option<Reading>,
}

/// "42 to 45" after "cues".
#[derive(Clone)]
struct Range {
    from: u64,
    to: u64,
    /// The position behind the last number and its letter.
    end: usize,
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

/// The word, and how the models write it when a Spanish speaker says it.
fn is_q(word: &str) -> bool {
    matches!(word, "q" | "cue" | "queue" | "kiu" | "kyu")
}

/// Another spelling of the models. It is a name too, so it is a cue only directly before a number.
const NAME_FOR_Q: &str = "hugh";

fn sounds_like_q(word: &str) -> bool {
    is_q(word) || word == NAME_FOR_Q
}

/// Whether a keyword that begins with `word` can match at one of the other spellings as an ordinary
/// word: "Hugh", "K.I.U.".
fn begins_like_q(word: &str) -> bool {
    let mut spellings = ["kiu", "kius", "kyu", NAME_FOR_Q].into_iter();
    spellings.any(|cue| cue.starts_with(word) || word.starts_with(cue))
}

/// A range with more numbers is more likely a mistake than a call.
const MAX_RANGE: u64 = 100;

fn words(text: &str, tokens: Vec<Token>) -> Vec<Word> {
    let tokens = split_cues(text, tokens);
    let mut numbers: Vec<_> = (0..tokens.len()).map(|at| number(&tokens, at)).collect();
    let cues = Cues::find(text, &tokens, &mut numbers);
    let is_glued = |at: usize| is_glued_letter(&tokens, at);
    let is_glued: Vec<bool> = (0..tokens.len()).map(is_glued).collect();
    tokens
        .into_iter()
        .zip(numbers)
        .zip(cues.0.into_iter().zip(is_glued))
        .map(|((token, number), (cue, is_glued_letter))| Word {
            token,
            is_cue: cue.is_cue,
            is_filler: cue.is_filler,
            after_cues: cue.after_cues,
            in_row: cue.in_row,
            range: cue.range,
            is_cue_letter: cue.is_letter,
            is_glued_letter,
            number,
        })
        .collect()
}

/// A letter directly behind a digit, as [`split_cues`] leaves it.
fn is_glued_letter(tokens: &[Token], at: usize) -> bool {
    let before = at.checked_sub(1).and_then(|before| tokens.get(before));
    before.zip(tokens.get(at)).is_some_and(|(left, right)| {
        left.end == right.start && left.is_digits() && !right.is_digits()
    })
}

/// What a word is for a cue, see [`Word`].
#[derive(Clone, Default)]
struct Cue {
    is_cue: bool,
    is_filler: bool,
    after_cues: bool,
    in_row: bool,
    range: Option<Range>,
    is_letter: bool,
}

struct Cues(Vec<Cue>);

impl Cues {
    fn find(text: &str, tokens: &[Token], numbers: &mut [Option<Reading>]) -> Self {
        let mut cues = Self(vec![Cue::default(); tokens.len()]);
        let row = Row { text, tokens };
        for at in 0..tokens.len() {
            let number_at = row.behind_filler(at + 1);
            let is_call = numbers.get(number_at).and_then(Option::as_ref);
            if is_call.is_none_or(|number| number.counts) {
                continue;
            }
            // "Was that the cue? 42 people are waiting." And "the cue is 8 bars long" is no cue 8,
            // but "cue 8 bars before the end" is.
            let is_linked = matches!(row.word(at + 1), "is" | "es") && number_at > at + 1;
            if is_linked && row.is_percent(number_at) {
                continue;
            }
            if (is_linked || !row.goes_on(at + 1)) && row.counts(number_at) {
                continue;
            }
            if is_linked && row.counts_after_is(at + 1, number_at) {
                continue;
            }
            // "Cue, 12, go." is a cue, but "me duele el pie, 42 personas" is not.
            let close = || row.connected(at + 1) && row.connected(number_at);
            let word = row.word(at);
            let is_name = word == NAME_FOR_Q && number_at == at + 1;
            if is_q(word) || row.is_plural(at) || ((word == "pie" || is_name) && close()) {
                cues.list(&row, numbers, at, number_at);
            } else if word == "pies" && close() {
                // One number after "pies" is a length.
                let before = cues.0.clone();
                if cues.list(&row, numbers, at, number_at) < 2 {
                    cues = Self(before);
                }
            }
        }
        cues
    }

    fn set(&mut self, at: usize, change: impl FnOnce(&mut Cue)) {
        if let Some(cue) = self.0.get_mut(at) {
            change(cue);
        }
    }

    /// Marks the cue at `at`, whose number is at `number_at`, and the numbers that go on with it: "cues
    /// 5, 6 and 7", "cue 42 and 43", "cues 42 to 45", "cue 5, 6 and 7". Gives how many numbers there are.
    fn list(
        &mut self,
        row: &Row,
        numbers: &mut [Option<Reading>],
        at: usize,
        number_at: usize,
    ) -> usize {
        self.set(at, |cue| cue.is_cue = true);
        for at in at + 1..number_at {
            self.set(at, |cue| cue.is_filler = true);
        }
        let is_list = row.is_plural(at) || row.word(at) == "pies";
        let from_here = (1..=3).filter_map(|back| at.checked_sub(back));
        let is_range = is_list
            || from_here
                .into_iter()
                .any(|at| matches!(row.word(at), "from" | "del" | "desde"));
        // Where each number starts, with the value of the first of those that follow it directly.
        let mut found: Vec<(usize, u64)> = Vec::new();
        let mut number_at = number_at;
        // The position behind the numbers that can be read as one from an earlier position, and
        // that one.
        let mut whole = (0, 0);
        // Whether a range is written like the digits of one number.
        let mut spelled = false;
        // After one "cue": where the row that ends with "and" and a number has its "and", and whether
        // numbers without a mark between them are apart in it.
        let mut row_end = 0;
        let mut is_apart = false;
        let mut in_row = false;
        while let Some(reading) = numbers.get(number_at).and_then(Option::as_ref) {
            let (Some((first, first_end)), Some((longest, _))) =
                (reading.numbers.first(), reading.numbers.last())
            else {
                break;
            };
            if number_at >= whole.0 {
                whole = (reading.end, longest.whole);
            }
            let has_letter = row.has_letter(reading.end);
            if has_letter {
                self.set(reading.end, |cue| cue.is_letter = true);
            }
            found.push((number_at, first.whole));
            let behind = reading.end + usize::from(has_letter);
            // "Cues one oh five and one oh six" has no cue 5.
            let can_split = *first_end < reading.end && !row.is_zero(*first_end);
            if !is_list && row_end <= behind {
                let from = if can_split { *first_end } else { behind };
                row_end = row.end_of_row(numbers, from, first.whole).unwrap_or(0);
            }
            let split = can_split && (is_list || *first_end < row_end);
            let next = if split { *first_end } else { behind };
            let is_inside = next < row_end;
            is_apart |= is_inside && split;
            in_row |= is_inside && !split;
            let link = if is_inside {
                Some((Link::And, next))
            } else {
                row.link(next, is_list, is_range)
            };
            let Some((link, next_at)) = link else {
                break;
            };
            // "From cue 42 to cue 45" has its second cue already.
            let is_named = link == Link::To && sounds_like_q(row.word(next_at));
            let start = next_at;
            let next_at = if is_named {
                row.behind_filler(next_at + 1)
            } else {
                next_at
            };
            let Some(next) = numbers.get(next_at).and_then(Option::as_ref) else {
                break;
            };
            if next.is_count
                || row.is_no_cue(next_at, next, first.whole, is_list && link == Link::And)
            {
                break;
            }
            if !is_named {
                self.set(next_at, |cue| {
                    cue.after_cues = true;
                    cue.in_row = in_row;
                });
            }
            if link == Link::To
                && let Some((to, end)) = next.numbers.last()
                // "4-7" can also be a spelled 47, but after "cues" it is no such number.
                && let from = if split { first.whole } else { whole.1 }
                && let Some(1..MAX_RANGE) = to.whole.checked_sub(from)
            {
                spelled |= split;
                let range = Range {
                    from,
                    to: to.whole,
                    end: end + usize::from(row.has_letter(*end)),
                };
                self.set(start, |cue| cue.range = Some(range));
            }
            number_at = next_at;
        }
        // "Cues five six and seven" goes up in steps of one, so that is not cue 56. After one "cue" it
        // is, when there is a cue 56.
        let in_steps = found
            .windows(2)
            .all(|pair| matches!(pair, [(_, a), (_, b)] if a.checked_add(1) == Some(*b)));
        if spelled || (found.len() > 2 && in_steps && !is_apart) {
            for (at, _) in &found {
                if let Some(reading) = numbers.get_mut(*at).and_then(Option::as_mut) {
                    reading.prefer_first();
                }
            }
        }
        found.len()
    }
}

/// How a number goes on with the one before it.
#[derive(PartialEq, Eq)]
enum Link {
    And,
    To,
}

/// See [`Row::without_and`].
fn without_and_in_countdowns(
    text: &str,
    tokens: &[Token],
    is_cue: &dyn Fn(&Number) -> bool,
) -> Option<String> {
    let is_and = |token: &Token| matches!(&*token.word, "and" | "y");
    let is_one = |at| up_to_thousands(tokens, at).is_some_and(|(value, _)| value == 1);
    let row = Row { text, tokens };
    let has_list = || (0..tokens.len()).any(|at| row.is_plural(at) || row.word(at) == "pies");
    // Nearly every text ends here, before the costly part.
    if !(text.contains('&') || tokens.iter().any(is_and) || has_list())
        || !(0..tokens.len()).any(is_one)
    {
        return None;
    }
    let tokens = &split_cues(text, tokens.to_vec());
    Row { text, tokens }.without_and(is_cue)
}

/// The words around the numbers of cues.
struct Row<'a> {
    text: &'a str,
    tokens: &'a [Token],
}

impl Row<'_> {
    fn word(&self, at: usize) -> &str {
        self.tokens.get(at).map_or("", |token| token.word.as_str())
    }

    fn value(&self, at: usize) -> Option<u64> {
        up_to_thousands(self.tokens, at).map(|(value, _)| value)
    }

    fn is_zero(&self, at: usize) -> bool {
        self.word(at) == "oh" || self.value(at) == Some(0)
    }

    fn goes_on(&self, at: usize) -> bool {
        self.tokens.get(at).is_some_and(Token::goes_on)
    }

    /// Whether the number at `at` counts something, also when the clause goes on behind it.
    fn counts(&self, at: usize) -> bool {
        up_to_thousands(self.tokens, at)
            .is_some_and(|(value, end)| counts_something(self.tokens, end, value, false))
    }

    /// Whether the number at `number_at`, with "is" or "es" before it at `at`, counts something together
    /// with the words behind it: "is five or six seconds", "es cinco a seis segundos", "is one of the best".
    fn counts_after_is(&self, at: usize, number_at: usize) -> bool {
        if let ("is", "one", "of") | ("es", "uno", "de") =
            (self.word(at), self.word(at + 1), self.word(at + 2))
            && self.connected(at + 2)
        {
            return true;
        }
        // "Es el cuarenta y dos a dos minutos" names a cue.
        let is_named = number_at
            .checked_sub(1)
            .is_some_and(|before| self.word(before) == "el");
        up_to_thousands(self.tokens, number_at).is_some_and(|(number, or)| {
            !is_named
                && matches!(self.word(or), "or" | "to" | "o" | "a")
                // "The next cue is 42 or 2 minutes from now".
                && self.value(or + 1).is_some_and(|second| second > number)
                // "The next cue is 42 A two minutes".
                && !self.has_letter(or)
                && self.connected(or)
                && self.connected(or + 1)
                && self.counts(or + 1)
        })
    }

    fn connected(&self, at: usize) -> bool {
        self.tokens.get(at).is_some_and(Token::is_connected)
    }

    /// What is written between the word at `at` and the one before it.
    fn gap(&self, at: usize) -> &str {
        let before = at.checked_sub(1).and_then(|before| self.tokens.get(before));
        let gap = before.zip(self.tokens.get(at));
        gap.and_then(|(left, right)| self.text.get(left.end..right.start))
            .map_or("", str::trim)
    }

    fn is_plural(&self, at: usize) -> bool {
        matches!(self.word(at), "cues" | "queues" | "qs" | "kius")
            // "Q's 42 and 43".
            || (is_q(self.word(at)) && self.is_plural_s(at + 1))
    }

    fn is_plural_s(&self, at: usize) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|token| token.suffix && token.word == "s")
    }

    /// The position behind the words between a cue and its number, if there are any at `at`.
    fn behind_filler(&self, at: usize) -> usize {
        // "The next cue is 42", "el cue es el número 42", but not "was that the cue? Is 42 ready?".
        let link = self.word(at);
        if matches!(link, "is" | "es") && self.connected(at) {
            let is_article = link == "es" && self.word(at + 1) == "el";
            let number_at = at + 1 + usize::from(is_article);
            let number_at = number_at + usize::from(self.is_number_word(number_at));
            let is_near = self.goes_on(number_at) || self.gap(number_at) == ":";
            return if is_near { number_at } else { at };
        }
        let is_filler = match self.word(at) {
            _ if self.is_number_word(at) => true,
            // "Cue no. 42", but not "cue? No, 42".
            "no" | "num" => {
                let end = self
                    .tokens
                    .get(at)
                    .map_or(self.text.len(), |token| token.end);
                let rest = self.text.get(end..);
                self.connected(at) && rest.is_some_and(|rest| rest.starts_with('.'))
            }
            // "Cues del 42 al 45".
            "del" | "from" => at
                .checked_sub(1)
                .is_some_and(|before| self.is_plural(before)),
            "s" => {
                let before = at.checked_sub(1).map(|before| self.word(before));
                before.is_some_and(is_q) && self.is_plural_s(at)
            }
            _ => false,
        };
        at + usize::from(is_filler)
    }

    fn is_number_word(&self, at: usize) -> bool {
        let word = self.word(at);
        matches!(word, "number" | "numbers" | "numero" | "numeros" | "nº")
    }

    /// Whether the letter of a cue is at `at`, behind its number: "42A", "42-A", "42/A", "42 A". The words
    /// "a", "y", "o", "e" and "I" are none.
    fn has_letter(&self, at: usize) -> bool {
        let Some(token) = self.tokens.get(at) else {
            return false;
        };
        if !token.single().is_some_and(char::is_alphabetic) {
            return false;
        }
        if is_glued_letter(self.tokens, at) {
            return true;
        }
        let written = self.text.get(token.start..token.end).unwrap_or_default();
        let next = self.tokens.get(at + 1);
        // "Cue 42 A-2" speaks to A2, and "Cue 42 C'mon" has no letter.
        let is_alone = next.is_none_or(|next| {
            !next.is_behind_apostrophe() && (!next.tight || next.joined_by.is_none())
        });
        (token.spaced || (token.tight && token.joined_by.is_some()))
            && written.chars().next().is_some_and(char::is_uppercase)
            && token.word != "i"
            && is_alone
    }

    /// How a list goes on at `at`, behind a number, and where the next number must be. `is_list`:
    /// after "cues", where commas and separate numbers go on with it too.
    fn link(&self, at: usize, is_list: bool, is_range: bool) -> Option<(Link, usize)> {
        let token = self.tokens.get(at)?;
        let gap = self.gap(at);
        let word = self.word(at);
        let follows = token.is_connected() || token.after_pause;
        // After "cues" also "42. And 43".
        if matches!(word, "and" | "y") && (is_list || (follows && self.connected(at + 1))) {
            return Some((Link::And, at + 1));
        }
        if gap.trim_start_matches([',', ' ']) == "&" {
            return Some((Link::And, at));
        }
        let is_to = matches!(word, "to" | "through" | "thru" | "al" | "a" | "hasta");
        if is_range && token.is_connected() && is_to && self.connected(at + 1) {
            let is_article = word == "hasta" && self.word(at + 1) == "el";
            return Some((Link::To, at + 1 + usize::from(is_article)));
        }
        if is_list && matches!(gap, "-" | "\u{2013}" | "\u{2014}") && token.is_digits() {
            return Some((Link::To, at));
        }
        (is_list && (token.spaced || token.after_pause || matches!(gap, "/" | "+")))
            .then_some((Link::And, at))
    }

    /// Where the next number of a countdown or a count can stand, with or without an "and" before it,
    /// when the number before it ends at `at`.
    fn behind_and(&self, at: usize) -> Option<usize> {
        let is_and = matches!(self.word(at), "and" | "y") && self.goes_on(at);
        let next = at + usize::from(is_and);
        let is_ampersand = || {
            self.gap(next)
                .trim_start_matches([' ', ',', '.', '\u{2026}'])
                == "&"
        };
        (self.goes_on(next) || is_ampersand()).then_some(next)
    }

    /// The text with spaces for each "and", "y" and "&" before a step of a countdown, or `None` when
    /// there is none: "cue twenty three, two and one" is read as "cue twenty three, two, one". After
    /// "cues" the steps are a list, and the text stays as it is, until a number has followed "and" or
    /// "to". Then the list is complete, and a countdown behind it is cut off: "cues 5 and 6, 3, 2 and 1"
    /// is read as "cues 5 and 6; 3, 2 and 1". When it begins inside the last number, as in "cues ten and
    /// twenty three, two and one", and `is_cue` says that there is a cue 20, it is read as after one cue.
    fn without_and(&self, is_cue: &dyn Fn(&Number) -> bool) -> Option<String> {
        let mut text = None;
        let mut after_cue = false;
        let (mut in_list, mut is_complete) = (false, false);
        // The last number, 0 when it has a letter, and the position behind it.
        let mut before = (0, 0);
        // Where each number of the list starts, and whether it hangs on the one before it, as the "twenty"
        // of "one twenty". The list can be complete with the last one.
        let mut starts: Vec<(usize, bool)> = Vec::new();
        let mut ends_list = false;
        for at in 0..self.tokens.len() {
            let word = self.word(at);
            if self.is_plural(at) || word == "pies" {
                (after_cue, in_list, is_complete) = (false, true, false);
                starts.clear();
            } else if sounds_like_q(word) || word == "pie" {
                (after_cue, in_list) = (true, false);
            }
            let number = up_to_thousands(self.tokens, at).filter(|_| after_cue || in_list);
            let Some((first, end)) = number else {
                continue;
            };
            let number = if self.has_letter(end) && !is_q(self.word(end)) {
                (0, end + 1)
            } else {
                (first, end)
            };
            if in_list {
                // The "two" of "forty two" is no number of its own. But as after one cue, the "five" of
                // "cues ten and twenty five, four, three" is the first step, and there the list ends.
                if number.1 == before.1 {
                    let mut gaps = Vec::new();
                    if ends_list
                        && (3..=MAX_GROUPS as u64).contains(&first)
                        && self.goes_down(first, end, &mut gaps)
                    {
                        let mut read = text.clone();
                        self.remove_ands(gaps, &mut read);
                        let round = self.round_before(&starts, at, read.as_deref(), is_cue);
                        if round.is_some() {
                            self.write_gap(at, at, b';', &mut read);
                            (text, in_list) = (read, false);
                        }
                    }
                    continue;
                }
                let link = self.link(before.1, true, true);
                let link = link.and_then(|(link, next)| (next == at).then_some(link));
                let has_word = at > before.1;
                // "Cues 5-4-3-2-1" has no range.
                let is_range = link == Some(Link::To) && (has_word || first >= before.0);
                let goes_down = || first > 2 && self.goes_down(first, end, &mut Vec::new());
                if is_complete && link.is_some() && !is_range && goes_down() {
                    self.write_gap(before.1, at, b';', &mut text);
                }
                let has_and = link.is_some() && (has_word || self.gap(at).contains('&'));
                is_complete |= is_range || has_and;
                let gap = self.gap(at);
                let is_joined = match link {
                    // "One-twenty" and "one oh five".
                    None => gap == "-" || self.is_zero(at.saturating_sub(1)),
                    Some(_) => gap.is_empty() && !has_word,
                };
                // Only the hundreds have a number that hangs on them: not "ten one".
                let has_hundreds = (1..10).contains(&before.0);
                let hangs_on = is_joined && has_hundreds && !starts.is_empty();
                ends_list = is_complete && (link.is_some() || hangs_on);
                starts.push((at, hangs_on));
                before = number;
                continue;
            }
            let follows = self.behind_and(before.1) == Some(at);
            // The first step can hang on the number before it: "23, two and one".
            let is_joined = follows && before.0 > 20 && before.0 % 10 == 3;
            let least = if is_joined { 2 } else { 3 };
            let mut gaps = Vec::from_iter(follows.then_some((before.1, at)));
            before = number;
            if (least..=MAX_GROUPS as u64).contains(&first) && self.goes_down(first, end, &mut gaps)
            {
                self.remove_ands(gaps, &mut text);
            }
        }
        String::from_utf8(text?).ok()
    }

    /// The round number that is called when the last number of a list is read as after one cue and the
    /// countdown behind it begins inside it, at `step`: 20 for "twenty three, two, one", 120 for "one
    /// twenty five four three two one", and `None` for "twenty four, three, two, one", "treinta y tres"
    /// and "23". `None` also when the list does not go up to it: "cues 24 and twenty five, four, three".
    /// `starts`: see [`without_and`](Self::without_and). `read` is the text without the "and"s of the
    /// countdown.
    fn round_before(
        &self,
        starts: &[(usize, bool)],
        step: usize,
        read: Option<&[u8]>,
        is_cue: &dyn Fn(&Number) -> bool,
    ) -> Option<Number> {
        let read = read.map_or(Some(self.text), |read| std::str::from_utf8(read).ok())?;
        let tokens = split_cues(read, super::tokens(read));
        // The words keep their places in the text.
        let place = |at: usize| {
            let start = self.tokens.get(at)?.start;
            tokens.iter().position(|token| token.start == start)
        };
        let last = starts.len().checked_sub(1)?;
        let last_at = place(starts.get(last)?.0)?;
        // Where the number begins that the one at `nth` hangs on: the "one" of "one twenty".
        let whole = |nth: usize| {
            starts
                .get(..=nth)?
                .iter()
                .rposition(|(_, hangs_on)| !hangs_on)
        };
        // The keyword that is found for the last number when it is read from `nth` on, and its end.
        let called = |nth: usize| {
            let reading = number(&tokens, place(starts.get(nth)?.0)?)?;
            let mut found = reading
                .numbers
                .iter()
                .rev()
                .chain(reading.doubtful.iter().rev());
            let found = found.find(|(number, end)| *end > last_at && is_cue(number));
            Some((nth, found?.clone()))
        };
        let (from, (round, end)) = called(whole(last)?).or_else(|| called(last))?;
        if place(step) != Some(end) {
            return None;
        }
        let Some(before) = from.checked_sub(1) else {
            return Some(round);
        };
        // "One twenty four" is 124 when that is a cue, and beside 120 when 24 is none. "Seven three eleven"
        // is 73 and 11.
        let before_at = starts.get(before)?.0;
        let (long, long_end) = number(self.tokens, starts.get(whole(before)?)?.0)?.whole;
        let short = Number::from(self.value(before_at)?);
        let is_long =
            long_end > before_at && (is_cue(&long) || (round.whole >= 100 && !is_cue(&short)));
        let before = if is_long { long } else { short };
        (round.whole > before.whole).then_some(round)
    }

    /// Takes the "and" out of each of the `gaps` between the steps of a countdown.
    fn remove_ands(&self, gaps: Vec<(usize, usize)>, text: &mut Option<Vec<u8>>) {
        for (nth, (end, next)) in gaps.into_iter().enumerate() {
            self.remove_and(end, next, nth == 0, text);
        }
    }

    /// Whether the numbers behind `first`, which ends at `end`, go down in steps to one. Adds the end of
    /// each number and the position of the next one to `gaps`.
    fn goes_down(&self, first: u64, mut end: usize, gaps: &mut Vec<(usize, usize)>) -> bool {
        (1..first).rev().all(|step| {
            let next = self.behind_and(end);
            let number = next.and_then(|next| Some((next, up_to_thousands(self.tokens, next)?)));
            let Some((next, (value, next_end))) = number else {
                return false;
            };
            gaps.push((end, next));
            end = next_end;
            // "Cue twenty three and two, one minute left".
            value == step && (step > 1 || !self.counts(next))
        })
    }

    /// Writes spaces over the "and" between a number that ends at `end` and the next one, at `next`, or a
    /// comma and spaces when there is a pause too, or when `is_first`: "cue 3 and 2, 1" has no cue 32.
    fn remove_and(&self, end: usize, next: usize, is_first: bool, text: &mut Option<Vec<u8>>) {
        let written = self.text.get(self.between(end, next)).unwrap_or_default();
        if end < next || written.contains('&') {
            let has_pause = is_first || written.contains([',', '.', '\u{2026}']);
            self.write_gap(end, next, if has_pause { b',' } else { b' ' }, text);
        }
    }

    /// Writes `mark` and spaces between a number that ends at `end` and the next one, at `next`.
    fn write_gap(&self, end: usize, next: usize, mark: u8, text: &mut Option<Vec<u8>>) {
        let text = text.get_or_insert_with(|| self.text.as_bytes().to_vec());
        if let Some([first, rest @ ..]) = text.get_mut(self.between(end, next)) {
            *first = mark;
            rest.fill(b' ');
        }
    }

    /// The bytes between a number that ends at `end` and the next one, at `next`.
    fn between(&self, end: usize, next: usize) -> std::ops::Range<usize> {
        let left = end.checked_sub(1).and_then(|left| self.tokens.get(left));
        let gap = left.zip(self.tokens.get(next));
        gap.map_or(0..0, |(left, right)| left.end..right.start)
    }

    /// Whether the numbers from `at` are a count-in and no cues: "one and two and three and four".
    fn is_count_in(&self, mut at: usize) -> bool {
        let mut steps = 0;
        while let Some((value, end)) = up_to_thousands(self.tokens, at) {
            if value != steps + 1 {
                return false;
            }
            steps = value;
            match self.behind_and(end) {
                Some(next) => at = next,
                None => break,
            }
        }
        steps > 2
    }

    /// Where the "and" stands before the last number of a row, when `at` is behind a number, `before`,
    /// and the row goes on there with a comma or without a mark: "cue 5, 6 and 7". `None` when there
    /// is no "and", when a count or a countdown is among the numbers, or when they are a count-in.
    fn end_of_row(
        &self,
        numbers: &[Option<Reading>],
        mut at: usize,
        mut before: u64,
    ) -> Option<usize> {
        // How many numbers up to here go down in steps of one.
        let mut steps = 1;
        let mut is_first = true;
        // "Cue 0, 1, 2 and 3" is a list.
        if before > 0 && self.is_count_in(at) {
            return None;
        }
        loop {
            // "Cue 5 and 6" is no such row.
            let last = self.link(at, false, false).filter(|_| !is_first);
            let number_at = last.as_ref().map_or(at, |(_, next)| *next);
            if last.is_none() && !self.tokens.get(at)?.spaced && self.gap(at) != "," {
                return None;
            }
            let reading = numbers.get(number_at)?.as_ref()?;
            let (number, first_end) = reading.numbers.first()?;
            if reading.is_count || self.is_no_cue(number_at, reading, before, false) {
                return None;
            }
            let goes_down = number.whole.checked_add(1) == Some(before);
            steps = if goes_down { steps + 1 } else { 1 };
            if last.is_some() {
                // "Cue five, three, two and one".
                let is_countdown = steps > 2 && number.whole == 1;
                return (!is_countdown).then_some(at);
            }
            before = number.whole;
            is_first = false;
            at = if *first_end < reading.end && !self.is_zero(*first_end) {
                *first_end
            } else {
                reading.end + usize::from(self.has_letter(reading.end))
            };
        }
    }

    fn is_percent(&self, at: usize) -> bool {
        up_to_thousands(self.tokens, at).is_some_and(|(_, end)| self.is_percent_sign(end))
    }

    /// Whether "%" or its word stands behind the number that ends before `end`.
    fn is_percent_sign(&self, end: usize) -> bool {
        let last = end.checked_sub(1).and_then(|last| self.tokens.get(last));
        let rest = last.and_then(|token| self.text.get(token.end..));
        rest.is_some_and(|rest| rest.trim_start().starts_with('%'))
            || self.word(end) == "percent"
            || (self.word(end) == "por" && self.word(end + 1) == "ciento")
    }

    /// Whether the number at `at` belongs to something else than a list of cues: a count, a
    /// countdown, or outside of a list after "cues" a percentage. `before`: the number before it.
    fn is_no_cue(&self, at: usize, reading: &Reading, before: u64, in_list: bool) -> bool {
        let is_countdown = countdown(self.tokens, at)
            .is_some_and(|steps| steps > 2 || (steps == 2 && before == 3));
        let is_percent = self.is_percent_sign(reading.end);
        is_countdown || (is_percent && !in_list) || self.counts(at)
    }
}

/// Takes the cue out of "Q42", "LXQ17" and "LXQ quince", as if it was written "LX-Q-17", and its
/// letter off the number: "Q42A", "cue 42A".
fn split_cues(text: &str, tokens: Vec<Token>) -> Vec<Token> {
    let mut split = Vec::with_capacity(tokens.len());
    // Whether a cue was named before, so that "42A" can be one more.
    let mut after_cue = false;
    for at in 0..tokens.len() {
        let token = &tokens[at];
        // The A of "Q42A", and of "cue 42A".
        let glued = token
            .word
            .bytes()
            .next_back()
            .filter(u8::is_ascii_lowercase);
        let cut = token.word.len() - usize::from(glued.is_some());
        let (word, letter) = token.word.split_at_checked(cut).unwrap_or_default();
        let (word, letter) = if word.ends_with(|c: char| c.is_ascii_digit()) {
            (word, letter)
        } else {
            (token.word.as_str(), "")
        };
        let digits = word.bytes().rev().take_while(u8::is_ascii_digit);
        let (letters, digits) = word.split_at(word.len() - digits.count());
        let (prefix, cue) = match letters.strip_suffix("cue") {
            Some("") => ("", letters),
            _ if matches!(letters, "queue" | "kiu" | "kyu" | NAME_FOR_Q) => ("", letters),
            _ => letters.split_at(letters.strip_suffix('q').map_or(0, str::len)),
        };
        // Then the positions in the word are the positions in the text.
        let is_ascii = text.get(token.start..token.end).is_some_and(str::is_ascii);
        let has_cue = sounds_like_q(cue)
            // A short name without a vowel, such as LX: "Iraq 12" is no cue.
            && prefix.len() <= 3
            && prefix.bytes().all(|b| b.is_ascii_alphabetic() && !is_vowel(b.into()))
            && !(prefix.is_empty() && digits.is_empty())
            && (!digits.is_empty() || number(&tokens, at + 1).is_some())
            && is_ascii;
        after_cue |= has_cue
            || sounds_like_q(&token.word)
            || matches!(&*token.word, "pie" | "cues" | "queues" | "kius");
        let has_letter =
            after_cue && letters.is_empty() && !letter.is_empty() && !token.suffix && is_ascii;
        if !has_cue && !has_letter {
            split.push(token.clone());
            continue;
        }
        let mut start = token.start;
        for (i, part) in [prefix, cue, digits, letter]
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
                after_pause: i == 0 && token.after_pause,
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
    // The next word on each side, and what is left of the word before it.
    let (mut p, mut t) = (0, first);
    let (mut p_rest, mut t_rest) = ("", "");
    let mut with_countdown = false;
    // Where a countdown begins, which can hang on the number: "Q5-3-2-1".
    let mut countdown_at = None;
    if text.get(first)?.after_cues && pattern.first()?.is_cue {
        // The word for a cue stands before the first number of the list.
        p = behind_cue(pattern, 0);
    }
    loop {
        match (p_rest.is_empty(), t_rest.is_empty()) {
            (true, true) => {
                let Some(wanted) = pattern.get(p) else {
                    return (!is_cut(text, first, t, countdown_at == Some(t))).then_some(Match {
                        end: t,
                        with_countdown,
                    });
                };
                let word = text.get(t)?;
                if word.is_cue && wanted.is_cue {
                    (p, t) = (behind_cue(pattern, p), behind_cue(text, t));
                    continue;
                }
                // "Cue" or "next cue is" as a keyword, without a number.
                let is_word = matches!(&*wanted.token.word, "q" | "cue" | "queue")
                    && sounds_like_q(&word.token.word);
                if word.is_cue && is_word {
                    (p, t) = (p + 1, t + 1);
                    continue;
                }
                // "Q 2 minutes" is not cue 2, and "cue 42 a la una" not cue 42A.
                if wanted.is_cue || (wanted.is_cue_letter && !word.is_cue_letter) {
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
                    // "Cue 25 minutes" as a keyword, with the unit.
                    let count = || {
                        let has_more = number.is_count && *p_next < pattern.len();
                        let (value, end) = number.longest().filter(|_| has_more)?;
                        (value == wanted).then_some((*end, false))
                    };
                    let (t_next, countdown) = number
                        .end_of(|number| number == wanted)
                        .or_else(count)
                        .or_else(glued)?;
                    with_countdown |= countdown;
                    countdown_at = number.countdown_at;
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
///
/// A cue is not cut by its letter or by the next one of a list, and nothing is cut by a countdown (`before_countdown`).
fn is_cut(words: &[Word], first: usize, end: usize, before_countdown: bool) -> bool {
    let matched = words.get(first..end).unwrap_or_default();
    let is_single = |word: &Word| word.token.single().is_some();
    let before = first.checked_sub(1).and_then(|at| words.get(at));
    let cut_before = match (before, matched) {
        (Some(before), [start, rest @ ..])
            if !start.is_cue && !start.after_cues && is_single(start) =>
        {
            let spelled = start.is_letter() && rest.first().is_some_and(is_single);
            (start.token.tight && is_single(before)) || (spelled && before.is_consonant())
        }
        _ => false,
    };
    let has_cue = matched.iter().any(|word| word.is_cue || word.after_cues);
    let after = words.get(end).filter(|after| {
        // "Cue 5-C'mon, go".
        let is_word = words
            .get(end + 1)
            .is_some_and(|next| next.token.is_behind_apostrophe());
        !before_countdown && !(has_cue && (after.is_cue_letter || after.after_cues || is_word))
    });
    let cut_after = match (matched, after) {
        // A keyword such as "42" or "mic 3" is not in "42A" and "mic 3A".
        (_, Some(after)) if after.is_glued_letter => true,
        ([rest @ .., last], Some(after))
            if !after.is_cue && is_single(last) && !last.is_glued_letter =>
        {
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
        || more_number(matched.last(), after)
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
    /// Other meanings, which count only where no keyword has one of `numbers`: 23 for "twenty three
    /// two one", which is 20 and a countdown, and 321 for "three two one".
    doubtful: Vec<(Number, usize)>,
    /// What stands before a countdown in the digits of one number: 5 for "5321". Hardly ever meant
    /// after anything but a cue.
    glued: Option<(Number, usize)>,
    /// What a keyword with these words means, which nobody writes with a countdown behind it.
    whole: (Number, usize),
    /// The position behind the longest of `numbers`.
    end: usize,
    /// Where a countdown begins, if there is one.
    countdown_at: Option<usize>,
    /// A single number that tells how many: "two minutes", "one more time".
    is_count: bool,
    /// The same, and no part of it can be a cue: "twenty five minutes" can be cue 20 and a time.
    counts: bool,
}

impl Reading {
    fn longest(&self) -> Option<&(Number, usize)> {
        Some(&self.whole)
    }

    /// The position behind the longest number that `is_wanted`, and whether it is a doubtful one.
    fn end_of(&self, is_wanted: impl Fn(&Number) -> bool) -> Option<(usize, bool)> {
        let find = |numbers: &[(Number, usize)]| {
            let mut from_longest = numbers.iter().rev();
            from_longest.find_map(|(number, end)| is_wanted(number).then_some(*end))
        };
        find(&self.numbers)
            .map(|end| (end, false))
            .or_else(|| find(&self.doubtful).map(|end| (end, true)))
    }

    /// Only the first of several numbers is sure.
    fn prefer_first(&mut self) {
        let longer = self.numbers.split_off(1.min(self.numbers.len()));
        self.doubtful.extend(longer);
        self.doubtful.sort_by_key(|(_, end)| *end);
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

    /// Whether a countdown can go on with it: "3 2", "3, 2", "3-2", "3... 2".
    fn goes_on(&self) -> bool {
        self.is_connected() || self.after_pause
    }

    /// The "mon" of "C'mon", but not the "go" of "A 'go'".
    fn is_behind_apostrophe(&self) -> bool {
        self.suffix && self.joined_by.is_some()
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
    /// Where it starts.
    start: usize,
    /// All numbers up to here as one, and `None` when they cannot be one: "forty two forty three".
    joined: Option<Number>,
    /// The position behind it.
    end: usize,
    /// Its own value. For a decimal part, which is never in a countdown, `u64::MAX`.
    value: u64,
}

impl Group {
    /// The parts that are a number of their own when the group ends before its last words, each with
    /// what is left: 20 and 3 for "twenty three", 100 and 25, and 120 and 5, for "one hundred twenty
    /// five". None for "treinta y tres" and "ciento tres", which nobody says for two numbers.
    fn splits(&self, tokens: &[Token]) -> Vec<(Part, u64)> {
        let split = |cut: usize| {
            let before = tokens.get(cut.checked_sub(1)?)?;
            if matches!(&*before.word, "and" | "y" | "ciento") {
                return None;
            }
            let (value, end) = up_to_thousands(tokens.get(..cut)?, self.start)?;
            let (rest, rest_end) = up_to_thousands(tokens, cut)?;
            let fits = end == cut && rest_end == self.end;
            (fits && value.checked_add(rest) == Some(self.value)).then_some(((value, cut), rest))
        };
        (self.start + 1..self.end).filter_map(split).collect()
    }

    /// The group without its last part, see [`splits`](Self::splits).
    fn without(&self, (_, end): Part, rest: u64) -> Option<(Number, usize)> {
        let joined = self.joined.as_ref()?;
        let whole = joined.whole.checked_sub(rest)?;
        joined.fraction.is_empty().then(|| (whole.into(), end))
    }
}

/// The number that starts at `at`, in digits or in English or Spanish words, see [`Reading`]. `None`
/// also when it cannot be read to its end.
fn number(tokens: &[Token], at: usize) -> Option<Reading> {
    let mut groups = groups(tokens, at)?;
    let all = |groups: &[Group]| -> Vec<(Number, usize)> {
        let joined = groups.iter();
        let joined = joined.filter_map(|group| Some((group.joined.clone()?, group.end)));
        joined.collect()
    };
    let everything = all(&groups);
    let last = groups.last()?;
    let mut whole = None;
    let mut doubtful = Vec::new();
    let mut countdown_at = None;
    let mut counts = false;
    let is_count = counts_something(tokens, last.end, last.value, groups.len() == 1);
    // "Cue twenty five minutes": cue 20, and five minutes.
    let rounds = |last: &Group| -> Vec<(Number, usize)> {
        let splits = last.splits(tokens).into_iter();
        splits
            .filter_map(|(part, rest)| last.without(part, rest))
            .collect()
    };
    let numbers = if is_count {
        let rounds = rounds(last);
        let last = groups.pop()?;
        // "Cue four two minutes": cue 4, and two minutes.
        if groups.is_empty() {
            whole = last.joined.clone().map(|number| (number, last.end));
            counts = rounds.is_empty();
            if counts { all(&[last]) } else { rounds }
        } else {
            doubtful = rounds;
            all(&groups)
        }
    } else if let Some(split) = countdown_split(tokens, &groups) {
        countdown_at = split.is_sure.then_some(split.end);
        whole = everything.last().cloned();
        let mut numbers = all(groups.get(..split.groups)?);
        if let Some(round) = split.round {
            if split.is_sure {
                numbers.push(round);
            } else {
                numbers.clone_from(&everything);
                // "Cue one twenty four, three, two, one" is cue 120 before it is cue 1.
                let has_more = numbers.len() > 1 && is_before_countdown(tokens, round.1);
                let place = numbers.len().saturating_sub(1);
                if has_more {
                    numbers.insert(place, round);
                } else {
                    doubtful.push(round);
                }
            }
        }
        doubtful.extend(
            everything
                .iter()
                .filter(|one| !numbers.contains(one))
                .cloned(),
        );
        numbers
    } else if last.value % 10 == 1 && last.end > last.start + 1 {
        // "Cue twenty one minute": more likely cue 20 and a minute than cue 21.
        let rounds = rounds(last);
        let one_counts = |alone| counts_something(tokens, last.end, 1, alone);
        if rounds.is_empty() || !one_counts(false) {
            everything
        } else if one_counts(true) && is_time(connected(tokens, last.end)) {
            let last = groups.pop()?;
            doubtful = all(&[last]);
            let mut numbers = all(&groups);
            numbers.extend(rounds);
            numbers
        } else {
            doubtful = rounds;
            everything
        }
    } else {
        // "Cue twenty two people are ready": cue 22, or cue 20 and two people.
        if counts_something(tokens, last.end, last.value, false) {
            doubtful = rounds(last);
        }
        everything
    };
    doubtful.sort_by_key(|(_, end)| *end);
    let longest = numbers.last()?.clone();
    let end = longest.1;
    let glued = before_countdown(tokens, at).filter(|(_, glued_end)| end == *glued_end && !counts);
    Some(Reading {
        numbers,
        doubtful,
        glued,
        whole: whole.unwrap_or(longest),
        end,
        countdown_at,
        is_count: is_count && groups.is_empty(),
        counts,
    })
}

/// Where the countdown at the end of a row of numbers begins.
struct CountdownSplit {
    /// How many groups stand before it.
    groups: usize,
    /// The number before it when it begins inside the next group: 20 for "twenty three two one".
    round: Option<(Number, usize)>,
    /// The position behind the number before it.
    end: usize,
    /// Whether `round` is more likely than the longer number.
    is_sure: bool,
}

/// The countdown to one with which the row ends, or with which it goes on behind commas: "five three
/// two one", "five three, two, one". What stands before it is what is called.
fn countdown_split(tokens: &[Token], groups: &[Group]) -> Option<CountdownSplit> {
    let last = groups.last()?;
    let behind = countdown(tokens, last.end).unwrap_or(0);
    let in_steps = groups.iter().rev().zip(behind + 1..);
    let steps = in_steps.take_while(|(group, step)| group.value == *step);
    // The first number is what is called.
    let mut steps = steps.count().min(groups.len() - 1);
    let first_step = groups.get(groups.len() - steps);
    // The "four" of "one oh four" is no step.
    if first_step.is_some_and(|step| is_before_countdown(tokens, step.start)) {
        steps -= 1;
    }
    let before = groups.len() - steps;
    let next = behind + steps as u64 + 1;
    let called = groups.get(before - 1)?;
    // The first step can hang on the number before it: "twenty three two one".
    let round = called.splits(tokens).into_iter().rev();
    let mut round = round.filter(|(_, rest)| *rest == next);
    if next >= 2
        && let Some((part, rest)) = round.next()
    {
        return Some(CountdownSplit {
            groups: before - 1,
            round: called.without(part, rest),
            end: part.1,
            // Two steps are too few to take a number apart. And a countdown starts at three or at five, so
            // "twenty four, three, two, one" is 24.
            is_sure: next >= 3 && !is_before_countdown(tokens, part.1),
        });
    }
    // In one word, "veintitrés dos uno" and "23 2 1", the longer number is more likely.
    let one_word = called.end == called.start + 1 && (3..10).contains(&next);
    if one_word && called.value > 20 && called.value % 10 == next {
        return Some(CountdownSplit {
            groups: before,
            round: called.without((0, called.end), next),
            end: called.end,
            is_sure: false,
        });
    }
    let is_countdown = if behind == 0 { steps >= 2 } else { next > 3 };
    is_countdown.then_some(CountdownSplit {
        groups: before,
        round: None,
        end: called.end,
        is_sure: true,
    })
}

/// Whether the word at `at` is the "four" or the "six" of an English "twenty four", "one hundred six" and
/// "one oh four". "Treinta cuatro", without its "y", is two numbers.
fn is_before_countdown(tokens: &[Token], at: usize) -> bool {
    let word = |at: usize| tokens.get(at).map_or("", |token| token.word.as_str());
    let round = word(at.saturating_sub(1));
    matches!(word(at), "four" | "six")
        && (round.ends_with("ty") || matches!(round, "hundred" | "thousand" | "oh" | "o"))
}

/// The first number of a countdown to one that starts at `at`, with or without commas: 3 for "three,
/// two, one".
fn countdown(tokens: &[Token], at: usize) -> Option<u64> {
    let (first, mut end) = up_to_thousands(tokens, at)?;
    if first == 0 || first > MAX_GROUPS as u64 || !tokens.get(at)?.goes_on() {
        return None;
    }
    for step in (1..first).rev() {
        let (value, next) = up_to_thousands(tokens, end)?;
        if value != step || !tokens.get(end)?.goes_on() {
            return None;
        }
        end = next;
    }
    Some(first)
}

/// 5 for "5321", "5,321" and 42 for "42321", with the position behind it. Shorter ones, such as "421",
/// are more likely one number.
fn before_countdown(tokens: &[Token], at: usize) -> Option<(Number, usize)> {
    let token = tokens.get(at).filter(|token| token.is_digits())?;
    let (value, end) = up_to_thousands(tokens, at)?;
    let digits = if end == at + 1 {
        token.word.clone()
    } else {
        value.to_string()
    };
    if digits.len() < 4 {
        return None;
    }
    let steps = digits.bytes().rev().zip(b'1'..=b'9');
    let steps = steps.take_while(|(digit, step)| digit == step).count();
    // The first digit is what is called.
    let countdown = steps.min(digits.len() - 1);
    let (before, _) = digits.split_at_checked(digits.len() - countdown)?;
    let number: u64 = before.parse().ok().filter(|_| countdown >= 3)?;
    Some((number.into(), end))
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
        start: at,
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
        groups.push(Group {
            start: end,
            joined: whole.map(Number::from),
            end: next,
            value,
        });
        end = next;
    }
    // "Q5,3,2,1".
    if tokens
        .get(end)
        .is_some_and(|token| token.tight || token.after_pause)
        && fraction(tokens, end).is_none()
        && countdown(tokens, end).is_some_and(|steps| steps > 2)
    {
        return Some(groups);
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
            // Never split.
            start: end,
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
        Some(next) if COUNTED_TIMES.contains(&next) => true,
        // "Cue two bars." is a count, "cue 42 bars before the end" a call.
        Some(next) if COUNTED.contains(&next) => !alone || ends(1),
        // "Cue one second verse" is a cue, and so is "cue three one second verse".
        Some("second" | "segundo") => value == 1 && ends(1),
        Some(next) if COUNTED_ONCE.contains(&next) => value == 1 && (!alone || ends(1)),
        // "One more time", "two more", but "cue 42 more light".
        Some("more" | "mas") => match word(1) {
            Some("people" | "personas") => false,
            Some("second" | "segundo") => value == 1,
            Some(next) if COUNTED.contains(&next) => !alone || ends(2),
            Some(next) => COUNTED_TIMES.contains(&next) || COUNTED_ONCE.contains(&next),
            None => few && ends(1),
        },
        // "Two of them", "1 of 3", but "cue 42 of the second act" and "cue 5 of 12 is ready".
        Some("of" | "de") => match word(1) {
            Some(next) if PRONOUNS.contains(&next) => true,
            Some(_) => {
                let number = up_to_thousands(tokens, end + 1).filter(|_| few);
                number.is_some_and(|(_, behind)| !alone || ends(behind - end))
            }
            None => false,
        },
        _ => false,
    }
}

/// A single unit of time.
fn is_time(word: Option<&str>) -> bool {
    matches!(
        word,
        Some("second" | "minute" | "hour" | "segundo" | "minuto" | "hora")
    )
}

/// What a number always counts.
const COUNTED_TIMES: &[&str] = &[
    "seconds", "minutes", "hours", "times", "segundos", "minutos", "horas", "veces",
];

/// What a number counts at the end of a clause. Behind the number of a cue the next sentence can begin
/// with it: "cue 12, people are clear" comes without the comma too.
const COUNTED: &[&str] = &[
    "bars", "beats", "measures", "people", "compases", "tiempos", "personas",
];

/// The same after "one", besides "second" and "segundo".
const COUNTED_ONCE: &[&str] = &[
    "minute", "hour", "time", "bar", "beat", "measure", "person", "minuto", "hora", "vez",
    "compas", "tiempo", "persona",
];

const PRONOUNS: &[&str] = &[
    "them", "those", "us", "you", "ellos", "ellas", "nosotros", "nosotras", "ustedes",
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
    let word = |ahead: usize| connected(tokens, at + ahead);
    // "Diez y seis", as some write 16.
    if first == 10
        && word(1) == Some("y")
        && let Some(unit @ 6..=9) = word(2).and_then(value)
    {
        return Some((u64::from(first + unit), at + 3));
    }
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
