//! `config.toml` on disk.

use super::{
    ChannelConfig, Config, ConfigEffect, ConfigIssue, InputConfig, check, document, from_value,
    is_same_name, json_schema, merge_patch, read_toml, render_toml, warnings,
};
use crate::{
    api::{ApiError, DeviceList, ErrorCode, SetInput, UpdateConfig},
    paths::AppPaths,
};
use chrono::{TimeDelta, Utc};
use serde_json::{Map, Value, json};
use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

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
/// - Every change that is asked for first copies the file as it was, valid or not, to
///   `config.toml.bak-<UTC time>`. An edit by hand first copies the last valid text there, before
///   `config.last-good.toml` is overwritten, also when it was made while the app was closed.
/// - The copies are in two groups, told apart by their names and cleaned up separately. Those made
///   before a change of the channels, the keywords, the vocabulary or the input device, and those of a
///   broken file: the last [`BACKUPS`] stay. All others end in `-minor`: the last [`MINOR_BACKUPS`]
///   stay. A file whose name does not have exactly this form is never deleted.
/// - Two things make no copy: what the store writes by itself (the default file, the name of the
///   device), and a repeated change of the same single values, for example a slider that moves. For
///   those, the copy from before the first change stays.
/// - A limit of a newer version makes no file invalid. What is above it is not used, see
///   [`unused`](Self::unused), and stays in the file until the next change that is asked for. That one
///   always makes a copy in the first group, and its warnings name what it takes out, for a dry run too.
/// - When neither the file nor the last good copy can be read, the running settings are not the user's.
///   They are never written over the file, see [`only_defaults`](Self::only_defaults).
/// - Muting works also while the file is invalid or cannot be written, see
///   [`set_muted`](Self::set_muted).
/// - `input.device_name` belongs to `input.device`. When a change or an edit by hand sets another
///   device and leaves the old name, the name is removed, from the file too. Otherwise the old
///   device could be opened in place of the new one.
/// - `input.device_name_shared` is true once two inputs with that name were seen together, see
///   [`saw_inputs`](Self::saw_inputs). Then the app opens the saved id only, and saves no other id by
///   itself. This is knowledge about the name, so it stays when the same device is chosen again, or
///   another one with this name, by a request or by hand. It goes when the new device has another name
///   and when no device is set, but not with a request for `input.device_name_shared = false`. Until
///   the new device was seen under its name, the store still knows the mark, and saves it again when
///   that is the marked name, see [`wants_inputs`](Self::wants_inputs).
/// - While the mark is set and the device stays, only the device itself gives it another name.
/// - When the mark cannot be saved, it is in [`active`](Self::active) all the same, and the next valid
///   load or successful write puts it into the file. The store also tries by itself whenever inputs are
///   seen, see [`save_mark`](Self::save_mark).
pub struct ConfigStore {
    paths: AppPaths,
    active: Arc<Config>,
    /// Problems of the file on disk. Empty when `active` comes from it.
    issues: Vec<ConfigIssue>,
    /// What the file on disk has above the limits.
    unused: Vec<ConfigIssue>,
    /// `active` is only the built-in defaults, because neither the file nor its last good copy could be
    /// read.
    defaults: bool,
    /// No file was there when it was read last.
    missing: bool,
    /// The newest copy that this store made, and the values that changed after it.
    last_backup: Option<(Vec<String>, PathBuf)>,
    /// `active.alerts.muted` is not in the file yet. Holds the value of the last valid file.
    muted_on_disk: Option<bool>,
    /// The name of two inputs, while nobody knows whether the device chosen after them has it too.
    shared_name: Option<String>,
    /// `active.input.device_name_shared` is true and could not be written to `config.toml`.
    mark_unsaved: bool,
}

const MARK_STAYS: &str = "input.device_name_shared stays true, because two inputs had this name. It goes when you choose an input with another name, or none";

/// Copies from before a change of what takes long to type again.
const BACKUPS: usize = 10;
/// Copies from before any other change.
const MINOR_BACKUPS: usize = 5;
const MINOR: &str = "-minor";

/// Settings with many entries.
const LISTS: [&str; 3] = ["channels", "alerts.keywords", "transcription.vocabulary"];

/// A validated change, saved or not.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigChange {
    pub old: Arc<Config>,
    pub new: Arc<Config>,
    /// Paths of the values that differ, for example "alerts.sound.volume" or "channels[0].name".
    /// "channels" alone when channels were added, removed or reordered. Sorted.
    pub changed: Vec<String>,
    /// What the change does to a running show. Naming, colors, alerts, vocabulary, speech detection
    /// and the choice of channels have no effect of this kind.
    pub effects: Vec<ConfigEffect>,
    pub warnings: Vec<String>,
    /// Revision of `new`.
    pub revision: u64,
    /// false for a dry run, and when nothing changed.
    pub applied: bool,
    /// The copy of the file before this change, or before the first of several changes of the same
    /// single values. For an edit by hand, the last valid text before it. Unset when nothing was
    /// written, for a new file and when an edit by hand could not be backed up.
    pub backup: Option<PathBuf>,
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
    /// The file is invalid and only the built-in defaults could replace it, see
    /// [`ConfigStore::only_defaults`]. The code is `config_file_invalid` too.
    #[error("config.toml is invalid, and there is no valid copy of it")]
    OnlyDefaults { issues: Vec<ConfigIssue> },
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
                    "ask the user: correct the listed lines in config.toml, or restore the settings in use \
                     with the button in the window or with \"opencomm config restore\""
                } else {
                    "fix the listed values; nothing was changed"
                };
                Self::new(code, message).issues(issues).hint(hint)
            }
            ConfigStoreError::OnlyDefaults { issues } => Self::new(ErrorCode::ConfigFileInvalid, message)
                .issues(issues)
                .hint("correct the listed lines in config.toml by hand, or delete the file to start with the defaults"),
            ConfigStoreError::Conflict { .. } => {
                Self::new(ErrorCode::Conflict, message).hint("call get_config and try again")
            }
            ConfigStoreError::Io { .. } => Self::new(ErrorCode::Io, message),
        }
    }
}

/// What `config.toml` holds right now.
enum Disk {
    Missing,
    Invalid {
        /// `None` when the file cannot be read.
        bytes: Option<Vec<u8>>,
        issues: Vec<ConfigIssue>,
    },
    Valid {
        text: String,
        config: Box<Config>,
        /// See [`read_toml`].
        unused: Vec<ConfigIssue>,
    },
}

fn read_disk(path: &Path) -> Disk {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Disk::Missing,
        Err(error) => {
            return Disk::Invalid {
                bytes: None,
                issues: vec![ConfigIssue::new(
                    ".",
                    format!("cannot read the file: {error}"),
                )],
            };
        }
    };
    let result = match std::str::from_utf8(&bytes) {
        Ok(text) if text.trim().is_empty() => Err(vec![ConfigIssue::new(
            ".",
            "the file is empty; delete it and restart to get the defaults",
        )]),
        Ok(text) => read_toml(text).map(|(config, unused)| (text.to_owned(), config, unused)),
        Err(error) => {
            let before = &bytes[..error.valid_up_to()];
            let line = before.iter().filter(|byte| **byte == b'\n').count() + 1;
            let mut issue = ConfigIssue::new(".", "the file is not UTF-8 text");
            issue.line = u32::try_from(line).ok();
            Err(vec![issue])
        }
    };
    match result {
        Ok((text, config, unused)) => Disk::Valid {
            text,
            config: Box::new(config),
            unused,
        },
        Err(issues) => Disk::Invalid {
            bytes: Some(bytes),
            issues,
        },
    }
}

impl ConfigStore {
    /// Never fails: a broken file must not stop a show. A missing file is created with the defaults.
    /// An invalid or empty one is left as it is, reported by [`issues`](Self::issues), and replaced
    /// in memory by the last good copy, or by the defaults without one. Also writes
    /// `config.schema.json`. Write errors are logged.
    ///
    /// Look at [`unused`](Self::unused) and [`only_defaults`](Self::only_defaults) too.
    pub fn open(paths: &AppPaths) -> Self {
        if let Err(error) = fs::create_dir_all(&paths.config_dir) {
            tracing::error!(%error, folder = %paths.config_dir.display(), "cannot create the config folder");
        }
        write_if_changed(
            &paths.config_schema_file(),
            &format!("{:#}\n", json_schema()),
        );
        let mut defaults = false;
        let mut left_out = Vec::new();
        let (mut shared_name, mut mark_unsaved) = (None, false);
        let (active, issues) = match read_disk(&paths.config_file()) {
            Disk::Valid {
                text,
                config,
                unused,
            } => {
                left_out = unused;
                let mut config = *config;
                let mut text = text;
                // Somebody may have edited the file while the app was closed.
                if let Disk::Valid { config: before, .. } =
                    read_disk(&paths.last_good_config_file())
                {
                    (shared_name, mark_unsaved) =
                        follow_edit(paths, &before, None, &mut config, &mut text);
                    keep_last_good(paths, &config);
                }
                write_if_changed(&paths.last_good_config_file(), &text);
                (config, Vec::new())
            }
            Disk::Missing => {
                let config = Config::default();
                let text = render_toml(&config);
                write_if_changed(&paths.config_file(), &text);
                write_if_changed(&paths.last_good_config_file(), &text);
                (config, Vec::new())
            }
            Disk::Invalid { issues, .. } => {
                let config = match read_disk(&paths.last_good_config_file()) {
                    Disk::Valid { config, .. } => *config,
                    _ => {
                        defaults = true;
                        Config::default()
                    }
                };
                (config, issues)
            }
        };
        Self {
            paths: paths.clone(),
            active: Arc::new(active),
            issues,
            unused: left_out,
            defaults,
            missing: false,
            last_backup: None,
            muted_on_disk: None,
            shared_name,
            mark_unsaved,
        }
    }

    pub fn active(&self) -> &Arc<Config> {
        &self.active
    }

    pub fn issues(&self) -> &[ConfigIssue] {
        &self.issues
    }

    /// What the valid file on disk has above a limit of this version, for example the 21st alias of a
    /// keyword. It is not used, and gone after the next change. The messages name it.
    pub fn unused(&self) -> &[ConfigIssue] {
        &self.unused
    }

    /// The file is invalid and there was no valid copy of it, so the running settings are only the
    /// built-in defaults. [`restore_file`](Self::restore_file) and `replace_invalid_file` are refused
    /// then with [`ConfigStoreError::OnlyDefaults`], so offer them nowhere: name the lines in
    /// [`issues`](Self::issues), and say that the user can correct them by hand or delete the file.
    /// Ends when the file is valid or gone.
    pub fn only_defaults(&self) -> bool {
        self.defaults && !self.missing && !self.issues.is_empty()
    }

