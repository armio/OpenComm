//! Text utilities: normalization, alert keywords, language guess. Pure functions.

use crate::{
    config::Keyword,
    model::{KeywordHit, Language},
};

/// Lower case, without accents, with every run of other characters than letters and digits as one
/// space, trimmed. `"¡Súbele, F.O.H.!"` gives `"subele f o h"`. The letter ñ becomes n.
pub fn normalize(text: &str) -> String {
    let _ = text;
    unimplemented!("opencomm-core, phase 2")
}

/// The configured keywords, prepared once for each configuration.
pub struct KeywordMatcher {
    /// Normalized words of each keyword and alias, with the keyword as configured.
    patterns: Vec<(Vec<String>, String)>,
}

impl KeywordMatcher {
    /// Entries without a letter or digit are ignored.
    pub fn new(keywords: &[Keyword]) -> Self {
        let _ = keywords;
        unimplemented!("opencomm-core, phase 2")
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
        let _ = text;
        unimplemented!("opencomm-core, phase 2")
    }
}

/// Guesses the language from common words, accents and `¿ ¡ ñ`. `Mixed` when both languages have
/// clear evidence. `Unknown` when there is none, for example for "Copy" or "FOH": show no label
/// then, because a wrong one is worse.
pub fn guess_language(text: &str) -> Language {
    let _ = text;
    unimplemented!("opencomm-core, phase 2")
}
