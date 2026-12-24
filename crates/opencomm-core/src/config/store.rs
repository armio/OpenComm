//! `config.toml` on disk.

use super::{
    ChannelConfig, Config, ConfigEffect, ConfigIssue, document, from_value, json_schema,
    merge_patch, parse_toml, render_toml, warnings,
};
use crate::{
    api::{ApiError, ErrorCode, SetInput, UpdateConfig},
    paths::AppPaths,
};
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
/// - `replace_invalid_file` first copies the broken file to `config.toml.bak`.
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
        Ok(text) => parse_toml(text).map(|config| (text.to_owned(), config)),
        Err(error) => {
            let before = &bytes[..error.valid_up_to()];
            let line = before.iter().filter(|byte| **byte == b'\n').count() + 1;
            let mut issue = ConfigIssue::new(".", "the file is not UTF-8 text");
            issue.line = u32::try_from(line).ok();
            Err(vec![issue])
        }
    };
    match result {
        Ok((text, config)) => Disk::Valid {
            text,
            config: Box::new(config),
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
    pub fn open(paths: &AppPaths) -> Self {
        if let Err(error) = fs::create_dir_all(&paths.config_dir) {
            tracing::error!(%error, folder = %paths.config_dir.display(), "cannot create the config folder");
        }
        write_if_changed(
            &paths.config_schema_file(),
            &format!("{:#}\n", json_schema()),
        );
        let (active, issues) = match read_disk(&paths.config_file()) {
            Disk::Valid { text, config } => {
                write_if_changed(&paths.last_good_config_file(), &text);
                (*config, Vec::new())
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
                    _ => Config::default(),
                };
                (config, issues)
            }
        };
        Self {
            paths: paths.clone(),
            active: Arc::new(active),
            issues,
        }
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
        let (text, config) = match read_disk(&self.paths.config_file()) {
            Disk::Valid { text, config } => (text, *config),
            Disk::Invalid { issues, .. } => {
                self.issues = issues;
                return ReloadOutcome::Invalid(self.issues.clone());
            }
            Disk::Missing => {
                self.issues = vec![ConfigIssue::new(
                    ".",
                    "the file is missing; the last configuration stays active",
                )];
                return ReloadOutcome::Invalid(self.issues.clone());
            }
        };
        write_if_changed(&self.paths.last_good_config_file(), &text);
        let had_issues = !std::mem::take(&mut self.issues).is_empty();
        if config != *self.active {
            let mut change = self.change_to(config);
            change.applied = true;
            self.active = change.new.clone();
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

    /// Turns the request into a patch of `input.device` and `channels` and applies it. A new channel
    /// without a name is `invalid_config` at `channels[i].name`. The channels stay sorted by index.
    /// `remove` comes first, so a channel in both lists is replaced by a new one.
    pub fn set_input(&mut self, input: &SetInput) -> Result<ConfigChange, ConfigStoreError> {
        let base = self.base(false)?;
        let mut patch = Map::new();
        if let Some(device) = &input.device {
            patch.insert("input".into(), json!({ "device": device }));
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
        match read_disk(&self.paths.config_file()) {
            Disk::Valid { text, config } => Ok(Base {
                text,
                config: *config,
                must_write: false,
                broken: None,
            }),
            Disk::Invalid { issues, .. } if !replace_invalid => {
                self.issues = issues.clone();
                Err(ConfigStoreError::Invalid {
                    code: ErrorCode::ConfigFileInvalid,
                    issues,
                })
            }
            disk => Ok(Base {
                text: render_toml(&self.active),
                config: Config::clone(&self.active),
                must_write: true,
                broken: match disk {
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
        let mut target = document::raw_value(&base.text);
        merge_patch(&mut target, &Value::Object(patch));
        let want = from_value(target.clone()).map_err(invalid)?;

        let mut change = self.change_to(want);
        let write = base.must_write || base.config != *change.new;
        change.applied = !dry_run && (write || !change.changed.is_empty());
        if !change.applied {
            return Ok(change);
        }
        let mut text = base.text;
        if write {
            if let Value::Object(target) = &target {
                text = document::edit_toml(&text, target, &change.new);
            }
            if let Some(broken) = &base.broken {
                let backup = self.paths.config_file().with_extension("toml.bak");
                atomic_write(&backup, broken).map_err(io_error("cannot write", &backup))?;
            }
            let path = self.paths.config_file();
            atomic_write(&path, text.as_bytes()).map_err(io_error("cannot write", &path))?;
        }
        write_if_changed(&self.paths.last_good_config_file(), &text);
        self.active = change.new.clone();
        self.issues.clear();
        Ok(change)
    }

    /// The difference to the active configuration, not applied.
    fn change_to(&self, new: Config) -> ConfigChange {
        let mut changed = Vec::new();
        difference(&self.active.to_value(), &new.to_value(), "", &mut changed);
        changed.sort();
        let is_changed = |paths: &[&str]| changed.iter().any(|path| paths.contains(&path.as_str()));
        let effects = [
            (ConfigEffect::CaptureRestart, &["input.device"][..]),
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
        }
    }
}

struct Base {
    text: String,
    config: Config,
    /// The file is missing or gets replaced, so it is written also without a change.
    must_write: bool,
    /// Content of the invalid file, for the backup.
    broken: Option<Vec<u8>>,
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
    use crate::{api::ChannelPatch, model::ChannelIndex};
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
        assert!(store.update(&update).unwrap().applied);
        assert!(store.issues().is_empty());
        let config = parse_toml(&home.text()).unwrap();
        assert_eq!((config.vad.sensitivity, config.alerts.muted), (40, true));
        let backup = home.paths.config_dir.join("config.toml.bak");
        assert_eq!(fs::read_to_string(backup).unwrap(), broken);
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