    /// Two inputs had one name, and the device chosen after them was not seen yet, so its real name can
    /// still be that one. The next list for [`saw_inputs`](Self::saw_inputs) tells.
    pub fn wants_inputs(&self) -> bool {
        self.shared_name.is_some() && !self.active.input.device_name_shared
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    /// Reads the file again after a hint from the watcher. A file that is missing or empty for a
    /// moment, as some editors cause, is `Invalid`, not a reset to the defaults.
    pub fn reload(&mut self) -> ReloadOutcome {
        let disk = read_disk(&self.paths.config_file());
        self.missing = matches!(disk, Disk::Missing);
        let (mut text, mut config) = match disk {
            Disk::Valid {
                text,
                config,
                unused,
            } => {
                self.unused = unused;
                self.defaults = false;
                (text, *config)
            }
            Disk::Invalid { issues, .. } => {
                self.unused.clear();
                self.issues = issues;
                return ReloadOutcome::Invalid(self.issues.clone());
            }
            Disk::Missing => {
                self.unused.clear();
                self.issues = vec![ConfigIssue::new(
                    ".",
                    "the file is missing; the last configuration stays active",
                )];
                return ReloadOutcome::Invalid(self.issues.clone());
            }
        };
        let known = self.shared_name.take();
        (self.shared_name, self.mark_unsaved) =
            follow_edit(&self.paths, &self.active, known, &mut config, &mut text);
        self.save_muted(&mut config, &mut text);
        let backup = keep_last_good(&self.paths, &config);
        write_if_changed(&self.paths.last_good_config_file(), &text);
        let had_issues = !std::mem::take(&mut self.issues).is_empty();
        if config != *self.active {
            let mut change = self.change_to(config);
            change.applied = true;
            change.backup = backup;
            self.active = change.new.clone();
            // The next copy holds this edit.
            self.last_backup = None;
            ReloadOutcome::Changed(change)
        } else if had_issues {
            ReloadOutcome::IssuesCleared
        } else {
            ReloadOutcome::Unchanged
        }
    }

    /// Applies a merge patch as described in [`UpdateConfig`], all or nothing.
    ///
    /// `if_revision` is compared with the file on disk, which is the active configuration unless
    /// somebody has just edited it. A deleted file is written again.
    pub fn update(&mut self, update: &UpdateConfig) -> Result<ConfigChange, ConfigStoreError> {
        let base = self.base(update.replace_invalid_file)?;
        if let Some(expected) = update.if_revision {
            let current = base.config.revision();
            if current != expected {
                return Err(ConfigStoreError::Conflict { current });
            }
        }
        self.patch(base, update.patch.clone(), update.dry_run)
    }

    /// Sets `alerts.muted`, also when that cannot be saved because the file is invalid or the disk is
    /// full: a show must not wait for either. Then the change applies in memory only and has a warning
    /// that says so. The next valid save writes it, by the app or by hand, unless the edit by hand
    /// changes the value itself. It is lost when the app closes before that.
    pub fn set_muted(&mut self, muted: bool) -> Result<ConfigChange, ConfigStoreError> {
        let update = UpdateConfig {
            patch: Map::from_iter([("alerts".into(), json!({ "muted": muted }))]),
            ..UpdateConfig::default()
        };
        let error = match self.update(&update) {
            Err(
                error @ (ConfigStoreError::Io { .. }
                | ConfigStoreError::OnlyDefaults { .. }
                | ConfigStoreError::Invalid {
                    code: ErrorCode::ConfigFileInvalid,
                    ..
                }),
            ) => error,
            other => return other,
        };
        tracing::warn!("alerts.muted is changed in memory only: {error}");
        let on_disk = self.muted_on_disk.unwrap_or(self.active.alerts.muted);
        let mut config = Config::clone(&self.active);
        config.alerts.muted = muted;
        let mut change = self.change_to(config);
        change.applied = !change.changed.is_empty();
        change.warnings.push(format!(
            "alerts.muted is not saved yet: {error}. It applies now, and the next valid save of config.toml writes it"
        ));
        self.muted_on_disk = (on_disk != muted).then_some(on_disk);
        self.active = change.new.clone();
        Ok(change)
    }

    /// Writes the active configuration when the file is invalid or missing, and keeps the broken file
    /// as a backup, which the change names. The comments of the last valid file come back too. When
    /// the file is valid, because somebody repaired it in the meantime, it is used as it is. Refused
    /// while there is nothing to restore, see [`only_defaults`](Self::only_defaults).
    pub fn restore_file(&mut self) -> Result<ConfigChange, ConfigStoreError> {
        self.update(&UpdateConfig {
            replace_invalid_file: true,
            ..UpdateConfig::default()
        })
    }

    /// Puts an `alerts.muted` that is only in memory into a valid file that was read. A value that was
    /// changed in the file itself wins.
    fn save_muted(&mut self, config: &mut Config, text: &mut String) {
        let Some(before) = self.muted_on_disk else {
            return;
        };
        let muted = self.active.alerts.muted;
        if config.alerts.muted == before {
            config.alerts.muted = muted;
            *text = with_muted(text, config);
            if let Err(error) = atomic_write(&self.paths.config_file(), text.as_bytes()) {
                tracing::error!(%error, "cannot save alerts.muted yet");
                return;
            }
        }
        self.muted_on_disk = None;
    }

    /// The text of the active configuration, with the comments of the last valid file when possible.
    fn active_text(&self) -> String {
        if let Disk::Valid {
            text, mut config, ..
        } = read_disk(&self.paths.last_good_config_file())
        {
            config.alerts.muted = self.active.alerts.muted;
            if self.active.input.device_name_shared {
                config.input.device_name_shared = true;
                config.input.device_name = self.active.input.device_name.clone();
            }
            if *config == *self.active {
                let text = with_muted(&text, &config);
                return if config.input.device_name_shared {
                    with_mark(&text, &config)
                } else {
                    text
                };
            }
        }
        render_toml(&self.active)
    }

    /// Saves the id and the name of the device that was opened for `input.device`. The controller
    /// calls it when capture runs: the name is needed when the id changes, and the new id after the
    /// device was found by its name. Does nothing when no device is configured, or when the user
    /// chose it by its name. The change has no effects, because the device is already open, and
    /// there is no backup.
    ///
    /// `shared` is [`CaptureStatus::device_name_shared`](crate::status::CaptureStatus): then
    /// `input.device_name_shared` is saved too, with a backup, or kept in memory as
    /// [`saw_inputs`](Self::saw_inputs) says. While it is set, another id is never saved, whoever opened
    /// it.
    pub fn remember_device(
        &mut self,
        id: &str,
        name: &str,
        shared: bool,
    ) -> Result<Option<ConfigChange>, ConfigStoreError> {
        self.save_mark();
        if self.active.input.device.as_deref() == Some(id) {
            self.saw_name(name);
        }
        let input = &self.active.input;
        let is_same = input.device.as_deref() == Some(id);
        if shared && !input.device_name_shared && input.device.is_some() {
            // Without the id: only the user may choose another one now.
            let name = is_same.then_some(name);
            return Ok(self.remember_shared(name));
        }
        let known = is_same && input.device_name.as_deref() == Some(name);
        if known || input.device.is_none() || input.device.as_deref() == Some(name) {
            return Ok(None);
        }
        if input.device_name_shared && !is_same {
            return Ok(None);
        }
        let mut input = json!({ "device": id, "device_name": name });
        if self.active.input.device_name_shared {
            input["device_name_shared"] = true.into();
        }
        self.remember(input, false)
    }

    /// Call it with every list of devices that the app gets, for the window, for an agent or to check a
    /// choice, and after a new choice once more with the list it was checked with. When two or more
    /// inputs have the name of the configured one, `input.device_name_shared` is saved, with the usual
    /// backup, and the app knows it after a restart too. From then on
    /// [`DeviceList::find_input_device`] goes by the id only. The change has no effects, but the
    /// running capture needs the new request. When `config.toml` cannot be written, it applies in memory
    /// and in `config.last-good.toml`, with a warning in the change.
    pub fn saw_inputs(
        &mut self,
        list: &DeviceList,
    ) -> Result<Option<ConfigChange>, ConfigStoreError> {
        self.save_mark();
        let input = &self.active.input;
        let Some(device) = input
            .device
            .as_deref()
            .filter(|_| !input.device_name_shared)
        else {
            return Ok(None);
        };
        // What it is called now, else what it was called. Without both it was chosen by its name.
        let present = list.inputs.iter().find(|input| input.id == device);
        let present = present.map(|input| input.name.as_str());
        let name = present.or(input.device_name.as_deref()).unwrap_or(device);
        if !list.shares_name(name) && self.shared_name.as_deref() != Some(name) {
            if let Some(name) = present {
                self.saw_name(name);
            }
            return Ok(None);
        }
        Ok(self.remember_shared(present))
    }

    /// The configured device has this name, so a mark for another name does not come back.
    fn saw_name(&mut self, name: &str) {
        self.shared_name.take_if(|shared| shared != name);
    }

    /// Tries again to save a mark that is only in memory. Says nothing and leaves nothing behind when that
    /// fails, because it happens again and again.
    fn save_mark(&mut self) {
        if !self.mark_unsaved {
            return;
        }
        let (file, copy) = (self.paths.config_file(), self.paths.last_good_config_file());
        if let Disk::Valid { text, config, .. } = read_disk(&file)
            && let Some((marked, new)) = self.marked_text(&text, *config)
            && atomic_write(&file, marked.as_bytes()).is_ok()
        {
            self.mark_unsaved = false;
            tracing::info!("input.device_name_shared is saved now");
            // Only now, so that a try that fails makes no copy.
            let changed = ["input.device_name_shared".to_owned()];
            if let Err(error) = self.back_up(text.as_bytes(), &changed, false) {
                tracing::warn!(%error, "no copy of config.toml from before");
            }
            // An edit by hand that was not read yet is compared with the old one.
            if new == *self.active {
                write_if_changed(&copy, &marked);
            }
            return;
        }
        if let Disk::Valid { text, config, .. } = read_disk(&copy)
            && !config.input.device_name_shared
            && let Some((marked, _)) = self.marked_text(&text, *config)
        {
            let _ = atomic_write(&copy, marked.as_bytes());
        }
    }

    /// `text`, which holds `config`, with the mark, and what it holds then. `None` when it has another
    /// device.
    fn marked_text(&self, text: &str, mut config: Config) -> Option<(String, Config)> {
        let input = &self.active.input;
        if config.input.device != input.device {
            return None;
        }
        config.input.device_name_shared = true;
        config.input.device_name.clone_from(&input.device_name);
        Some((with_mark(text, &config), config))
    }

    /// `name`: what the configured device is called, when that was seen.
    fn remember_shared(&mut self, name: Option<&str>) -> Option<ConfigChange> {
        let mut input = json!({ "device_name_shared": true });
        if let Some(name) = name {
            input["device_name"] = name.into();
        }
        let error = match self.remember(input, true) {
            Ok(change) => return change,
            Err(error) => error,
        };
        // Without this, the next start could open the other input.
        tracing::warn!("input.device_name_shared is changed in memory only: {error}");
        let mut config = Config::clone(&self.active);
        config.input.device_name_shared = true;
        if let Some(name) = name {
            config.input.device_name = Some(name.to_owned());
        }
        let mut change = self.change_to(config);
        change.applied = true;
        change.warnings.push(format!(
            "input.device_name_shared is not saved yet: {error}. It applies now, and the next valid save of config.toml writes it"
        ));
        self.active = change.new.clone();
        self.mark_unsaved = true;
        // The app starts with this copy while the file is broken, and compares the file with it.
        let copy = self.paths.last_good_config_file();
        if let Disk::Valid { text, config, .. } = read_disk(&copy)
            && let Some((marked, _)) = self.marked_text(&text, *config)
        {
            write_if_changed(&copy, &marked);
        }
        Some(change)
    }

    /// Saves what the app found out by itself about the configured device.
    fn remember(
        &mut self,
        input: Value,
        with_backup: bool,
    ) -> Result<Option<ConfigChange>, ConfigStoreError> {
        let mut base = self.base(false)?;
        // An edit by hand that was not read yet wins.
        if base.config.input != self.active.input {
            return Ok(None);
        }
        if !with_backup {
            base.previous = None;
        }
        // Nobody asked for this change, so it must not lose anything.
        base.keep_unused = true;
        let mut change = self.patch(base, Map::from_iter([("input".into(), input)]), false)?;
        let device = |effect: &ConfigEffect| *effect == ConfigEffect::CaptureRestart;
        change.effects.retain(|effect| !device(effect));
        Ok(Some(change))
    }

    /// Turns the request into a patch of `input` and `channels` and applies it. It cannot know which
    /// devices are connected, so `force` is for the caller. A new channel
    /// without a name is `invalid_config` at `channels[i].name`. The channels stay sorted by index.
    /// `remove` comes first, so a channel in both lists is replaced by a new one.
    pub fn set_input(&mut self, input: &SetInput) -> Result<ConfigChange, ConfigStoreError> {
        let base = self.base(false)?;
        let mut patch = Map::new();
        if let Some(device) = &input.device {
            let mut wanted = Map::from_iter([("device".into(), device.as_str().into())]);
            if let Some(name) = &input.device_name {
                wanted.insert("device_name".into(), name.as_str().into());
            }
            patch.insert("input".into(), wanted.into());
        }

        let twice: Vec<ConfigIssue> = input
            .channels
            .iter()
            .enumerate()
            .filter(|(i, channel)| {
                let before = &input.channels[..*i];
                before.iter().any(|other| other.index == channel.index)
            })
            .map(|(i, channel)| {
                let message = format!("input {} is listed twice", channel.index);
                ConfigIssue::new(format!("channels[{i}].index"), message)
            })
            .collect();
        if !twice.is_empty() {
            return Err(invalid(twice));
        }

        if input.replace || !input.channels.is_empty() || !input.remove.is_empty() {
            let mut channels: Vec<(u16, Map<String, Value>)> = base
                .config
                .channels
                .iter()
                .filter(|channel| !input.remove.contains(&channel.index))
                .filter(|channel| {
                    !input.replace || input.channels.iter().any(|c| c.index == channel.index)
                })
                .map(|channel| (channel.index.number(), channel_object(channel)))
                .collect();
            for wanted in &input.channels {
                let index = wanted.index.number();
                let at = match channels.iter().position(|(number, _)| *number == index) {
                    Some(at) => at,
                    None => {
                        channels.push((index, Map::from_iter([("index".into(), index.into())])));
                        channels.len() - 1
                    }
                };
                let channel = &mut channels[at].1;
                if let Some(name) = &wanted.name {
                    channel.insert("name".into(), name.trim().into());
                }
                if let Some(color) = &wanted.color {
                    channel.insert("color".into(), color.as_str().into());
                }
                match wanted.gate_dbfs {
                    Some(Some(gate)) => {
                        channel.insert("gate_dbfs".into(), gate.into());
                    }
                    Some(None) => {
                        channel.remove("gate_dbfs");
                    }
                    None => {}
                }
                for (key, value) in [("enabled", wanted.enabled), ("alerts", wanted.alerts)] {
                    match value {
                        Some(true) => {
                            channel.remove(key);
                        }
                        Some(false) => {
                            channel.insert(key.into(), false.into());
                        }
                        None => {}
                    }
                }
            }
            channels.sort_by_key(|(index, _)| *index);
            let channels = channels.into_iter().map(|(_, channel)| channel);
            patch.insert("channels".into(), channels.collect());
        }
        self.patch(base, patch, false)
    }

    /// The configuration that an edit starts from.
    fn base(&mut self, replace_invalid: bool) -> Result<Base, ConfigStoreError> {
        let disk = read_disk(&self.paths.config_file());
        self.missing = matches!(disk, Disk::Missing);
        match disk {
            Disk::Valid {
                mut text,
                mut config,
                unused,
            } => {
                self.unused = unused;
                self.save_muted(&mut config, &mut text);
                let previous = Some(text.clone().into_bytes());
                // An edit by hand that was not read yet, or a mark that could not be saved before.
                let known = self.shared_name.clone();
                let (shared_name, is_corrected) =
                    correct_edit(&self.active, known, &mut config, &mut text);
                Ok(Base {
                    previous,
                    text,
                    config: *config,
                    must_write: false,
                    is_corrected,
                    shared_name,
                    keep_unused: false,
                })
            }
            Disk::Invalid { issues, .. } if self.defaults => {
                self.issues = issues.clone();
                Err(ConfigStoreError::OnlyDefaults { issues })
            }
            Disk::Invalid { issues, .. } if !replace_invalid => {
                self.issues = issues.clone();
                Err(ConfigStoreError::Invalid {
                    code: ErrorCode::ConfigFileInvalid,
                    issues,
                })
            }
            disk => Ok(Base {
                text: self.active_text(),
                config: Config::clone(&self.active),
                must_write: true,
                is_corrected: false,
                shared_name: self.shared_name.clone(),
                keep_unused: false,
                previous: match disk {
                    Disk::Invalid { bytes, .. } => bytes,
                    _ => None,
                },
            }),
        }
    }

    fn patch(
        &mut self,
        base: Base,
        mut patch: Map<String, Value>,
        dry_run: bool,
    ) -> Result<ConfigChange, ConfigStoreError> {
        for value in patch.values_mut() {
            drop_nulls_in_arrays(value, false);
        }
        // Only another device takes the mark away. Without it the app could open the other input.
        let mut drops_mark = false;
        if let Some(Value::Object(input)) = patch.get_mut("input")
            && let Some(Value::Null | Value::Bool(false)) = input.get("device_name_shared")
        {
            input.remove("device_name_shared");
            drops_mark = true;
        }
        let names = |key: &str| {
            let input = patch.get("input");
            input.is_some_and(|input| input.get(key).is_some())
        };
        let names_device = names("device_name");
        // A new choice, also when it is the same device again.
        let names_mark = names("device_name_shared");
        let is_choice = names("device") && !names_mark;
        let mut patch = Value::Object(patch);
        let raw = document::raw_value(&base.text);
        let mut target = raw.clone();
        // What is above a limit already does not stop this change. What the change itself adds does.
        let unused = check::leave_out(&mut target);
        merge_patch(&mut target, &patch);
        if !names_device
            && let Ok(new) = from_value(target.clone())
            && has_stale_name(&base.config, &new)
        {
            remove_input_key(&mut target, "device_name");
        }
        let mut keeps_name = false;
        // `keep_unused`: the app itself saw the new name.
        if names_device
            && !base.keep_unused
            && let Ok(new) = from_value(target.clone())
            && has_other_marked_name(&base.config.input, &new.input)
        {
            let name = &base.config.input.device_name;
            merge_patch(&mut target, &json!({ "input": { "device_name": name } }));
            keeps_name = true;
        }
        let mut shared_name = base.shared_name;
        if is_choice && let Ok(new) = from_value(target.clone()) {
            let keeps_mark;
            (keeps_mark, shared_name) = mark_after(&base.config.input, shared_name, &new.input);
            remove_input_key(&mut target, "device_name_shared");
            if keeps_mark {
                let mark = json!({ "input": { "device_name_shared": true } });
                merge_patch(&mut target, &mark);
                merge_patch(&mut patch, &mark);
            }
        }
        let want = from_value(target.clone()).map_err(invalid)?;
        if !is_choice && names_mark || want.input.device.is_none() {
            shared_name = None;
        }
        if base.keep_unused {
            target = raw;
            merge_patch(&mut target, &patch);
        }

        let mut change = self.change_to(want);
        let write = base.must_write || base.is_corrected || base.config != *change.new;
        change.applied = !dry_run && (write || !change.changed.is_empty());
        if drops_mark && change.new.input.device_name_shared {
            change.warnings.push(MARK_STAYS.to_owned());
        }
        if keeps_name {
            change.warnings.push(format!(
                "input.device_name is not changed and stays {:?}: the app takes it from the device, and two inputs had this name",
                change.new.input.device_name.as_deref().unwrap_or("unset")
            ));
        }
        if write && !base.keep_unused && !unused.is_empty() {
            let parts = unused.iter().map(ConfigIssue::to_string);
            change.warnings.push(format!(
                "this change takes out of config.toml what is above a limit and was not used; the backup keeps it: {}",
                parts.collect::<Vec<_>>().join("; ")
            ));
        }
        if !change.applied {
            return Ok(change);
        }
        // When the file was edited by hand and the watcher has not seen it yet.
        let edited = keep_last_good(&self.paths, &base.config);
        let mut text = base.text;
        if write {
            if let Value::Object(target) = &target {
                text = document::edit_toml(&text, target, &change.new);
            }
            if let Some(previous) = &base.previous {
                // No other copy has what gets lost.
                let always = base.must_write || !unused.is_empty();
                change.backup = Some(self.back_up(previous, &change.changed, always)?);
            }
            let path = self.paths.config_file();
            atomic_write(&path, text.as_bytes()).map_err(io_error("cannot write", &path))?;
            self.muted_on_disk = None;
            if !base.keep_unused {
                self.unused.clear();
            }
        } else {
            change.backup = edited;
        }
        write_if_changed(&self.paths.last_good_config_file(), &text);
        self.active = change.new.clone();
        self.shared_name = shared_name;
        self.mark_unsaved = false;
        self.issues.clear();
        self.defaults = false;
        self.missing = false;
        Ok(change)
    }

    /// `always`: this change loses more than `changed` says, and no other copy has it.
    fn back_up(
        &mut self,
        text: &[u8],
        changed: &[String],
        always: bool,
    ) -> Result<PathBuf, ConfigStoreError> {
        let is_list = |path: &String| LISTS.iter().any(|list| path.starts_with(list));
        if !always
            && !changed.iter().any(is_list)
            && let Some((before, backup)) = &self.last_backup
            && before == changed
            && backup.exists()
        {
            return Ok(backup.clone());
        }
        // Nobody knows what is in a broken file, so it counts as the larger loss.
        let backup = write_backup(&self.paths, text, !always && is_minor(changed))?;
        self.last_backup = Some((changed.to_vec(), backup.clone()));
        Ok(backup)
    }

    /// The difference to the active configuration, not applied.
    fn change_to(&self, new: Config) -> ConfigChange {
        let mut changed = Vec::new();
        difference(&self.active.to_value(), &new.to_value(), "", &mut changed);
        changed.sort();
        let is_changed = |paths: &[&str]| changed.iter().any(|path| paths.contains(&path.as_str()));
        let device_effect = if new.input.device.is_some() {
            ConfigEffect::CaptureRestart
        } else {
            ConfigEffect::CaptureStop
        };
        let effects = [
            (device_effect, &["input.device"][..]),
            (
                ConfigEffect::ModelReload,
                &["transcription.model", "transcription.threads"],
            ),
            (
                ConfigEffect::McpRestart,
                &["mcp.enabled", "mcp.port", "mcp.require_token"],
            ),
        ]
        .into_iter()
        .filter(|(_, paths)| is_changed(paths))
        .map(|(effect, _)| effect)
        .collect();
        ConfigChange {
            old: self.active.clone(),
            changed,
            effects,
            warnings: warnings(&new),
            revision: new.revision(),
            new: Arc::new(new),
            applied: false,
            backup: None,
        }
    }
}

/// Whether a change touches nothing that takes long to enter again.
fn is_minor(changed: &[String]) -> bool {
    let is_major = |path: &String| {
        path.starts_with("input.device") || LISTS.iter().any(|list| path.starts_with(list))
    };
    !changed.iter().any(is_major)
}

/// Before `config.last-good.toml` is overwritten with `new`: copies it when its settings differ. A
/// problem is only logged, because `new` is in the file already and nothing can stop it.
fn keep_last_good(paths: &AppPaths, new: &Config) -> Option<PathBuf> {
    let Disk::Valid { text, config, .. } = read_disk(&paths.last_good_config_file()) else {
        return None;
    };
    let mut changed = Vec::new();
    difference(&config.to_value(), &new.to_value(), "", &mut changed);
    if changed.is_empty() {
        return None;
    }
    write_backup(paths, text.as_bytes(), is_minor(&changed))
        .inspect_err(
            |error| tracing::error!(%error, "cannot keep the configuration before an edit"),
        )
        .ok()
}

fn write_backup(paths: &AppPaths, text: &[u8], minor: bool) -> Result<PathBuf, ConfigStoreError> {
    let base = paths.backup_config_file();
    let mut time = Utc::now();
    let backup = loop {
        let mut name = base.clone().into_os_string();
        name.push(time.format("-%Y%m%d-%H%M%S-%3f").to_string());
        if minor {
            name.push(MINOR);
        }
        let path = PathBuf::from(name);
        if !path.exists() {
            break path;
        }
        time += TimeDelta::milliseconds(1);
    };
    atomic_write(&backup, text).map_err(io_error("cannot write", &backup))?;
    remove_old_backups(&base, &backup, minor);
    Ok(backup)
}

/// Whether `rest`, the name of a file without `config.toml.bak`, is that of a copy in this group:
/// `-20261225-093000-123` or `-20261225-093000-123-minor`.
fn is_backup(rest: &str, minor: bool) -> bool {
    const FORM: &str = "-00000000-000000-000";
    let time = match (rest.strip_suffix(MINOR), minor) {
        (Some(time), true) => time,
        (None, false) => rest,
        _ => return false,
    };
    time.len() == FORM.len()
        && time.bytes().zip(FORM.bytes()).all(|(found, form)| {
            if form == b'0' {
                found.is_ascii_digit()
            } else {
                found == form
            }
        })
}

/// In the group of `newest` only. A copy too many does no harm, so a problem is only logged.
fn remove_old_backups(base: &Path, newest: &Path, minor: bool) {
    let (Some(folder), Some(name)) = (base.parent(), base.file_name().and_then(|n| n.to_str()))
    else {
        return;
    };
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(%error, "cannot look for old copies of config.toml");
            return;
        }
    };
    let is_copy = |entry: &fs::DirEntry| {
        let found = entry.file_name();
        let rest = found.to_str().and_then(|found| found.strip_prefix(name));
        rest.is_some_and(|rest| is_backup(rest, minor))
            && entry.file_type().is_ok_and(|kind| kind.is_file())
    };
    let mut old: Vec<PathBuf> = entries
        .flatten()
        .filter(is_copy)
        .map(|entry| entry.path())
        .filter(|path| path != newest)
        .collect();
    // The names sort by time.
    old.sort();
    let keep = if minor { MINOR_BACKUPS } else { BACKUPS };
    let extra = (old.len() + 1).saturating_sub(keep);
    for path in old.iter().take(extra) {
        if let Err(error) = fs::remove_file(path) {
            tracing::warn!(%error, path = %path.display(), "cannot remove an old copy of config.toml");
        }
    }
}

