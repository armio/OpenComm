//! The models OpenComm can use, as plain data. To add one, add an entry. To change the default,
//! change `DEFAULT_MODEL_ID` in `opencomm-core`.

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
}

impl RegistryEntry {
    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.revision, self.file
        )
    }
}

pub const REGISTRY: &[RegistryEntry] = &[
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
        attribution: "Parakeet Ultra by Moondream, converted to GGUF by handy-computer, CC-BY-4.0",
        notes: "Most accurate on Spanish, English and mixed speech in noise. Uses the vocabulary list.",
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
        notes: "For computers with little memory. Slightly less accurate on mixed speech.",
    },
];

pub fn find(id: &str) -> Option<&'static RegistryEntry> {
    REGISTRY.iter().find(|entry| entry.id == id)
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
            assert!(!entry.license.starts_with("CC-BY") || !entry.attribution.is_empty());
        }
    }
}
