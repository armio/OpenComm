//! Model files and downloads.

use opencomm_core::{
    api::ModelInfo,
    events::{EventSink, ModelEvent},
    traits::{ModelCatalog, ModelError},
};
use std::path::PathBuf;

/// Files in the models folder. A download goes to `<file>.part`, is continued with a Range request,
/// and gets its final name only after the hash matched, so a file with its final name and size is
/// complete. This also lets a user copy a file into the folder at a venue without internet.
pub struct ModelStore {
    _dir: PathBuf,
    _events: EventSink<ModelEvent>,
}

impl ModelStore {
    /// `dir` is `AppPaths::models`.
    pub fn new(dir: PathBuf, events: EventSink<ModelEvent>) -> Self {
        Self {
            _dir: dir,
            _events: events,
        }
    }
}

impl ModelCatalog for ModelStore {
    fn list(&self) -> Vec<ModelInfo> {
        unimplemented!("opencomm-stt, phase 2")
    }
    fn start_download(&self, _id: &str) -> Result<(), ModelError> {
        unimplemented!("opencomm-stt, phase 2")
    }
    fn cancel_download(&self, _id: &str) -> Result<(), ModelError> {
        unimplemented!("opencomm-stt, phase 2")
    }
    fn ready_path(&self, _id: &str) -> Result<Option<PathBuf>, ModelError> {
        unimplemented!("opencomm-stt, phase 2")
    }
}
