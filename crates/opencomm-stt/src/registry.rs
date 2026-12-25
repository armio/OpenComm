//! The models OpenComm can use, as plain data. To add one, add an entry. To change the default,
//! change `DEFAULT_MODEL_ID` in `opencomm-core`.

use crate::filter::FilterConfig;
use opencomm_core::{model::Language, traits::SpeechMargins};

/// Text filter thresholds that fit a model family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterProfile {
    Parakeet,
    Cohere,
}

impl FilterProfile {
    pub fn config(self) -> FilterConfig {
        match self {
            Self::Parakeet => FilterConfig::parakeet(),
            Self::Cohere => FilterConfig::cohere(),
        }
    }
}

pub(crate) const HUB: &str = "https://huggingface.co";

/// Of the voice detection: 300 ms before the speech and 200 ms after it.
const DEFAULT_MARGINS: SpeechMargins = SpeechMargins {
    pre_roll_ms: None,
    post_roll_ms: None,
};

/// The Cohere models hear the first and last word better with more room around them. Measured with
/// `scripts/e2e.py`.
const WIDE_MARGINS: SpeechMargins = SpeechMargins {
    pre_roll_ms: Some(700),
    post_roll_ms: Some(500),
};

const BILINGUAL: &[Language] = &[Language::Es, Language::En, Language::Mixed];

/// A model file on Hugging Face. The commit is pinned, so the file behind the URL cannot change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistryEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub file: &'static str,
    pub size_bytes: u64,
    pub sha256: &'static str,
    pub memory_mb: u32,
    pub license: &'static str,
    /// Shown in the app. Required by CC-BY.
    pub attribution: &'static str,
    pub notes: &'static str,
    /// Languages that OpenComm supports with this model. `Mixed` means switches inside a sentence.
    pub languages: &'static [Language],
    pub filter: FilterProfile,
    /// Real audio that the model wants around the speech.
    pub margins: SpeechMargins,
    pub uses_vocabulary: bool,
}

impl RegistryEntry {
    pub fn url(&self) -> String {
        self.url_at(HUB)
    }

    pub(crate) fn url_at(&self, hub: &str) -> String {
        format!(
            "{hub}/{}/resolve/{}/{}",
            self.repo, self.revision, self.file
        )
    }
}

/// The model for a computer with at least [`RECOMMENDED_MIN_MEMORY`], and the one for less.
const RECOMMENDED: &str = "cohere-transcribe-2";
const RECOMMENDED_LOW_MEMORY: &str = "cohere-nano";
/// 12 GB in decimal bytes, because Linux reports a little less than what is installed.
const RECOMMENDED_MIN_MEMORY: u64 = 12_000_000_000;