/// `text` with `alerts.muted` as in `config`, which is what `text` holds otherwise.
fn with_muted(text: &str, config: &Config) -> String {
    if read_toml(text).is_ok_and(|(found, _)| found.alerts.muted == config.alerts.muted) {
        return text.to_owned();
    }
    let mut target = document::raw_value(text);
    merge_patch(
        &mut target,
        &json!({ "alerts": { "muted": config.alerts.muted } }),
    );
    match &target {
        Value::Object(target) => document::edit_toml(text, target, config),
        _ => text.to_owned(),
    }
}

/// The device changed, and the name of the old one is still there.
fn has_stale_name(old: &Config, new: &Config) -> bool {
    let (old, new) = (&old.input, &new.input);
    new.device_name.is_some() && new.device != old.device && new.device_name == old.device_name
}

/// The device stays and is marked, and `new` calls it something else.
fn has_other_marked_name(old: &InputConfig, new: &InputConfig) -> bool {
    old.device_name_shared && new.device == old.device && new.device_name != old.device_name
}

/// Whether `new`, chosen after `old`, has the name that two inputs had, so that the mark stays. Then
/// that name, because `new` has it or can still turn out to have it. `known`: such a name from before
/// `old`.
fn mark_after(
    old: &InputConfig,
    known: Option<String>,
    new: &InputConfig,
) -> (bool, Option<String>) {
    let shared = old.shared_name().map(str::to_owned).or(known);
    let (Some(name), Some(device)) = (shared, &new.device) else {
        return (false, None);
    };
    let is_same = old.device_name_shared && old.device.as_ref() == Some(device);
    let keeps_mark = is_same || *device == name || new.device_name.as_ref() == Some(&name);
    (keeps_mark, Some(name))
}

