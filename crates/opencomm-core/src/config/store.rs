//! `config.toml` on disk.

use super::{Config, ConfigEffect, ConfigIssue};
use crate::{
    api::{ApiError, ErrorCode, SetInput, UpdateConfig},
    paths::AppPaths,
};
use std::{path::Path, sync::Arc};

/// Owns the configuration. The controller thread has the only one in the app; the command line and
/// the MCP bridge open their own while the app is closed.
///
/// Rules:
/// - Writing is atomic: a temporary file in the same folder, fsync, rename, mode 0600. A symbolic
///   link stays a link.
/// - An edit keeps the comments and the format of everything it does not change.
/// - An edit starts from the file on disk, not from memory, so a change by hand that the watcher
///   has not seen yet is kept.
/// - After each successful load or write, the text is copied to `config.last-good.toml`.
pub struct ConfigStore {
    paths: AppPaths,
    active: Arc<Config>,
    /// Problems of the file on disk. Empty when `active` comes from it.
    issues: Vec<ConfigIssue>,
}

/// A validated change, saved or not.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigChange {
    pub old: Arc<Config>,
    pub new: Arc<Config>,
    /// Paths of the values that differ, for example "alerts.sound.volume" or "channels[0].name".
    /// "channels" alone when channels were added, removed or reordered.
    pub changed: Vec<String>,
    /// What the change does to a running show. Naming, colors, alerts, vocabulary, speech detection
    /// and the choice of channels have no effect of this kind.
    pub effects: Vec<ConfigEffect>,
    pub warnings: Vec<String>,
    /// Revision of `new`.
    pub revision: u64,
    /// false for a dry run, and when nothing changed.
    pub applied: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReloadOutcome {
    /// The file gives the active configuration. Also the result after the store's own writes.
    Unchanged,
    /// The file was invalid before and is valid again, with the content that is already active.
    IssuesCleared,
    Changed(ConfigChange),
    /// The file is invalid; the active configuration stays.
    Invalid(Vec<ConfigIssue>),
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigStoreError {
    /// `code` is `config_file_invalid` or `invalid_config`.
    #[error("the configuration is invalid")]
    Invalid {
        code: ErrorCode,
        issues: Vec<ConfigIssue>,
    },
    #[error("the configuration changed in the meantime; its revision is now {current}")]
    Conflict { current: u64 },
    #[error("{action} {path}: {source}")]
    Io {
        action: &'static str,
        path: String,
        source: std::io::Error,
    },
}

impl From<ConfigStoreError> for ApiError {
    fn from(error: ConfigStoreError) -> Self {
        let message = error.to_string();
        match error {
            ConfigStoreError::Invalid { code, issues } => {
                let hint = if code == ErrorCode::ConfigFileInvalid {
                    "fix the listed lines in config.toml, or repeat the call with replace_invalid_file"
                } else {
                    "fix the listed values; nothing was changed"
                };
                Self::new(code, message).issues(issues).hint(hint)
            }
            ConfigStoreError::Conflict { .. } => {
                Self::new(ErrorCode::Conflict, message).hint("call get_config and try again")
            }
            ConfigStoreError::Io { .. } => Self::new(ErrorCode::Io, message),
        }
    }
}

impl ConfigStore {
    /// Never fails: a broken file must not stop a show. A missing file is created with the defaults.
    /// An invalid one is left as it is, reported by [`issues`](Self::issues), and replaced in memory
    /// by the last good copy, or by the defaults without one. Also writes `config.schema.json`.
    /// Write errors are logged.
    pub fn open(paths: &AppPaths) -> Self {
        let _ = paths;
        unimplemented!("opencomm-core, phase 2")
    }

    pub fn active(&self) -> &Arc<Config> {
        &self.active
    }

    pub fn issues(&self) -> &[ConfigIssue] {
        &self.issues
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    /// Reads the file again after a hint from the watcher. A file that is missing or empty for a
    /// moment, as some editors cause, is `Invalid`, not a reset to the defaults.
    pub fn reload(&mut self) -> ReloadOutcome {
        unimplemented!("opencomm-core, phase 2")
    }

    /// Applies a merge patch as described in [`UpdateConfig`], all or nothing.
    pub fn update(&mut self, update: &UpdateConfig) -> Result<ConfigChange, ConfigStoreError> {
        let _ = update;
        unimplemented!("opencomm-core, phase 2")
    }

    /// Turns the request into a patch of `input.device` and `channels` and applies it. A new channel
    /// without a name is `invalid_config` at `channels[i].name`. The channels stay sorted by index.
    pub fn set_input(&mut self, input: &SetInput) -> Result<ConfigChange, ConfigStoreError> {
        let _ = input;
        unimplemented!("opencomm-core, phase 2")
    }
}

/// Writes `bytes` with the atomic rules of [`ConfigStore`]. Also for the token file.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let _ = (path, bytes);
    unimplemented!("opencomm-core, phase 2")
}