/// In the order to show them.
pub const REGISTRY: &[RegistryEntry] = &[
    RegistryEntry {
        id: "cohere-transcribe-2",
        name: "Cohere Transcribe 2.0",
        repo: "handy-computer/cohere-transcribe-2.0-gguf",
        revision: "c5ee570b152bafdede71a08da15a10526d889209",
        file: "cohere-transcribe-2.0-Q4_K_M.gguf",
        size_bytes: 1_404_711_296,
        sha256: "27ce7f9d9a69bf00353e8d69a17a4a79f070fad993a3e836ab76514589da8890",
        memory_mb: 1_600,
        license: "Apache-2.0",
        attribution: "",
        notes: "The most accurate in noise: about 13 of 100 words wrong next to loud music or a crowd. Best with short commands. Ignores the vocabulary list.",
        languages: BILINGUAL,
        filter: FilterProfile::Cohere,
        margins: WIDE_MARGINS,
        uses_vocabulary: false,
    },
    RegistryEntry {
        id: "parakeet-ultra",
        name: "Parakeet Ultra",
        repo: "handy-computer/parakeet-ultra-gguf",
        revision: "a1539be1b849ea7463b88343e5277b373d0c4ea9",
        file: "parakeet-ultra-Q8_0.gguf",
        size_bytes: 740_363_168,
        sha256: "007a59761e9258779f189df396b50d12b83bb5b79e66df4b955c230d2f2a0a59",
        memory_mb: 1_229,
        license: "CC-BY-4.0",
        attribution: "Parakeet Ultra by Moondream, based on Parakeet TDT 0.6B v3 by NVIDIA, converted to GGUF by handy-computer. Source: https://huggingface.co/moondream/parakeet-ultra. Licence: CC-BY-4.0, https://creativecommons.org/licenses/by/4.0/",
        notes: "The fast choice for many busy channels: about 20 of 100 words wrong in the same noise. The only one that uses the vocabulary list, and it knows when it is unsure.",
        languages: BILINGUAL,
        filter: FilterProfile::Parakeet,
        margins: DEFAULT_MARGINS,
        uses_vocabulary: true,
    },
    RegistryEntry {
        id: "cohere-nano",
        name: "Cohere Transcribe 2.0 Nano",
        repo: "handy-computer/cohere-transcribe-2.0-nano-gguf",
        revision: "e964315c3683c5c767418452ccce0819f455ac11",
        file: "cohere-transcribe-2.0-nano-Q8_0.gguf",
        size_bytes: 527_797_280,
        sha256: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
        memory_mb: 807,
        license: "Apache-2.0",
        attribution: "",
        notes: "For computers with less than 12 GB of memory: about 19 of 100 words wrong in the same noise. Weaker when a sentence mixes Spanish and English. Ignores the vocabulary list.",
        languages: BILINGUAL,
        filter: FilterProfile::Cohere,
        margins: WIDE_MARGINS,
        uses_vocabulary: false,
    },
];

pub fn find(id: &str) -> Option<&'static RegistryEntry> {
    REGISTRY.iter().find(|entry| entry.id == id)
}

/// Id of the best model for a computer with this much memory in bytes.
pub fn recommended(total_memory: Option<u64>) -> &'static str {
    match total_memory {
        Some(bytes) if bytes < RECOMMENDED_MIN_MEMORY => RECOMMENDED_LOW_MEMORY,
        _ => RECOMMENDED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn the_default_model_exists() {
        assert!(find(opencomm_core::DEFAULT_MODEL_ID).is_some());
    }

    #[test]
    fn entries_are_unique_pinned_and_credited() {
        let mut seen = HashSet::new();
        for entry in REGISTRY {
            assert!(seen.insert(entry.id) && seen.insert(entry.file));
            assert_eq!(entry.revision.len(), 40, "{}", entry.id);
            assert_eq!(entry.sha256.len(), 64, "{}", entry.id);
            for hex in [entry.revision, entry.sha256] {
                assert!(
                    hex.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                );
            }
            assert!(entry.file.ends_with(".gguf") && !entry.file.contains(['/', '\\']));
            assert!(entry.size_bytes > 0 && entry.memory_mb > 0);
            assert!(!entry.name.is_empty() && !entry.license.is_empty());
            for language in BILINGUAL {
                assert!(entry.languages.contains(language), "{}", entry.id);
            }
            if entry.license.starts_with("CC-BY") {
                // The licence asks for a link to the material and to its text.
                assert!(entry.attribution.contains("https://huggingface.co/"));
                assert!(
                    entry
                        .attribution
                        .contains("https://creativecommons.org/licenses/")
                );
            }
        }
    }

    #[test]
    fn the_recommendation_depends_on_the_memory() {
        const GIB: u64 = 1 << 30;
        assert_eq!(recommended(Some(8 * GIB)), "cohere-nano");
        assert_eq!(recommended(Some(12 * GIB)), "cohere-transcribe-2");
        // A computer with 12 GB under Linux.
        assert_eq!(recommended(Some(12 * GIB - GIB / 2)), "cohere-transcribe-2");
        assert_eq!(recommended(Some(16 * GIB)), "cohere-transcribe-2");
        assert_eq!(recommended(None), "cohere-transcribe-2");
        for id in [RECOMMENDED, RECOMMENDED_LOW_MEMORY] {
            assert!(find(id).is_some());
        }
    }

    #[test]
    fn urls_are_pinned() {
        assert_eq!(
            find("cohere-nano").unwrap().url(),
            "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf"
        );
        assert!(find("../etc/passwd").is_none());
    }
}