/// `text` with the mark, and the name of the input as in `config`.
fn with_mark(text: &str, config: &Config) -> String {
    let mut target = document::raw_value(text);
    let mut input = json!({ "device_name_shared": true });
    if let Some(name) = &config.input.device_name {
        input["device_name"] = name.as_str().into();
    }
    merge_patch(&mut target, &json!({ "input": input }));
    match &target {
        Value::Object(target) => document::edit_toml(text, target, config),
        _ => text.to_owned(),
    }
}

fn remove_input_key(target: &mut Value, key: &str) {
    if let Some(input) = target.get_mut("input").and_then(Value::as_object_mut) {
        input.remove(key);
    }
}

/// After an edit by hand. The file is corrected too: at the next start nobody could tell that the
/// name, or the mark that it is shared, belongs to another device. Gives [`ConfigStore::shared_name`] and
/// [`ConfigStore::mark_unsaved`]; `known` is the name from before.
fn follow_edit(
    paths: &AppPaths,
    old: &Config,
    known: Option<String>,
    new: &mut Config,
    text: &mut String,
) -> (Option<String>, bool) {
    let (shared_name, is_corrected) = correct_edit(old, known, new, text);
    let mut is_unsaved = false;
    if is_corrected && let Err(error) = atomic_write(&paths.config_file(), text.as_bytes()) {
        tracing::error!(%error, "cannot correct the input device in config.toml");
        is_unsaved = new.input.device_name_shared;
    }
    (shared_name, is_unsaved)
}

/// Corrects the name and the mark in `new` and its `text`, see [`follow_edit`]. Also says whether that
/// changed them.
fn correct_edit(
    old: &Config,
    known: Option<String>,
    new: &mut Config,
    text: &mut String,
) -> (Option<String>, bool) {
    let before = new.input.clone();
    let shared = old.input.shared_name().or(known.as_deref());
    if has_stale_name(old, new) {
        new.input.device_name = None;
    } else if has_other_marked_name(&old.input, &new.input) {
        new.input.device_name.clone_from(&old.input.device_name);
    } else if let (Some(shared), Some(name)) = (shared, &new.input.device_name)
        && is_same_name(shared, name)
    {
        // No device list is at hand, so in doubt it is the marked name.
        new.input.device_name = Some(shared.to_owned());
    }
    let knows = old.input.device_name_shared || known.is_some();
    let (keeps_mark, shared_name) = mark_after(&old.input, known, &new.input);
    if knows {
        new.input.device_name_shared = keeps_mark;
    }
    if new.input == before {
        return (shared_name, false);
    }
    let mut target = document::raw_value(text);
    let input = json!({
        "device_name": new.input.device_name,
        "device_name_shared": new.input.device_name_shared.then_some(true),
    });
    merge_patch(&mut target, &json!({ "input": input }));
    if let Value::Object(target) = &target {
        *text = document::edit_toml(text, target, new);
    }
    (shared_name, true)
}

struct Base {
    text: String,
    config: Config,
    /// The file is missing or gets replaced, so it is written also without a change.
    must_write: bool,
    /// `text` and `config` are not as in the file, see [`correct_edit`].
    is_corrected: bool,
    /// See [`ConfigStore::shared_name`].
    shared_name: Option<String>,
    /// What is above a limit stays in the file.
    keep_unused: bool,
    /// Content of the file, for the backup. `None` when it is missing or cannot be read.
    previous: Option<Vec<u8>>,
}

fn invalid(issues: Vec<ConfigIssue>) -> ConfigStoreError {
    ConfigStoreError::Invalid {
        code: ErrorCode::InvalidConfig,
        issues,
    }
}

fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> ConfigStoreError {
    let path = path.display().to_string();
    move |source| ConfigStoreError::Io {
        action,
        path,
        source,
    }
}

/// The keys that a person would write: what has its default value is left out.
fn channel_object(channel: &ChannelConfig) -> Map<String, Value> {
    let mut object = match serde_json::to_value(channel) {
        Ok(Value::Object(object)) => object,
        _ => Map::new(), // not possible for plain data
    };
    object.retain(|_, value| *value != Value::Bool(true));
    object
}

/// In a patch, null removes a key. RFC 7396 stops at arrays, but a null in a channel or keyword can
/// only mean the same.
fn drop_nulls_in_arrays(value: &mut Value, in_array: bool) {
    match value {
        Value::Array(items) => {
            for item in items {
                drop_nulls_in_arrays(item, true);
            }
        }
        Value::Object(object) => {
            if in_array {
                object.retain(|_, value| !value.is_null());
            }
            for value in object.values_mut() {
                drop_nulls_in_arrays(value, in_array);
            }
        }
        _ => {}
    }
}

fn difference(old: &Value, new: &Value, path: &str, changed: &mut Vec<String>) {
    if old == new {
        return;
    }
    let below = |key: &str| {
        if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        }
    };
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            let empty = Value::Object(Map::new());
            let added = new.keys().filter(|key| !old.contains_key(*key));
            for key in old.keys().chain(added) {
                // Default values that the JSON leaves out: a missing table counts as an empty one.
                let side = |own: &Map<String, Value>, other: &Map<String, Value>| {
                    own.get(key)
                        .cloned()
                        .unwrap_or_else(|| match other.get(key) {
                            Some(Value::Object(_)) => empty.clone(),
                            _ => Value::Null,
                        })
                };
                difference(&side(old, new), &side(new, old), &below(key), changed);
            }
        }
        (Value::Array(old), Value::Array(new)) if path == "channels" && same_indexes(old, new) => {
            for (i, (old, new)) in old.iter().zip(new).enumerate() {
                difference(old, new, &format!("channels[{i}]"), changed);
            }
        }
        _ => changed.push(path.to_owned()),
    }
}

fn same_indexes(old: &[Value], new: &[Value]) -> bool {
    old.len() == new.len() && old.iter().zip(new).all(|(a, b)| a["index"] == b["index"])
}

/// Helper files only: a failure is logged. An unchanged file is not touched, so that the config
/// watcher stays quiet.
fn write_if_changed(path: &Path, text: &str) {
    if fs::read(path).is_ok_and(|old| old == text.as_bytes()) {
        return;
    }
    if let Err(error) = atomic_write(path, text.as_bytes()) {
        tracing::error!(%error, path = %path.display(), "cannot write");
    }
}

/// Writes `bytes` with the atomic rules of [`ConfigStore`]. Also for the token file.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let path = follow_links(path)?;
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    // Created with mode 0600.
    let mut file = tempfile::Builder::new()
        .prefix(".opencomm-")
        .suffix(".tmp")
        .tempfile_in(folder)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(&path).map_err(|error| error.error)?;
    // Makes the rename itself durable. Not every file system supports it.
    if let Ok(folder) = fs::File::open(folder) {
        let _ = folder.sync_all();
    }
    Ok(())
}

/// The file that a chain of symbolic links ends at, also when that file does not exist yet.
fn follow_links(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..40 {
        match fs::read_link(&path) {
            // `join` keeps an absolute target as it is.
            Ok(target) => path = path.parent().unwrap_or(Path::new("")).join(target),
            Err(_) => return Ok(path),
        }
    }
    Err(io::Error::other("too many symbolic links"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{api::ChannelPatch, config::parse_toml, model::ChannelIndex};
    use crate::{api::InputDevice, traits::CaptureRequest};
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Home {
        _dir: tempfile::TempDir,
        paths: AppPaths,
    }

    fn home(config: Option<&str>) -> Home {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path());
        paths.create().unwrap();
        if let Some(text) = config {
            fs::write(paths.config_file(), text).unwrap();
        }
        Home { _dir: dir, paths }
    }

    impl Home {
        fn write(&self, text: &str) {
            fs::write(self.paths.config_file(), text).unwrap();
        }
        fn text(&self) -> String {
            fs::read_to_string(self.paths.config_file()).unwrap()
        }
        fn last_good(&self) -> String {
            fs::read_to_string(self.paths.last_good_config_file()).unwrap()
        }
    }

    fn patch(value: Value) -> UpdateConfig {
        UpdateConfig {
            patch: value.as_object().unwrap().clone(),
            ..Default::default()
        }
    }

    fn index(number: u16) -> ChannelIndex {
        ChannelIndex::new(number).unwrap()
    }

    fn channel(number: u16, name: Option<&str>) -> ChannelPatch {
        ChannelPatch {
            name: name.map(str::to_owned),
            ..ChannelPatch::new(index(number))
        }
    }

    fn issues(result: Result<ConfigChange, ConfigStoreError>) -> (ErrorCode, Vec<String>) {
        match result.unwrap_err() {
            ConfigStoreError::Invalid { code, issues } => {
                (code, issues.into_iter().map(|issue| issue.path).collect())
            }
            other => panic!("{other}"),
        }
    }

    #[test]
    fn a_first_start_writes_all_files() {
        let home = home(None);
        let mut store = ConfigStore::open(&home.paths);
        assert_eq!(**store.active(), Config::default());
        assert!(store.issues().is_empty());
        assert_eq!(parse_toml(&home.text()).unwrap(), Config::default());
        assert_eq!(home.last_good(), home.text());
        let schema = fs::read(home.paths.config_schema_file()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&schema).unwrap(),
            json_schema()
        );
        assert_eq!(store.reload(), ReloadOutcome::Unchanged);
    }

    #[test]
    fn a_broken_file_is_kept_and_the_last_good_one_used() {
        let home = home(Some("[vad]\nsensitivity = 80\n"));
        ConfigStore::open(&home.paths);
        let broken = "[vad]\nsensitivity = 800\n";
        home.write(broken);
        let store = ConfigStore::open(&home.paths);
        assert_eq!(store.active().vad.sensitivity, 80);
        assert_eq!(store.issues()[0].line, Some(2));
        assert_eq!(home.text(), broken);

        fs::remove_file(home.paths.last_good_config_file()).unwrap();
        assert_eq!(**ConfigStore::open(&home.paths).active(), Config::default());
        for bytes in [&b""[..], b" \n", b"a = \"\xff\""] {
            fs::write(home.paths.config_file(), bytes).unwrap();
            assert_eq!(ConfigStore::open(&home.paths).issues().len(), 1);
            assert_eq!(fs::read(home.paths.config_file()).unwrap(), bytes);
        }
    }

    #[test]
    fn reload_follows_the_file() {
        let home = home(Some("[vad]\nsensitivity = 80\n"));
        let mut store = ConfigStore::open(&home.paths);
        home.write("[vad]\nsensitivity = 70\n[mcp]\nport = 5000\n");
        let ReloadOutcome::Changed(change) = store.reload() else {
            panic!()
        };
        assert_eq!(change.changed, ["mcp.port", "vad.sensitivity"]);
        assert_eq!(change.effects, [ConfigEffect::McpRestart]);
        assert_eq!(
            (change.old.vad.sensitivity, change.new.mcp.port),
            (80, 5000)
        );
        assert!(change.applied);
        assert_eq!(change.revision, store.active().revision());

        let good = home.text();
        for bad in ["[vad", "", "[vad]\nsensitivity = 900\n"] {
            home.write(bad);
            assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
            assert_eq!(store.issues().len(), 1);
            assert_eq!(home.last_good(), good);
        }
        fs::remove_file(home.paths.config_file()).unwrap();
        assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
        assert_eq!(store.active().vad.sensitivity, 70);
        home.write(&good);
        assert_eq!(store.reload(), ReloadOutcome::IssuesCleared);
        assert!(store.issues().is_empty());
        assert_eq!(store.reload(), ReloadOutcome::Unchanged);
    }

    #[test]
    fn an_update_keeps_comments_and_unseen_edits() {
        let home = home(Some("# show\n[vad]\nsensitivity = 40 # booth\n"));
        let mut store = ConfigStore::open(&home.paths);
        home.write("# show\n[vad]\nsensitivity = 45 # booth\n");
        let change = store
            .update(&patch(json!({"alerts": {"sound": {"volume": 0.2}}})))
            .unwrap();
        assert!(change.applied);
        assert_eq!(change.changed, ["alerts.sound.volume", "vad.sensitivity"]);
        assert!(
            home.text()
                .starts_with("# show\n[vad]\nsensitivity = 45 # booth\n")
        );
        assert_eq!(home.last_good(), home.text());
        assert_eq!(store.active().vad.sensitivity, 45);
        assert_eq!(store.reload(), ReloadOutcome::Unchanged);
    }

    #[test]
    fn a_rejected_update_changes_nothing() {
        let text = "# show\n[vad]\nsensitivity = 40\n";
        let home = home(Some(text));
        let mut store = ConfigStore::open(&home.paths);
        let before = store.active().clone();
        let bad = json!({"vad": {"sensitivity": 400}, "ui": {"fontscale": 2}, "mcp": {"port": 1}});
        let (code, mut paths) = issues(store.update(&patch(bad)));
        paths.sort();
        assert_eq!(code, ErrorCode::InvalidConfig);
        assert_eq!(paths, ["mcp.port", "ui.fontscale", "vad.sensitivity"]);
        assert_eq!(home.text(), text);
        assert_eq!(home.last_good(), text);
        assert_eq!(*store.active(), before);

        let mut dry = patch(json!({"vad": {"sensitivity": 41}}));
        dry.dry_run = true;
        let change = store.update(&dry).unwrap();
        assert!(!change.applied);
        assert_eq!(change.changed, ["vad.sensitivity"]);
        assert_eq!(change.revision, change.new.revision());
        assert_eq!(home.text(), text);
        assert_eq!(*store.active(), before);
    }

    #[test]
    fn an_update_without_a_change_writes_nothing() {
        let text = "[vad]\nsensitivity = 40\n";
        let home = home(Some(text));
        let mut store = ConfigStore::open(&home.paths);
        let same = json!({"vad": {"sensitivity": 40}, "ui": {"font_scale": 1}});
        let change = store.update(&patch(same)).unwrap();
        assert!(!change.applied && change.changed.is_empty());
        assert_eq!(home.text(), text);
    }

    #[test]
    fn null_resets_to_the_default_also_inside_channels() {
        let home = home(Some("[vad]\nsensitivity = 40\n"));
        let mut store = ConfigStore::open(&home.paths);
        let update = json!({
            "vad": {"sensitivity": null},
            "channels": [{"index": 1, "name": "SM", "color": null, "enabled": null}],
        });
        let change = store.update(&patch(update)).unwrap();
        assert_eq!(change.new.vad.sensitivity, 50);
        assert_eq!(change.new.channels[0].color, None);
        assert_eq!(change.changed, ["channels", "vad.sensitivity"]);
        store.update(&patch(json!({"channels": null}))).unwrap();
        assert!(!home.text().contains("channels"), "{}", home.text());
    }

    #[test]
    fn a_wrong_revision_is_a_conflict() {
        let home = home(None);
        let mut store = ConfigStore::open(&home.paths);
        let mut update = patch(json!({"alerts": {"muted": true}}));
        update.if_revision = Some(1);
        let current = store.active().revision();
        assert!(matches!(
            store.update(&update),
            Err(ConfigStoreError::Conflict { current: c }) if c == current
        ));
        update.if_revision = Some(current);
        assert!(store.update(&update).unwrap().applied);
    }

    #[test]
    fn a_broken_file_is_only_replaced_on_request() {
        let home = home(Some("[vad]\nsensitivity = 40\n"));
        let mut store = ConfigStore::open(&home.paths);
        let broken = "[vad]\nsensitivity = \n";
        home.write(broken);
        let mut update = patch(json!({"alerts": {"muted": true}}));
        let (code, _) = issues(store.update(&update));
        assert_eq!(code, ErrorCode::ConfigFileInvalid);
        assert_eq!(home.text(), broken);
        assert!(!store.issues().is_empty());
        let (code, _) = issues(store.set_input(&SetInput::default()));
        assert_eq!(code, ErrorCode::ConfigFileInvalid);

        update.replace_invalid_file = true;
        // Also when the change before was the same one.
        home.write("[vad]\nsensitivity = 40\n");
        store.reload();
        for muted in [true, false] {
            let update = patch(json!({"alerts": {"muted": muted}}));
            store.update(&update).unwrap();
        }
        home.write(broken);
        let change = store.update(&update).unwrap();
        assert!(change.applied && store.issues().is_empty());
        let config = parse_toml(&home.text()).unwrap();
        assert_eq!((config.vad.sensitivity, config.alerts.muted), (40, true));
        assert_eq!(fs::read_to_string(change.backup.unwrap()).unwrap(), broken);
    }

    #[test]
    fn a_deleted_file_is_written_again_by_an_update() {
        let home = home(Some("[vad]\nsensitivity = 40\n"));
        let mut store = ConfigStore::open(&home.paths);
        fs::remove_file(home.paths.config_file()).unwrap();
        store
            .update(&patch(json!({"alerts": {"muted": true}})))
            .unwrap();
        let config = parse_toml(&home.text()).unwrap();
        assert_eq!((config.vad.sensitivity, config.alerts.muted), (40, true));
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let home = home(Some("[vad]\nsensitivity = 40\n"));
        let mut store = ConfigStore::open(&home.paths);
        // Tests may run as root, who can write anywhere, so the target is a link into nowhere.
        fs::remove_file(home.paths.config_file()).unwrap();
        symlink("/nonexistent/config.toml", home.paths.config_file()).unwrap();
        let result = store.update(&patch(json!({"alerts": {"muted": true}})));
        assert!(matches!(result, Err(ConfigStoreError::Io { .. })));
        assert!(!store.active().alerts.muted);
    }

    #[test]
    fn set_input_adds_changes_sorts_and_removes() {
        let home = home(Some(
            "# show\n[[channels]]\nindex = 5 # five\nname = \"Director\"\ngate_dbfs = -40\n",
        ));
        let mut store = ConfigStore::open(&home.paths);
        let mut director = channel(5, None);
        director.alerts = Some(false);
        let change = store
            .set_input(&SetInput {
                device: Some("coreaudio:DVS".into()),
                channels: vec![channel(9, Some("LX")), director, channel(2, Some(" SM "))],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(change.effects, [ConfigEffect::CaptureRestart]);
        assert_eq!(change.changed, ["channels", "input.device"]);
        let names = |store: &ConfigStore| -> Vec<(u16, String)> {
            let channels = &store.active().channels;
            channels
                .iter()
                .map(|c| (c.index.number(), c.name.clone()))
                .collect()
        };
        assert_eq!(
            names(&store),
            [(2, "SM".into()), (5, "Director".into()), (9, "LX".into())]
        );
        let director = store.active().channel(index(5)).unwrap();
        assert_eq!((director.alerts, director.gate_dbfs), (false, Some(-40.0)));
        assert!(home.text().contains("index = 5 # five"), "{}", home.text());

        for gate in [Some(-55.0), None] {
            let mut director = channel(5, None);
            director.gate_dbfs = Some(gate);
            store
                .set_input(&SetInput {
                    channels: vec![director],
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(store.active().channel(index(5)).unwrap().gate_dbfs, gate);
        }

        let change = store
            .set_input(&SetInput {
                channels: vec![channel(5, Some("Boss"))],
                remove: vec![index(2)],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(change.changed, ["channels"]);
        let change = store
            .set_input(&SetInput {
                channels: vec![channel(5, Some("Director"))],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(change.changed, ["channels[0].name"]);
        store
            .set_input(&SetInput {
                channels: vec![channel(9, None)],
                replace: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(names(&store), [(9, "LX".into())]);
        assert_eq!(
            store.active().input.device.as_deref(),
            Some("coreaudio:DVS")
        );
    }

    #[test]
    fn every_requested_change_keeps_the_file_before_it() {
        let before = "# my show\n[vad]\nsensitivity = 40\n";
        let home = home(Some(before));
        let mut store = ConfigStore::open(&home.paths);
        let mut update = patch(json!({"alerts": {"muted": true}}));
        update.dry_run = true;
        assert_eq!(store.update(&update).unwrap().backup, None);
        update.dry_run = false;
        let backup = store.update(&update).unwrap().backup.unwrap();
        let name = backup.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("config.toml.bak-2"), "{name}");
        assert_eq!(fs::read_to_string(&backup).unwrap(), before);
        // Nothing changes, so nothing is written.
        assert_eq!(store.update(&update).unwrap().backup, None);
        assert_eq!(fs::read_to_string(&backup).unwrap(), before);
    }

    #[test]
    fn small_changes_do_not_push_out_the_copy_with_the_channels() {
        let before = "[[channels]]\nindex = 1\nname = \"SM\"\n";
        let home = home(Some(before));
        let mut store = ConfigStore::open(&home.paths);
        let mut update = |value| store.update(&patch(value)).unwrap().backup.unwrap();
        let careless = update(json!({"channels": null, "alerts": {"keywords": null}}));
        // Somebody mutes and moves a slider for the rest of the show.
        let mut last = careless.clone();
        for i in 0..40 {
            last = update(json!({"alerts": {"muted": i % 2 == 0}}));
        }
        for i in 0..40 {
            last = update(json!({"vad": {"sensitivity": i}}));
        }
        assert_ne!(last, careless);
        assert_eq!(fs::read_to_string(&careless).unwrap(), before);

        // Other changes are kept one by one, the last ten of them.
        let mut all = Vec::new();
        for i in 1..=12 {
            all.push(update(
                json!({"transcription": {"vocabulary": [format!("w{i}")]}}),
            ));
        }
        let kept: Vec<bool> = all.iter().map(|path| path.exists()).collect();
        assert_eq!(kept.iter().filter(|kept| **kept).count(), 10);
        assert!(!kept[0] && !kept[1] && !careless.exists());
        let text = fs::read_to_string(&all[11]).unwrap();
        assert!(text.contains("w11") && !text.contains("w12"), "{text}");
        let mode = fs::metadata(&all[11]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    fn backups(home: &Home) -> Vec<PathBuf> {
        let folder = fs::read_dir(&home.paths.config_dir).unwrap();
        let mut all: Vec<PathBuf> = folder.map(|entry| entry.unwrap().path()).collect();
        all.retain(|path| path.display().to_string().contains(".bak-"));
        all.sort();
        all
    }

    fn hold(home: &Home, text: &str) -> bool {
        let read = |path: &PathBuf| fs::read_to_string(path).is_ok_and(|copy| copy == text);
        backups(home).iter().any(read)
    }

    const CHANNEL: &str = "[[channels]]\nindex = 1\nname = \"SM\"\n";

    /// Ten different small changes, one after the other, in the app and on the command line.
    #[test]
    fn alternating_small_changes_do_not_push_out_the_copy_with_the_channels() {
        for app_runs in [true, false] {
            let show = format!("version = 1\n{CHANNEL}");
            let home = home(Some(&show));
            let mut store = ConfigStore::open(&home.paths);
            store.update(&patch(json!({"channels": null}))).unwrap();
            for i in 0..30 {
                if !app_runs {
                    store = ConfigStore::open(&home.paths);
                }
                let change = match i % 3 {
                    0 => json!({"alerts": {"muted": i % 2 == 0}}),
                    1 => json!({"vad": {"sensitivity": 30 + i}}),
                    _ => json!({"alerts": {"sound": {"volume": f64::from(i) / 100.0}}}),
                };
                store.update(&patch(change)).unwrap();
            }
            assert!(hold(&home, &show), "app runs: {app_runs}");
            assert!(backups(&home).len() <= 15);
        }
    }

    #[test]
    fn only_the_copies_of_the_app_are_ever_deleted() {
        let home = home(Some(CHANNEL));
        let mine = [
            "config.toml.bak-1-mine",
            "config.toml.bak-20200101-000000-000.txt",
            "config.toml.bak-2020",
            "config.toml.bak-20200101-000000-000-mine",
            "config.toml.bak-20200101-000000-0000",
        ];
        for name in mine {
            fs::write(home.paths.config_dir.join(name), "mine").unwrap();
        }
        let old = home
            .paths
            .config_dir
            .join("config.toml.bak-20200101-000000-000");
        fs::write(&old, "old").unwrap();
        let mut store = ConfigStore::open(&home.paths);
        for i in 0..12 {
            let words = json!({"transcription": {"vocabulary": [format!("w{i}")]}});
            store.update(&patch(words)).unwrap();
        }
        for name in mine {
            assert!(home.paths.config_dir.join(name).exists(), "{name}");
        }
        assert!(!old.exists());
    }

    /// While the app runs, while it is closed, and when another change comes before the watcher.
    #[test]
    fn an_edit_by_hand_keeps_the_configuration_before_it() {
        for way in ["reload", "open", "update"] {
            let home = home(Some(CHANNEL));
            let mut store = ConfigStore::open(&home.paths);
            home.write("[vad]\nsensitivity = 40\n");
            match way {
                "reload" => assert!(matches!(store.reload(), ReloadOutcome::Changed(_))),
                "open" => store = ConfigStore::open(&home.paths),
                _ => {
                    let mute = json!({"alerts": {"muted": true}});
                    store.update(&patch(mute)).unwrap();
                }
            }
            assert!(store.active().channels.is_empty());
            assert!(hold(&home, CHANNEL), "{way}: {:?}", backups(&home));
        }
    }

    /// Written by a version without these limits: 25 aliases, and words with 75 characters.
    fn old_file() -> String {
        let aliases: Vec<String> = (1..=25).map(|i| format!("\"alias {i}\"")).collect();
        let long = "x".repeat(75);
        format!(
            "# my show\n[alerts]\nkeywords = [\n  \"audio\",\n  {{ word = \"FOH\", aliases = [{}] }},\n  \"{long}\",\n  {{ word = \"{long}\", aliases = [\"{long}\", \"monitor\", \"wedge\"] }},\n]\n[[channels]]\nindex = 3\nname = \"Director\"\n",
            aliases.join(", ")
        )
    }

    fn unused(store: &ConfigStore) -> Vec<(&str, Option<u32>)> {
        let unused = store.unused().iter();
        unused
            .map(|issue| (issue.path.as_str(), issue.line))
            .collect()
    }

    /// The app must not start with the defaults, without the channels of the show, after an update.
    #[test]
    fn a_file_above_a_newer_limit_is_used_up_to_the_limit() {
        let text = old_file();
        assert!(parse_toml(&text).is_err());
        let home = home(Some(&text));
        let mut store = ConfigStore::open(&home.paths);
        assert_eq!(store.issues(), &[]);
        assert!(!store.only_defaults());
        assert_eq!(store.active().channels[0].name, "Director");
        let keywords = &store.active().alerts.keywords;
        let words: Vec<&str> = keywords.iter().map(|k| k.word.as_str()).collect();
        assert_eq!(words, ["audio", "FOH", "monitor"]);
        assert_eq!(keywords[1].aliases.len(), 20);
        assert_eq!(keywords[1].aliases[19], "alias 20");
        assert_eq!(keywords[2].aliases, ["wedge"]);
        assert_eq!(
            unused(&store),
            [
                ("alerts.keywords[1].aliases", Some(5)),
                ("alerts.keywords[2]", Some(6)),
                ("alerts.keywords[3].aliases[0]", Some(7)),
                ("alerts.keywords[3]", Some(7)),
            ]
        );
        let message = &store.unused()[0].message;
        assert!(
            message.contains("20 of 25") && message.contains("\"alias 21\""),
            "{message}"
        );
        assert!(store.unused()[3].message.contains("\"monitor\""));

        // What the app does by itself loses nothing, and neither does looking.
        assert_eq!(home.text(), text);
        assert_eq!(home.last_good(), text);
        assert!(matches!(store.reload(), ReloadOutcome::Unchanged));
        let preview = UpdateConfig {
            dry_run: true,
            ..patch(json!({ "ui": { "font_scale": 1.5 } }))
        };
        store.update(&preview).unwrap();
        assert_eq!((home.text(), store.unused().len()), (text.clone(), 4));

        // A change writes the file, and the copy has everything.
        let change = store
            .update(&patch(json!({ "ui": { "font_scale": 1.5 } })))
            .unwrap();
        assert_eq!(change.changed, ["ui.font_scale"]);
        let backup = change.backup.unwrap();
        assert!(!backup.to_string_lossy().ends_with(MINOR));
        assert_eq!(fs::read_to_string(backup).unwrap(), text);
        assert_eq!(parse_toml(&home.text()).unwrap(), **store.active());
        assert!(home.text().starts_with("# my show"));
        assert_eq!(store.unused(), &[]);
    }

    #[test]
    fn the_name_of_the_device_is_saved_without_losing_what_is_above_a_limit() {
        let text = format!("{}[input]\ndevice = \"dante\"\n", old_file());
        let home = home(Some(&text));
        let mut store = ConfigStore::open(&home.paths);
        store
            .remember_device("id-1", "Dante", false)
            .unwrap()
            .unwrap();
        assert!(home.text().contains("alias 25"), "{}", home.text());
        assert!(home.text().contains("device_name = \"Dante\""));
        assert_eq!(store.unused().len(), 4);
        assert_eq!(store.reload(), ReloadOutcome::Unchanged);
    }

    #[test]
    fn a_change_says_what_it_takes_out_of_the_file() {
        let home = home(Some(&old_file()));
        let mut store = ConfigStore::open(&home.paths);
        let taken_out = |change: &ConfigChange| {
            let mut warnings = change.warnings.iter();
            warnings.any(|warning| {
                ["\"alias 21\"", "\"alias 25\"", "xxx", "the backup"]
                    .iter()
                    .all(|part| warning.contains(part))
            })
        };
        let muted = patch(json!({ "alerts": { "muted": true } }));
        let trial = store
            .update(&UpdateConfig {
                dry_run: true,
                ..muted.clone()
            })
            .unwrap();
        assert!(taken_out(&trial) && !trial.applied, "{:?}", trial.warnings);
        // Nothing is written, so nothing is lost.
        let same = store.update(&patch(json!({ "alerts": { "muted": false } })));
        assert!(!taken_out(&same.unwrap()));
        assert!(home.text().contains("alias 25"));

        let change = store.set_muted(true).unwrap();
        assert!(taken_out(&change), "{:?}", change.warnings);
        assert!(!home.text().contains("alias 25"));
        let change = store.set_muted(false).unwrap();
        assert!(!taken_out(&change), "{:?}", change.warnings);
    }

    /// A new value above a limit is refused as before, and other mistakes make a file invalid.
    #[test]
    fn a_change_must_respect_the_limits() {
        let home = home(Some(&old_file()));
        let mut store = ConfigStore::open(&home.paths);
        let aliases: Vec<String> = (0..21).map(|i| format!("a{i}")).collect();
        let wanted = json!({ "alerts": { "keywords": [{ "word": "FOH", "aliases": aliases }] } });
        let (code, paths) = issues(store.update(&patch(wanted)));
        assert_eq!(code, ErrorCode::InvalidConfig);
        assert_eq!(paths, ["alerts.keywords[0].aliases"]);

        home.write(&old_file().replace("index = 3", "index = 0"));
        let ReloadOutcome::Invalid(issues) = store.reload() else {
            panic!("a wrong input number must be reported");
        };
        // Not the limits: they do not have to be corrected.
        let paths: Vec<&str> = issues.iter().map(|issue| issue.path.as_str()).collect();
        assert_eq!(paths, ["channels[0].index"]);
        assert_eq!(store.active().channels[0].name, "Director");
    }

    /// The running settings are not the user's: writing them over the file would lose the show.
    #[test]
    fn built_in_defaults_never_replace_a_broken_file() {
        let broken = "[[channels]]\nindex = 1\nname = \"Director\"\n[alerts\n";
        let home = home(Some(broken));
        let mut store = ConfigStore::open(&home.paths);
        assert!(store.only_defaults());
        for replace_invalid_file in [false, true] {
            let update = UpdateConfig {
                replace_invalid_file,
                ..patch(json!({ "ui": { "font_scale": 1.5 } }))
            };
            let error = ApiError::from(store.update(&update).unwrap_err());
            assert_eq!(error.code, ErrorCode::ConfigFileInvalid);
            assert_eq!(error.issues[0].line, Some(4));
            let hint = error.hint.unwrap();
            assert!(
                hint.contains("delete the file") && !hint.contains("restore"),
                "{hint}"
            );
        }
        assert!(matches!(
            store.restore_file(),
            Err(ConfigStoreError::OnlyDefaults { .. })
        ));
        assert_eq!(home.text(), broken);
        // Muting must work in a show, whatever the file is.
        assert!(store.set_muted(true).unwrap().applied);
        store.set_muted(false).unwrap();

        // Deleting the file is one way out.
        fs::remove_file(home.paths.config_file()).unwrap();
        assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
        assert!(!store.only_defaults());
        home.write(broken);
        store.reload();
        assert!(store.only_defaults());
        fs::remove_file(home.paths.config_file()).unwrap();
        store.restore_file().unwrap();
        assert!(!store.only_defaults());

        // Correcting it is the other one. Then there is something to restore.
        let home = self::home(Some(broken));
        let mut store = ConfigStore::open(&home.paths);
        home.write(&broken.replace("[alerts\n", ""));
        assert!(matches!(store.reload(), ReloadOutcome::Changed(_)));
        assert!(!store.only_defaults());
        home.write(broken);
        assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
        assert!(!store.only_defaults());
        store.restore_file().unwrap();
        assert!(home.text().contains("Director"));
    }

    /// The broken file stays while the alerts are muted, and the next valid one gets the value.
    #[test]
    fn muting_works_while_the_file_is_broken() {
        let show = format!("# mine\n{CHANNEL}");
        let muted = |store: &ConfigStore| store.active().alerts.muted;
        for way in [
            "repair",
            "repair and unmute",
            "restore",
            "restart",
            "update",
        ] {
            let home = home(Some(&show));
            let mut store = ConfigStore::open(&home.paths);
            home.write("[vad\n");
            assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
            let change = store.set_muted(true).unwrap();
            assert_eq!((change.applied, change.backup), (true, None));
            assert!(change.warnings.iter().any(|w| w.contains("not saved yet")));
            assert!(muted(&store) && !store.issues().is_empty());
            assert_eq!(home.text(), "[vad\n");
            // Off and on again.
            assert!(store.set_muted(false).unwrap().applied && !muted(&store));
            assert!(store.set_muted(true).unwrap().applied && muted(&store));
            assert!(!store.set_muted(true).unwrap().applied);
            let mut expected = true;
            match way {
                "repair" => {
                    home.write(&show);
                    assert_eq!(store.reload(), ReloadOutcome::IssuesCleared);
                }
                "repair and unmute" => {
                    // It was false before, so this says nothing new and the button wins.
                    home.write(&format!("[alerts]\nmuted = false\n{show}"));
                    assert_eq!(store.reload(), ReloadOutcome::IssuesCleared);
                }
                "restore" => {
                    let change = store.restore_file().unwrap();
                    assert!(change.applied && change.changed.is_empty());
                    let copy = change.backup.unwrap();
                    assert_eq!(fs::read_to_string(copy).unwrap(), "[vad\n");
                }
                "update" => {
                    home.write(&show);
                    let vad = patch(json!({"vad": {"sensitivity": 41}}));
                    store.update(&vad).unwrap();
                }
                _ => {
                    store = ConfigStore::open(&home.paths);
                    expected = false;
                }
            }
            assert_eq!(muted(&store), expected, "{way}");
            if way != "restart" {
                assert!(store.issues().is_empty());
                assert!(home.text().contains("# mine"), "{way}: {}", home.text());
                assert!(parse_toml(&home.text()).unwrap().alerts.muted, "{way}");
                assert_eq!(store.reload(), ReloadOutcome::Unchanged);
                assert_eq!(store.active().channels.len(), 1);
            }
        }
    }

    /// The value was true on disk, muted off in memory, and then the file says something itself.
    #[test]
    fn a_value_that_was_edited_by_hand_wins_over_the_one_in_memory() {
        let home = home(Some("[alerts]\nmuted = true\n"));
        let mut store = ConfigStore::open(&home.paths);
        home.write("broken");
        store.set_muted(false).unwrap();
        home.write("[alerts]\nmuted = false\n[vad]\nsensitivity = 41\n");
        assert!(matches!(store.reload(), ReloadOutcome::Changed(_)));
        assert!(!store.active().alerts.muted);
        // Nothing is left over from before.
        home.write("[alerts]\nmuted = true\n");
        assert!(matches!(store.reload(), ReloadOutcome::Changed(_)));
        assert!(store.active().alerts.muted);
    }

    #[test]
    fn a_valid_file_is_not_replaced_by_the_running_configuration() {
        let home = home(Some(CHANNEL));
        let mut store = ConfigStore::open(&home.paths);
        assert!(!store.restore_file().unwrap().applied);
        home.write("[vad]\nsensitivity = 41\n");
        store.restore_file().unwrap();
        assert_eq!(home.text(), "[vad]\nsensitivity = 41\n");
        assert!(store.active().channels.is_empty());
        assert!(hold(&home, CHANNEL));
        // A missing file comes back.
        fs::remove_file(home.paths.config_file()).unwrap();
        assert!(store.restore_file().unwrap().applied);
        assert_eq!(home.text(), "[vad]\nsensitivity = 41\n");
    }

    #[test]
    fn the_name_of_a_device_never_stays_behind_with_another_device() {
        let home = home(Some(
            "[input]\ndevice = \"a\" # main\ndevice_name = \"Dante\"\n",
        ));
        let mut store = ConfigStore::open(&home.paths);
        let name = |store: &ConfigStore| store.active().input.device_name.clone();
        assert_eq!(name(&store).as_deref(), Some("Dante"));

        // An edit by hand, while the app runs and while it is closed.
        for (app_runs, device) in [(true, "b"), (false, "c")] {
            home.write(&format!(
                "[input]\ndevice = \"{device}\" # main\ndevice_name = \"Dante\"\n"
            ));
            if app_runs {
                assert!(matches!(store.reload(), ReloadOutcome::Changed(_)));
            } else {
                store = ConfigStore::open(&home.paths);
            }
            assert_eq!(name(&store), None);
            let text = home.text();
            assert!(text.contains("# main") && !text.contains("Dante"), "{text}");
            assert_eq!(store.reload(), ReloadOutcome::Unchanged);
            let change = store
                .remember_device(device, "Dante", false)
                .unwrap()
                .unwrap();
            assert_eq!(change.changed, ["input.device_name"]);
            assert!(change.effects.is_empty() && change.backup.is_none());
            assert_eq!(store.remember_device(device, "Dante", false).unwrap(), None);
        }

        let change = store.update(&patch(json!({"input": {"device": "d"}})));
        assert_eq!(change.unwrap().effects, [ConfigEffect::CaptureRestart]);
        assert_eq!(name(&store), None);
        let both = SetInput {
            device: Some("e".into()),
            device_name: Some("Desk".into()),
            ..Default::default()
        };
        store.set_input(&both).unwrap();
        assert_eq!(name(&store).as_deref(), Some("Desk"));
        // The device was found by its name, with a new id. It is open already.
        let change = store.remember_device("e2", "Desk", false).unwrap().unwrap();
        assert!(change.effects.is_empty());
        assert_eq!(store.active().input.device.as_deref(), Some("e2"));

        let change = store.update(&patch(json!({"input": {"device": null}})));
        assert_eq!(change.unwrap().effects, [ConfigEffect::CaptureStop]);
        assert_eq!(name(&store), None);
        assert_eq!(store.remember_device("e2", "Desk", false).unwrap(), None);
        store
            .update(&patch(json!({"input": {"device": "Desk"}})))
            .unwrap();
        assert_eq!(store.remember_device("e2", "Desk", false).unwrap(), None);
    }

    fn connected(ids: &[&str]) -> DeviceList {
        let input = |id: &&str| InputDevice {
            id: (*id).into(),
            name: if id.starts_with("box") {
                "Stage box".into()
            } else {
                (*id).into()
            },
            channels: 8,
            sample_rate_hz: 48_000,
            is_default: false,
        };
        DeviceList {
            inputs: ids.iter().map(input).collect(),
            outputs: vec![],
        }
    }

    /// What the app would open now, after a restart too: the id, or `None`.
    fn opens(store: &ConfigStore, ids: &[&str]) -> Option<String> {
        let find = |config: &Config| {
            let request = CaptureRequest::from_config(config)?;
            let (name, shared) = (request.device_name.as_deref(), request.device_name_shared);
            let list = connected(ids);
            let found = list.find_input_device(&request.device, name, shared);
            found.ok().map(|input| input.id.clone())
        };
        let found = find(store.active());
        assert_eq!(find(ConfigStore::open(store.paths()).active()), found);
        found
    }

    fn choose(store: &mut ConfigStore, id: &str) {
        let input = SetInput {
            device: Some(id.into()),
            device_name: Some("Stage box".into()),
            ..Default::default()
        };
        store.set_input(&input).unwrap();
    }

    #[test]
    fn an_input_with_a_name_that_only_it_ever_had_is_found_with_a_new_id() {
        let home = home(None);
        let mut store = ConfigStore::open(&home.paths);
        choose(&mut store, "box-1");
        assert_eq!(
            store.saw_inputs(&connected(&["box-1", "desk"])).unwrap(),
            None
        );
        assert_eq!(
            store.saw_inputs(&connected(&["desk", "desk"])).unwrap(),
            None
        );
        assert!(!home.text().contains("shared"));
        assert_eq!(opens(&store, &["box-2"]).as_deref(), Some("box-2"));
        let change = store.remember_device("box-2", "Stage box", false).unwrap();
        assert!(change.unwrap().backup.is_none());
        assert_eq!(opens(&store, &["box-2"]).as_deref(), Some("box-2"));
        // Never seen together, so nobody can know that this is another device.
        assert_eq!(opens(&store, &["box-1"]).as_deref(), Some("box-1"));
    }

    #[test]
    fn after_two_inputs_with_one_name_only_the_saved_id_is_opened() {
        // Seen in a list, or by the capture, with the device there or already gone.
        type See = fn(&mut ConfigStore) -> Option<ConfigChange>;
        let ways: [See; 4] = [
            |store| store.saw_inputs(&connected(&["box-1", "box-2"])).unwrap(),
            |store| store.saw_inputs(&connected(&["box-2", "box-3"])).unwrap(),
            |store| store.remember_device("box-1", "Stage box", true).unwrap(),
            |store| store.remember_device("box-2", "Stage box", true).unwrap(),
        ];
        for see in ways {
            let home = home(Some("# mine\n[input]\nauto_start = true\n"));
            let mut store = ConfigStore::open(&home.paths);
            choose(&mut store, "box-1");
            let before = home.text();
            let change = see(&mut store).unwrap();
            assert_eq!(change.changed, ["input.device_name_shared"]);
            assert!(change.applied && change.effects.is_empty());
            assert_eq!(fs::read_to_string(change.backup.unwrap()).unwrap(), before);
            assert!(home.text().contains("# mine"), "{}", home.text());
            assert_eq!(see(&mut store), None);

            assert_eq!(opens(&store, &["box-1", "box-2"]).as_deref(), Some("box-1"));
            assert_eq!(opens(&store, &["box-1"]).as_deref(), Some("box-1"));
            assert_eq!(opens(&store, &["box-2"]), None);
            assert_eq!(opens(&store, &["box-2", "box-3"]), None);
            // Whoever opened another one, its id is not saved.
            for shared in [false, true] {
                let change = store.remember_device("box-2", "Stage box", shared);
                assert_eq!(change.unwrap(), None);
            }
            assert_eq!(store.active().input.device.as_deref(), Some("box-1"));
            // Another setting does not take the mark away.
            store
                .update(&patch(json!({"input": {"auto_start": false}})))
                .unwrap();
            assert_eq!(opens(&store, &["box-2"]), None);

            // The one that is left, or the same one again: two inputs still have this name.
            for id in ["box-2", "box-1", "box-1"] {
                choose(&mut store, id);
                assert!(store.active().input.device_name_shared);
                assert_eq!(opens(&store, &["box-1", "box-2"]).as_deref(), Some(id));
                assert_eq!(opens(&store, &["box-9"]), None);
            }
            let again = json!({"input": {"device": "box-1", "device_name": "Stage box"}});
            store.update(&patch(again)).unwrap();
            assert_eq!(opens(&store, &["box-2"]), None);
            let same = json!({"input": {"device": "box-1"}});
            store.update(&patch(same)).unwrap();
            assert_eq!(opens(&store, &["box-2"]), None);
            // By the name nobody knows which one is meant.
            store
                .update(&patch(json!({"input": {"device": "Stage box"}})))
                .unwrap();
            assert_eq!(opens(&store, &["box-2"]), None);
            choose(&mut store, "box-2");
            assert_eq!(opens(&store, &["box-1"]), None);
        }
    }

    #[test]
    fn the_mark_goes_with_another_name_or_without_a_device() {
        let marked = || {
            let home = home(None);
            let mut store = ConfigStore::open(&home.paths);
            choose(&mut store, "box-1");
            store
                .saw_inputs(&connected(&["box-1", "box-2"]))
                .unwrap()
                .unwrap();
            (home, store)
        };
        for other in [
            json!({"device": "desk", "device_name": "Desk"}),
            json!({"device": "Desk"}),
            json!({"device": null}),
        ] {
            let (home, mut store) = marked();
            store.update(&patch(json!({"input": other}))).unwrap();
            assert!(!store.active().input.device_name_shared, "{other}");
            assert!(!home.text().contains("shared"), "{}", home.text());
        }
        // Nobody can know better than the app.
        for value in [json!(false), json!(null)] {
            for mut input in [
                json!({}),
                json!({"device": "box-2"}),
                json!({"device": "box-1"}),
            ] {
                let (home, mut store) = marked();
                store
                    .update(&patch(json!({"input": {"device_name": "Stage box"}})))
                    .unwrap();
                input["device_name"] = "Stage box".into();
                input["device_name_shared"] = value.clone();
                let change = store.update(&patch(json!({"input": input}))).unwrap();
                assert!(store.active().input.device_name_shared, "{input}");
                assert!(change.warnings.contains(&MARK_STAYS.to_owned()));
                assert!(home.text().contains("device_name_shared = true"));
                assert_eq!(opens(&store, &["box-3"]), None);
            }
        }
        let (_home, mut store) = marked();
        let wrong = json!({"input": {"device_name_shared": "no"}});
        store.update(&patch(wrong)).unwrap_err();
        let desk = json!({"device": "desk", "device_name": "Desk", "device_name_shared": false});
        let change = store.update(&patch(json!({"input": desk}))).unwrap();
        assert!(!store.active().input.device_name_shared);
        assert!(!change.warnings.contains(&MARK_STAYS.to_owned()));
        // Without a device the rule starts afresh.
        let (_home, mut store) = marked();
        store
            .update(&patch(json!({"input": {"device": null}})))
            .unwrap();
        choose(&mut store, "box-2");
        assert_eq!(opens(&store, &["box-3"]).as_deref(), Some("box-3"));
    }

    /// An id whose device nobody could see, so its name is not known at the choice.
    #[test]
    fn the_mark_comes_back_when_the_name_of_the_new_input_is_known() {
        type See = fn(&mut ConfigStore) -> Option<ConfigChange>;
        let ways: [See; 2] = [
            |store| store.saw_inputs(&connected(&["box-2"])).unwrap(),
            |store| store.remember_device("box-2", "Stage box", false).unwrap(),
        ];
        for see in ways {
            let home = home(None);
            let mut store = ConfigStore::open(&home.paths);
            choose(&mut store, "box-1");
            store.saw_inputs(&connected(&["box-1", "box-2"])).unwrap();
            store
                .update(&patch(json!({"input": {"device": "box-2"}})))
                .unwrap();
            assert!(!store.active().input.device_name_shared);
            let change = see(&mut store).unwrap();
            assert!(change.applied && change.effects.is_empty());
            assert_eq!(opens(&store, &["box-1"]), None);
            assert_eq!(opens(&store, &["box-1", "box-2"]).as_deref(), Some("box-2"));
        }
    }

    /// The knowledge must not depend on a file that cannot be written.
    #[test]
    fn a_shared_name_that_cannot_be_saved_counts_in_memory_until_it_can() {
        let two = connected(&["box-1", "box-2"]);
        let in_memory = |store: &ConfigStore| {
            let request = CaptureRequest::from_config(store.active()).unwrap();
            assert!(request.device_name_shared);
        };
        let start = || {
            let home = home(Some("# mine\n[input]\nauto_start = false\n"));
            let mut store = ConfigStore::open(&home.paths);
            choose(&mut store, "box-1");
            (home, store)
        };
        // Broken by hand, and repaired by hand.
        let (home, mut store) = start();
        let good = home.text();
        let broken = format!("{good}\n[broken\n");
        home.write(&broken);
        assert!(matches!(store.reload(), ReloadOutcome::Invalid(_)));
        let change = store.saw_inputs(&two).unwrap().unwrap();
        assert_eq!(change.changed, ["input.device_name_shared"]);
        assert!(change.applied && change.effects.is_empty() && change.backup.is_none());
        assert_eq!(store.saw_inputs(&two).unwrap(), None);
        in_memory(&store);
        assert_eq!(home.text(), broken, "never written over");
        // Also when the app starts again before somebody repairs it.
        in_memory(&ConfigStore::open(&home.paths));
        store.reload();
        in_memory(&store);
        home.write(&good);
        assert_eq!(store.reload(), ReloadOutcome::IssuesCleared);
        in_memory(&store);
        let text = home.text();
        assert!(
            text.contains("device_name_shared = true") && text.contains("# mine"),
            "{text}"
        );
        assert_eq!(opens(&store, &["box-2"]), None);

        // Restored with the button.
        let (home, mut store) = start();
        home.write(&broken);
        store.reload();
        store.saw_inputs(&two).unwrap().unwrap();
        store.restore_file().unwrap();
        let text = home.text();
        assert!(
            text.contains("device_name_shared = true") && text.contains("# mine"),
            "{text}"
        );

        // The file cannot be replaced: a folder is in its place.
        let (home, mut store) = start();
        let good = home.text();
        let file = home.paths.config_file();
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        store.remember_device("box-1", "Stage box", true).unwrap();
        in_memory(&store);
        fs::remove_dir(&file).unwrap();
        home.write(&good);
        // The next change that is asked for writes it too.
        store
            .update(&patch(json!({"input": {"auto_start": true}})))
            .unwrap();
        in_memory(&store);
        assert_eq!(opens(&store, &["box-2"]), None);
        assert!(home.text().contains("device_name_shared = true"));
    }

    /// The disk was full while the two inputs were seen, and nobody changes a setting afterwards.
    #[test]
    fn a_mark_that_could_not_be_saved_is_saved_by_itself_later() {
        type Again = fn(&mut ConfigStore);
        let ways: [Again; 3] = [
            |store| assert_eq!(store.saw_inputs(&connected(&["box-2"])).unwrap(), None),
            |store| {
                let opened = store.remember_device("box-1", "Stage box", true);
                assert_eq!(opened.unwrap(), None);
            },
            // The input is not there, and the capture waits for it.
            |store| {
                let waits = store.remember_device("box-1", "Stage box", false);
                assert_eq!(waits.unwrap(), None);
            },
        ];
        for again in ways {
            let home = home(Some("# mine\n[input]\nauto_start = false\n"));
            let mut store = ConfigStore::open(&home.paths);
            choose(&mut store, "box-1");
            let (good, active) = (home.text(), store.active().clone());
            // A folder in the place of a file cannot be replaced.
            let files = [home.paths.config_file(), home.paths.last_good_config_file()];
            for file in &files {
                fs::remove_file(file).unwrap();
                fs::create_dir(file).unwrap();
            }
            store
                .saw_inputs(&connected(&["box-1", "box-2"]))
                .unwrap()
                .unwrap();
            let entries = || fs::read_dir(&home.paths.config_dir).unwrap().count();
            let before = entries();
            for _ in 0..3 {
                again(&mut store);
            }
            assert_eq!(entries(), before, "no copy and no leftover");
            assert!(store.active().input.device_name_shared);

            for file in &files {
                fs::remove_dir(file).unwrap();
                fs::write(file, &good).unwrap();
            }
            again(&mut store);
            let text = home.text();
            assert!(
                text.contains("device_name_shared = true") && text.contains("# mine"),
                "{text}"
            );
            assert_eq!(opens(&store, &["box-2"]), None);
            // The copy from before is there, once, and nothing else changed.
            assert_eq!(entries(), before + 1);
            again(&mut store);
            assert_eq!(store.reload(), ReloadOutcome::IssuesCleared);
            assert_eq!(store.reload(), ReloadOutcome::Unchanged);
            assert_eq!(entries(), before + 1);
            let mut expected = Config::clone(&active);
            expected.input.device_name_shared = true;
            assert_eq!(**store.active(), expected);
        }
    }

    /// The app can read `config.toml`, but not write it. Root can write everywhere, so root skips this.
    #[test]
    fn a_file_that_can_only_be_read_gets_the_mark_once_it_can_be_written() {
        let home = home(None);
        let mut store = ConfigStore::open(&home.paths);
        choose(&mut store, "box-1");
        let other = tempfile::tempdir().unwrap();
        let real = other.path().join("real.toml");
        fs::rename(home.paths.config_file(), &real).unwrap();
        symlink(&real, home.paths.config_file()).unwrap();
        let allow = |mode| {
            fs::set_permissions(other.path(), fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o555);
        if tempfile::tempfile_in(other.path()).is_ok() {
            allow(0o755);
            println!("skipped: this user can write everywhere");
            return;
        }
        let two = connected(&["box-1", "box-2"]);
        store.saw_inputs(&two).unwrap().unwrap();
        // Also when the app starts again meanwhile.
        for restarts in [false, true] {
            if restarts {
                store = ConfigStore::open(&home.paths);
            }
            let entries = || fs::read_dir(&home.paths.config_dir).unwrap().count();
            for n in 0..3 {
                // A change of something else in between, which cannot be saved either.
                let sensitivity = patch(json!({"vad": {"sensitivity": 40 + n}}));
                store.update(&sensitivity).unwrap_err();
                let copies = entries();
                store.saw_inputs(&two).unwrap();
                assert_eq!(entries(), copies, "no copy and no leftover");
            }
            assert!(!home.text().contains("shared"));
            assert!(store.active().input.device_name_shared);
        }
        allow(0o755);
        store.saw_inputs(&two).unwrap();
        assert!(home.text().contains("device_name_shared = true"));
        assert_eq!(opens(&store, &["box-2"]), None);
    }

    /// `config.toml` stays broken, and only the copy can be written again.
    #[test]
    fn a_mark_that_could_not_be_saved_goes_into_the_copy_of_a_broken_file() {
        let home = home(None);
        let mut store = ConfigStore::open(&home.paths);
        choose(&mut store, "box-1");
        let (copy, good) = (home.paths.last_good_config_file(), home.last_good());
        home.write("[broken\n");
        store.reload();
        fs::remove_file(&copy).unwrap();
        fs::create_dir(&copy).unwrap();
        let two = connected(&["box-1", "box-2"]);
        store.saw_inputs(&two).unwrap().unwrap();
        fs::remove_dir(&copy).unwrap();
        fs::write(&copy, good).unwrap();
        store.saw_inputs(&two).unwrap();
        assert_eq!(home.text(), "[broken\n", "never written over");
        assert!(home.last_good().contains("device_name_shared = true"));
        assert_eq!(opens(&store, &["box-2"]), None);
        // An edit by hand that the app has not read yet stays as it is.
        let other = "[input]\ndevice = \"desk\"\ndevice_name = \"Desk\"\n";
        home.write(other);
        store.saw_inputs(&two).unwrap();
        assert_eq!(home.text(), other);
        store.reload();
        assert_eq!(home.text(), other);
        assert!(!store.active().input.device_name_shared);
    }

    fn marked_store() -> (Home, ConfigStore) {
        let home = home(None);
        let mut store = ConfigStore::open(&home.paths);
        choose(&mut store, "box-1");
        store
            .saw_inputs(&connected(&["box-1", "box-2"]))
            .unwrap()
            .unwrap();
        (home, store)
    }

    /// Otherwise the mark would be about a name that nobody saw, and go with the next choice.
    #[test]
    fn a_marked_name_is_not_changed_while_the_device_stays() {
        for input in [
            json!({"device_name": "My box"}),
            json!({"device_name": null}),
            json!({"device": "box-1", "device_name": "My box"}),
        ] {
            for by_hand in [false, true] {
                let (home, mut store) = marked_store();
                if by_hand {
                    let mut target = document::raw_value(&home.text());
                    merge_patch(&mut target, &json!({ "input": input }));
                    let edited = from_value(target).unwrap();
                    home.write(&render_toml(&edited));
                    store.reload();
                } else {
                    let change = store.update(&patch(json!({ "input": input }))).unwrap();
                    assert!(!change.applied && change.changed.is_empty());
                    let says = |w: &String| w.contains("\"Stage box\"");
                    assert!(change.warnings.iter().any(says), "{:?}", change.warnings);
                }
                let name = store.active().input.device_name.as_deref();
                assert_eq!(name, Some("Stage box"), "{input}");
                assert!(home.text().contains("device_name = \"Stage box\""));
                choose(&mut store, "box-2");
                assert_eq!(opens(&store, &["box-1"]), None, "{input}");
            }
        }
        // The app itself read a new name from the device.
        let (_home, mut store) = marked_store();
        store.remember_device("box-1", "Left box", false).unwrap();
        let name = store.active().input.device_name.as_deref();
        assert_eq!(name, Some("Left box"));
        // Without the mark the name can be changed as before.
        let home = home(None);
        let mut store = ConfigStore::open(&home.paths);
        choose(&mut store, "box-1");
        let other = patch(json!({"input": {"device_name": "My box"}}));
        assert!(store.update(&other).unwrap().applied);
    }

    #[test]
    fn a_name_typed_by_hand_with_another_device_does_not_take_the_mark_away() {
        for app_runs in [true, false] {
            for (name, stays) in [(" stage BOX", true), ("Box right", false)] {
                let (home, mut store) = marked_store();
                home.write(&format!(
                    "[input]\ndevice = \"box-2\"\ndevice_name = \"{name}\"\n"
                ));
                if app_runs {
                    store.reload();
                } else {
                    store = ConfigStore::open(&home.paths);
                }
                assert_eq!(store.active().input.device_name_shared, stays, "{name}");
                assert_eq!(store.wants_inputs(), !stays);
                // The device list has the real name.
                store.saw_inputs(&connected(&["box-2"])).unwrap();
                assert!(!store.wants_inputs());
                let found = store.active().input.device_name.as_deref();
                assert_eq!(found, Some("Stage box"));
                assert_eq!(opens(&store, &["box-1"]), None);
            }
        }
        // An input that really has another name, seen in a list or by the capture.
        for by_capture in [false, true] {
            let (home, mut store) = marked_store();
            home.write("[input]\ndevice = \"desk\"\ndevice_name = \"desk\"\n");
            store.reload();
            assert!(!store.active().input.device_name_shared && store.wants_inputs());
            if by_capture {
                store.remember_device("desk", "desk", false).unwrap();
            } else {
                store.saw_inputs(&connected(&["box-1", "desk"])).unwrap();
            }
            assert!(!store.active().input.device_name_shared && !store.wants_inputs());
            choose(&mut store, "box-2");
            assert_eq!(opens(&store, &["box-1"]).as_deref(), Some("box-1"));
        }
    }

    /// An agent changes a setting before the app has read the edit.
    #[test]
    fn a_change_right_after_an_edit_by_hand_follows_the_rule_for_the_edit() {
        let sensitivity = patch(json!({"vad": {"sensitivity": 57}}));
        let (home, mut store) = marked_store();
        home.write(&home.text().replace("box-1", "desk"));
        store.update(&sensitivity).unwrap();
        let input = &store.active().input;
        assert_eq!(input.device.as_deref(), Some("desk"));
        assert_eq!(
            (&input.device_name, input.device_name_shared),
            (&None, false)
        );
        assert!(!home.text().contains("Stage box") && !home.text().contains("shared"));
        assert_eq!(store.reload(), ReloadOutcome::Unchanged);
        // It was the other one with this name.
        let (home, mut store) = marked_store();
        home.write(&home.text().replace("box-1", "box-2"));
        store.update(&sensitivity).unwrap();
        store.saw_inputs(&connected(&["box-2"])).unwrap();
        assert_eq!(opens(&store, &["box-1"]), None);
        assert_eq!(opens(&store, &["box-2"]).as_deref(), Some("box-2"));
    }

    /// The guide says that a copy can be copied back.
    #[test]
    fn an_older_copy_of_the_file_does_not_take_the_mark_away() {
        for app_runs in [true, false] {
            let home = home(None);
            let mut store = ConfigStore::open(&home.paths);
            choose(&mut store, "box-1");
            let older = home.text();
            store.saw_inputs(&connected(&["box-1", "box-2"])).unwrap();
            home.write(&older);
            if app_runs {
                store.reload();
            } else {
                store = ConfigStore::open(&home.paths);
            }
            assert_eq!(opens(&store, &["box-2"]), None);
            assert!(home.text().contains("device_name_shared = true"));
        }
    }

    #[test]
    fn an_input_that_was_chosen_by_a_shared_name_is_not_replaced_by_the_one_that_is_left() {
        let home = home(Some("[input]\ndevice = \"Stage box\"\n"));
        let mut store = ConfigStore::open(&home.paths);
        assert_eq!(opens(&store, &["box-1"]).as_deref(), Some("box-1"));
        store
            .saw_inputs(&connected(&["box-1", "box-2"]))
            .unwrap()
            .unwrap();
        assert_eq!(store.active().input.device_name, None);
        assert_eq!(opens(&store, &["box-1"]), None);
    }

    #[test]
    fn an_edit_by_hand_follows_the_same_rule_as_a_choice() {
        let marked = |device: &str| {
            format!(
                "[input]\ndevice = \"{device}\"\ndevice_name = \"Stage box\"\ndevice_name_shared = true\n"
            )
        };
        let home = home(Some(&marked("box-1")));
        let mut store = ConfigStore::open(&home.paths);
        assert!(store.active().input.device_name_shared);
        home.write(&marked("box-2"));
        store.reload();
        assert_eq!(home.text().trim(), "[input]\ndevice = \"box-2\"");
        home.write(&marked("box-2"));
        store = ConfigStore::open(&home.paths);
        home.write(&marked("box-3"));
        store = ConfigStore::open(store.paths());
        assert_eq!(home.text().trim(), "[input]\ndevice = \"box-3\"");
        assert!(!store.active().input.device_name_shared);
        // It has the same name, so the mark comes back.
        store.remember_device("box-3", "Stage box", false).unwrap();
        assert_eq!(opens(&store, &["box-1"]), None);
        // The name in place of the id.
        for app_runs in [true, false] {
            home.write(&marked("Stage box"));
            if app_runs {
                store.reload();
            } else {
                store = ConfigStore::open(&home.paths);
            }
            assert_eq!(opens(&store, &["box-1"]), None);
        }
        home.write(
            "[input]\ndevice = \"desk\"\ndevice_name = \"Desk\"\ndevice_name_shared = true\n",
        );
        store.reload();
        assert!(!store.active().input.device_name_shared);
    }

    #[test]
    fn set_input_explains_what_is_missing() {
        let home = home(Some("[[channels]]\nindex = 1\nname = \"SM\"\n"));
        let mut store = ConfigStore::open(&home.paths);
        let mut request = SetInput {
            channels: vec![channel(3, None), channel(2, Some("sm"))],
            ..Default::default()
        };
        assert_eq!(
            issues(store.set_input(&request)),
            (
                ErrorCode::InvalidConfig,
                vec!["channels[2].name".into(), "channels[1].name".into()]
            )
        );
        request.channels = vec![channel(3, Some("A")), channel(3, Some("B"))];
        assert_eq!(issues(store.set_input(&request)).1, ["channels[1].index"]);
        assert!(!store.set_input(&SetInput::default()).unwrap().applied);
    }

    #[test]
    fn atomic_writes_keep_links_and_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let (real, link) = (dir.path().join("real.toml"), dir.path().join("link.toml"));
        symlink("real.toml", &link).unwrap();
        for text in ["one", "two"] {
            atomic_write(&link, text.as_bytes()).unwrap();
            assert_eq!(fs::read_to_string(&real).unwrap(), text);
            assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        }
        let mode = fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        let circle = dir.path().join("circle");
        symlink("circle", &circle).unwrap();
        assert!(atomic_write(&circle, b"x").is_err());
    }
}
