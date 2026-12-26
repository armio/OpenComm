//! Validation, warnings, migrations, and the step from an untyped document to a [`Config`].

use super::{
    CONFIG_VERSION, ChannelConfig, Config, ConfigIssue, MAX_ALIASES, MAX_CHANNEL_NAME_CHARS,
    MAX_KEYWORD_CHARS, MAX_KEYWORDS, MAX_VOCABULARY, McpAccess,
};
use crate::{MAX_CHANNELS, text};
use serde_json::{Map, Value, json};
use std::{collections::HashSet, fmt::Write};

/// Limits of a number. `[]` stands for any position in an array.
struct Range {
    path: &'static str,
    min: f64,
    max: f64,
    whole: bool,
    unit: &'static str,
}

const fn range(path: &'static str, min: f64, max: f64, unit: &'static str) -> Range {
    Range {
        path,
        min,
        max,
        whole: false,
        unit,
    }
}

const fn whole(path: &'static str, min: f64, max: f64, unit: &'static str) -> Range {
    Range {
        whole: true,
        ..range(path, min, max, unit)
    }
}

/// Must agree with the `schemars` ranges of the fields; a test compares them.
const RANGES: &[Range] = &[
    whole(
        "channels[].index",
        1.0,
        MAX_CHANNELS as f64,
        " (1-based input number)",
    ),
    range("channels[].gate_dbfs", -100.0, -10.0, " dBFS"),
    whole("transcription.threads", 1.0, 16.0, ""),
    whole("transcription.max_wait_s", 3.0, 120.0, " s"),
    whole("vad.sensitivity", 0.0, 100.0, ""),
    range("vad.advanced.open_threshold", 0.05, 0.99, ""),
    range("vad.advanced.close_threshold", 0.01, 0.99, ""),
    whole("vad.advanced.min_speech_ms", 32.0, 1000.0, " ms"),
    whole("vad.advanced.pre_roll_ms", 0.0, 1000.0, " ms"),
    whole("vad.advanced.post_roll_ms", 0.0, 1000.0, " ms"),
    whole("vad.advanced.close_silence_ms", 100.0, 5000.0, " ms"),
    whole("vad.advanced.max_segment_ms", 2000.0, 29000.0, " ms"),
    range("vad.advanced.min_snr_db", 0.0, 30.0, " dB"),
    range("alerts.sound.volume", 0.0, 1.0, ""),
    range("ui.font_scale", 0.5, 4.0, ""),
    whole("mcp.port", 1024.0, 65535.0, ""),
];

impl Range {
    /// `None` when the value is fine. NaN and infinity arrive here as null, because JSON has none.
    fn problem(&self, value: &Value) -> Option<String> {
        let Self { min, max, unit, .. } = self;
        let kind = if self.whole { "whole number" } else { "number" };
        match value.as_f64() {
            Some(number) if self.whole && number.fract() != 0.0 => Some(format!(
                "must be a {kind} from {min} to {max}{unit}, got {number}"
            )),
            Some(number) if number >= *min && number <= *max => {
                // 50.0 is the right amount, but not a type that a whole number accepts.
                (self.whole && value.is_f64())
                    .then(|| format!("must be written without decimals: {number}"))
            }
            Some(number) => Some(format!("must be {min} to {max}{unit}, got {number}")),
            None if value.is_null() => Some(format!("must be a {kind} from {min} to {max}{unit}")),
            None => Some(format!(
                "must be a {kind} from {min} to {max}{unit}, got {value}"
            )),
        }
    }
}

/// What is wrong with a keyword or an alias. Settings fields use it too, before they save.
pub fn keyword_problem(text: &str) -> Option<String> {
    let length = text.chars().count();
    if length > MAX_KEYWORD_CHARS {
        Some(format!(
            "must have at most {MAX_KEYWORD_CHARS} characters, got {length}"
        ))
    } else if text::normalize(text).is_empty() {
        Some("must contain a letter or a digit".to_owned())
    } else {
        None
    }
}

/// Takes out of an untyped document what is above [`MAX_ALIASES`] and [`MAX_KEYWORD_CHARS`], and names it.
/// Without its word, a keyword goes on with its first alias. The paths are those before.
pub(super) fn leave_out(document: &mut Value) -> Vec<ConfigIssue> {
    let mut unused = Vec::new();
    let is_long = |text: &str| text.chars().count() > MAX_KEYWORD_CHARS;
    let keywords = document
        .get_mut("alerts")
        .and_then(|a| a.get_mut("keywords"));
    let Some(keywords) = keywords.and_then(Value::as_array_mut) else {
        return unused;
    };
    let mut i = 0;
    keywords.retain_mut(|keyword| {
        let path = format!("alerts.keywords[{i}]");
        i += 1;
        let mut note = |path: String, message: String| unused.push(ConfigIssue::new(path, message));
        let quoted = |text: &str| format!("{:?}", text::truncate(text, 30));
        let aliases = keyword.get_mut("aliases").and_then(Value::as_array_mut);
        let mut first = None;
        if let Some(aliases) = aliases {
            let mut j = 0;
            aliases.retain(|alias| {
                let long = alias.as_str().filter(|alias| is_long(alias));
                if let Some(alias) = long {
                    let name = quoted(alias);
                    note(
                        format!("{path}.aliases[{j}]"),
                        format!("not used: {name} has more than {MAX_KEYWORD_CHARS} characters"),
                    );
                }
                j += 1;
                long.is_none()
            });
            let count = aliases.len();
            if count > MAX_ALIASES {
                let names = aliases
                    .drain(MAX_ALIASES..)
                    .filter_map(|alias| alias.as_str().map(quoted));
                let names = names.collect::<Vec<_>>().join(", ");
                note(
                    format!("{path}.aliases"),
                    format!("only the first {MAX_ALIASES} of {count} are used; not used: {names}"),
                );
            }
            first = aliases.first().and_then(Value::as_str).map(str::to_owned);
        }
        let word = keyword.get("word").unwrap_or(keyword).as_str();
        let Some(word) = word.filter(|word| is_long(word)).map(quoted) else {
            return true;
        };
        let long = format!("not used: {word} has more than {MAX_KEYWORD_CHARS} characters");
        match (keyword.as_object_mut(), first) {
            (Some(table), Some(first)) => {
                if let Some(aliases) = table.get_mut("aliases").and_then(Value::as_array_mut) {
                    aliases.remove(0);
                }
                note(path, format!("{long}; the keyword is now {first:?}"));
                table.insert("word".into(), first.into());
                true
            }
            _ => {
                note(path, long);
                false
            }
        }
    });
    unused
}

/// Whether [`leave_out`] solves this problem.
pub(super) fn is_left_out(issue: &ConfigIssue) -> bool {
    issue.path.starts_with("alerts.keywords[") && issue.message.contains("at most")
}

/// Checks everything that the types cannot express, and returns every problem, not only the first.
///
/// - `channels`: at most [`MAX_CHANNELS`]; no index twice; names 1 to [`MAX_CHANNEL_NAME_CHARS`]
///   characters on one line after trimming and unique without regard to case; `color` like
///   `#RRGGBB`; `gate_dbfs` -100 to -10
/// - numbers inside the ranges of their schema; `close_threshold` not above `open_threshold`
///   (compared after both defaults are applied); NaN and infinity are errors
/// - `input.device`, `input.device_name`, `alerts.sound.device` and `transcription.model` not blank when set. Whether a
///   device is connected or a model is known is not checked here
/// - at most [`MAX_KEYWORDS`] keywords with at most [`MAX_ALIASES`] aliases each; every word and
///   alias has a letter or a digit and at most [`MAX_KEYWORD_CHARS`] characters; at most [`MAX_VOCABULARY`] entries in the vocabulary, none blank, each on one line
/// - `logging.formats` without duplicates
pub fn validate(config: &Config) -> Vec<ConfigIssue> {
    let mut issues = Vec::new();
    if config.version != CONFIG_VERSION {
        issues.push(ConfigIssue::new(
            "version",
            format!("must be {CONFIG_VERSION}, got {}", config.version),
        ));
    }
    check_channels(&config.channels, &mut issues);
    check_ranges(config, &mut issues);

    let mut bad = |path: String, message: String| issues.push(ConfigIssue::new(path, message));

    let (open, close) = config.vad.thresholds();
    if close > open {
        let key = if config.vad.advanced.close_threshold.is_some() {
            "close_threshold"
        } else {
            "open_threshold"
        };
        bad(
            format!("vad.advanced.{key}"),
            format!(
                "the close threshold ({close:.2}) must not be above the open threshold ({open:.2})"
            ),
        );
    }

    if config.input.device.as_deref().is_some_and(is_blank) {
        bad(
            "input.device".into(),
            "must not be empty; remove the key to unset it".into(),
        );
    }
    if config.input.device_name.as_deref().is_some_and(is_blank) {
        bad(
            "input.device_name".into(),
            "must not be empty; remove the key to unset it".into(),
        );
    }
    if is_blank(&config.alerts.sound.device) {
        bad(
            "alerts.sound.device".into(),
            "must not be empty; \"auto\" means the internal speakers".into(),
        );
    }
    if is_blank(&config.transcription.model) {
        bad("transcription.model".into(), "must not be empty".into());
    }

    let keywords = &config.alerts.keywords;
    if keywords.len() > MAX_KEYWORDS {
        bad(
            "alerts.keywords".into(),
            format!("at most {MAX_KEYWORDS} keywords, got {}", keywords.len()),
        );
    }
    for (i, keyword) in keywords.iter().enumerate() {
        let path = format!("alerts.keywords[{i}]");
        let count = keyword.aliases.len();
        if count > MAX_ALIASES {
            bad(
                format!("{path}.aliases"),
                format!("at most {MAX_ALIASES} aliases, got {count}"),
            );
        }
        if let Some(problem) = keyword_problem(&keyword.word) {
            bad(path.clone(), problem);
        }
        for (j, alias) in keyword.aliases.iter().enumerate() {
            if let Some(problem) = keyword_problem(alias) {
                bad(format!("{path}.aliases[{j}]"), problem);
            }
        }
    }

    let vocabulary = &config.transcription.vocabulary;
    if vocabulary.len() > MAX_VOCABULARY {
        bad(
            "transcription.vocabulary".into(),
            format!("at most {MAX_VOCABULARY} entries, got {}", vocabulary.len()),
        );
    }
    for (i, entry) in vocabulary.iter().enumerate() {
        let path = format!("transcription.vocabulary[{i}]");
        if is_blank(entry) {
            bad(path, "must not be empty".into());
        } else if entry.contains(char::is_control) {
            bad(path, "must be one line of text".into());
        }
    }

    let formats = &config.logging.formats;
    for (i, format) in formats.iter().enumerate() {
        if formats[..i].contains(format) {
            bad(format!("logging.formats[{i}]"), "is listed twice".into());
        }
    }
    issues
}

fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

fn check_channels(channels: &[ChannelConfig], issues: &mut Vec<ConfigIssue>) {
    if channels.len() > usize::from(MAX_CHANNELS) {
        issues.push(ConfigIssue::new(
            "channels",
            format!("at most {MAX_CHANNELS} channels, got {}", channels.len()),
        ));
    }
    let (mut indexes, mut names) = (HashSet::new(), HashSet::new());
    for (i, channel) in channels.iter().enumerate() {
        let mut bad = |key: &str, message: String| {
            issues.push(ConfigIssue::new(format!("channels[{i}].{key}"), message));
        };
        if !indexes.insert(channel.index) {
            bad("index", format!("input {} is listed twice", channel.index));
        }
        let name = channel.name.trim();
        let length = name.chars().count();
        if length == 0 || length > MAX_CHANNEL_NAME_CHARS {
            bad(
                "name",
                format!("must be 1 to {MAX_CHANNEL_NAME_CHARS} characters, got {length}"),
            );
        } else if name.contains(char::is_control) {
            bad("name", "must be one line of text".into());
        } else if !names.insert(name.to_lowercase()) {
            bad(
                "name",
                format!("{name:?} is used by another channel; names must be unique"),
            );
        }
        if let Some(color) = &channel.color
            && !color
                .strip_prefix('#')
                .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            bad(
                "color",
                format!("must look like \"#RRGGBB\", got {color:?}"),
            );
        }
    }
}

fn check_ranges(config: &Config, issues: &mut Vec<ConfigIssue>) {
    let document = config.to_value();
    for range in RANGES {
        match range.path.split_once("[].") {
            Some((array, key)) => {
                let items = document[array].as_array();
                for (i, item) in items.into_iter().flatten().enumerate() {
                    if let Some(problem) = item.get(key).and_then(|v| range.problem(v)) {
                        issues.push(ConfigIssue::new(format!("{array}[{i}].{key}"), problem));
                    }
                }
            }
            None => {
                let value = range
                    .path
                    .split('.')
                    .try_fold(&document, |value, key| value.get(key));
                if let Some(problem) = value.and_then(|v| range.problem(v)) {
                    issues.push(ConfigIssue::new(range.path, problem));
                }
            }
        }
    }
}

/// Things that are valid but probably not wanted: no input device, no enabled channel, sensitivity
/// below 25, HTTP without a token, read-only access, sound enabled while alerts are muted.
pub fn warnings(config: &Config) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut warn = |condition: bool, text: &str| {
        if condition {
            warnings.push(text.to_owned());
        }
    };
    warn(
        config.input.device.is_none(),
        "input.device is not set: capture cannot start",
    );
    warn(
        config.enabled_channels().next().is_none(),
        "no channel is enabled: nothing will be transcribed",
    );
    warn(
        config.vad.sensitivity < 25,
        "vad.sensitivity is below 25: real messages will be missed",
    );
    warn(
        config.mcp.enabled && !config.mcp.require_token,
        "mcp.require_token is false: any program on this computer can control OpenComm over HTTP",
    );
    warn(
        config.mcp.access == McpAccess::ReadOnly,
        "mcp.access is read_only: agents cannot change anything until a person edits config.toml \
         or uses the command line",
    );
    warn(
        config.alerts.sound.enabled && config.alerts.muted,
        "alerts.muted is true: the alert sound will not play",
    );
    warnings
}

/// Untyped document to validated configuration. Files and patches both go through here, so both
/// give the same errors. Runs the migrations, refuses a newer `version`, and names the path of
/// every type error and unknown key. Channel names are trimmed.
pub fn from_value(value: Value) -> Result<Config, Vec<ConfigIssue>> {
    read(value, Vec::new())
}

/// `issues` holds what the parser already found in the document.
pub(super) fn read(
    mut value: Value,
    mut issues: Vec<ConfigIssue>,
) -> Result<Config, Vec<ConfigIssue>> {
    migrate(&mut value, MIGRATIONS).map_err(|issue| vec![issue])?;
    if !value.is_object() {
        return Err(vec![ConfigIssue::new(".", "must be a table")]);
    }
    check_tables(&mut value, &mut issues);
    let Some(mut config) = deserialize(value, &mut issues) else {
        return Err(issues);
    };
    for channel in &mut config.channels {
        channel.name = channel.name.trim().to_owned();
    }
    let known: Vec<String> = issues.iter().map(|issue| issue.path.clone()).collect();
    issues.extend(validate(&config).into_iter().filter(|issue| {
        // The value behind a reported path is a stand-in, so it says nothing about the document.
        !known
            .iter()
            .any(|path| is_within(&issue.path, path) || both_formats(&issue.path, path))
    }));
    if issues.is_empty() {
        Ok(config)
    } else {
        Err(issues)
    }
}

fn is_within(path: &str, parent: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
}

fn both_formats(a: &str, b: &str) -> bool {
    a.starts_with("logging.formats") && b.starts_with("logging.formats")
}

/// Upgrades the document by one version.
type Migration = fn(&mut Map<String, Value>);

/// `MIGRATIONS[0]` upgrades version 1 to 2, and so on.
const MIGRATIONS: &[Migration] = &[];
const _: () = assert!(MIGRATIONS.len() as u32 + 1 == CONFIG_VERSION);

/// A document without `version` is read as the newest one, because it was written by hand for it.
fn migrate(value: &mut Value, migrations: &[Migration]) -> Result<(), ConfigIssue> {
    let newest = migrations.len() as u64 + 1;
    let Some(document) = value.as_object_mut() else {
        return Ok(()); // reported by the next step
    };
    let version = match document.get("version") {
        None => return Ok(()),
        Some(version) => version.as_u64().filter(|v| *v >= 1).ok_or_else(|| {
            ConfigIssue::new("version", format!("must be {newest}, got {version}"))
        })?,
    };
    if version > newest {
        return Err(ConfigIssue::new(
            "version",
            format!(
                "this file has version {version}, but this OpenComm only understands up to \
                 {newest}; update the app"
            ),
        ));
    }
    if version < newest {
        for step in &migrations[version as usize - 1..] {
            step(document);
        }
        document.insert("version".into(), newest.into());
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Key(String),
    Index(usize),
}

fn path_text(steps: &[Step]) -> String {
    let mut text = String::new();
    for step in steps {
        match step {
            Step::Key(key) if text.is_empty() => text.push_str(key),
            Step::Key(key) => {
                text.push('.');
                text.push_str(key);
            }
            Step::Index(index) => {
                // Writing to a String cannot fail.
                let _ = write!(text, "[{index}]");
            }
        }
    }
    if text.is_empty() { ".".into() } else { text }
}

fn at<'a>(value: &'a mut Value, steps: &[Step]) -> Option<&'a mut Value> {
    steps.iter().try_fold(value, |value, step| match step {
        Step::Key(key) => value.get_mut(key),
        Step::Index(index) => value.get_mut(index),
    })
}

const TABLES: &[&str] = &[
    "input",
    "transcription",
    "vad",
    "vad.advanced",
    "alerts",
    "alerts.sound",
    "logging",
    "ui",
    "mcp",
];

/// serde also accepts a list of values in the place of a table, which is never meant here.
fn check_tables(document: &mut Value, issues: &mut Vec<ConfigIssue>) {
    let mut paths: Vec<Vec<Step>> = TABLES
        .iter()
        .map(|path| path.split('.').map(|key| Step::Key(key.into())).collect())
        .collect();
    for list in [vec!["channels"], vec!["alerts", "keywords"]] {
        let list: Vec<Step> = list.into_iter().map(|key| Step::Key(key.into())).collect();
        let length = at(document, &list)
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len);
        paths.extend((0..length).map(|i| {
            let mut path = list.clone();
            path.push(Step::Index(i));
            path
        }));
    }
    for path in paths {
        if at(document, &path).is_some_and(|value| value.is_array()) {
            issues.push(ConfigIssue::new(
                path_text(&path),
                "must be a table, not a list",
            ));
            repair(document, &path);
        }
    }
}

/// More would not help anybody.
const MAX_TYPE_ISSUES: usize = 50;

/// serde stops at the first wrong type or unknown key. To report all of them, each bad value is
/// noted, replaced by something harmless, and the document is read again.
fn deserialize(mut value: Value, issues: &mut Vec<ConfigIssue>) -> Option<Config> {
    let mut found = 0;
    loop {
        let error = match serde_path_to_error::deserialize::<_, Config>(&value) {
            Ok(config) => return Some(config),
            Err(error) => error,
        };
        let steps: Vec<Step> = error
            .path()
            .iter()
            .map_while(|segment| match segment {
                serde_path_to_error::Segment::Map { key } => Some(Step::Key(key.clone())),
                serde_path_to_error::Segment::Seq { index } => Some(Step::Index(*index)),
                _ => None,
            })
            .collect();
        for (path, message) in describe(&mut value, &steps, &error.inner().to_string()) {
            // A number that is not finite was already reported by the parser.
            if !issues.iter().any(|issue| issue.path == path) {
                issues.push(ConfigIssue::new(path, message));
            }
        }
        found += 1;
        if found >= MAX_TYPE_ISSUES || !repair(&mut value, &steps) {
            return None;
        }
    }
}

const REQUIRED: [&str; 2] = ["index", "name"];

fn is_channel(steps: &[Step]) -> bool {
    matches!(steps, [Step::Key(key), Step::Index(_)] if key == "channels")
}

fn describe(value: &mut Value, steps: &[Step], error: &str) -> Vec<(String, String)> {
    let path = path_text(steps);
    let found = at(value, steps);
    if is_channel(steps)
        && let Some(Value::Object(channel)) = &found
    {
        let missing: Vec<_> = REQUIRED
            .iter()
            .filter(|key| !channel.contains_key(**key))
            .map(|key| (format!("{path}.{key}"), "is required".to_owned()))
            .collect();
        if !missing.is_empty() {
            return missing;
        }
    }
    let pattern: String = steps.iter().fold(String::new(), |text, step| match step {
        Step::Key(key) if text.is_empty() => key.clone(),
        Step::Key(key) => format!("{text}.{key}"),
        Step::Index(_) => format!("{text}[]"),
    });
    let range = RANGES.iter().find(|range| range.path == pattern);
    let message = range
        .zip(found)
        .and_then(|(range, value)| range.problem(value))
        .unwrap_or_else(|| error.to_owned());
    vec![(path, message)]
}

/// Puts something valid in the place of a bad value. `false` when that is not possible.
fn repair(value: &mut Value, steps: &[Step]) -> bool {
    let used: HashSet<u64> = value["channels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|channel| channel["index"].as_u64())
        .collect();
    let free_index = (1..=u64::from(MAX_CHANNELS)).find(|i| !used.contains(i));
    // A private-use character: no real channel has such a name.
    let stand_in = |i: usize, key: &str| match key {
        "index" => json!(free_index.unwrap_or(1)),
        _ => json!(format!("\u{e000}{i}")),
    };
    let Some((last, parent)) = steps.split_last() else {
        return false;
    };
    if let [Step::Key(channels), Step::Index(i)] = steps
        && channels == "channels"
    {
        let Some(slot) = at(value, steps) else {
            return false;
        };
        let complete = REQUIRED.iter().all(|key| slot.get(*key).is_some());
        if !slot.is_object() || complete {
            *slot = json!({});
        }
        for key in REQUIRED {
            if slot.get(key).is_none() {
                slot[key] = stand_in(*i, key);
            }
        }
        return true;
    }
    let required = is_channel(parent);
    let Some(container) = at(value, parent) else {
        return false;
    };
    match (container, last, parent) {
        (Value::Object(channel), Step::Key(key), [_, Step::Index(i)])
            if required && REQUIRED.contains(&key.as_str()) =>
        {
            channel.insert(key.clone(), stand_in(*i, key));
            true
        }
        (Value::Object(object), Step::Key(key), _) => object.remove(key).is_some(),
        (Value::Array(items), Step::Index(i), _) => {
            let Some(slot) = items.get_mut(*i) else {
                return false;
            };
            // Valid as a log format, a keyword and a vocabulary entry.
            *slot = json!("jsonl");
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Keyword, config::LogFormat, model::ChannelIndex};

    fn channel(index: u16, name: &str) -> ChannelConfig {
        ChannelConfig::new(ChannelIndex::new(index).unwrap(), name)
    }

    fn paths(issues: &[ConfigIssue]) -> Vec<&str> {
        issues.iter().map(|issue| issue.path.as_str()).collect()
    }

    fn rejected(value: Value) -> Vec<ConfigIssue> {
        from_value(value).unwrap_err()
    }

    #[test]
    fn the_defaults_are_valid() {
        assert_eq!(validate(&Config::default()), []);
        assert_eq!(from_value(json!({})).unwrap(), Config::default());
    }

    #[test]
    fn every_problem_is_reported_at_once() {
        let mut config = Config::default();
        let mut second = channel(1, " stage MANAGER ");
        second.color = Some("red".into());
        second.gate_dbfs = Some(-5.0);
        config.channels = vec![channel(1, "Stage Manager"), second, channel(3, "  ")];
        config.vad.sensitivity = 101;
        config.vad.advanced.max_segment_ms = Some(30_000);
        config.vad.advanced.close_threshold = Some(0.8);
        config.ui.font_scale = f64::NAN;
        config.alerts.sound.volume = f64::INFINITY;
        config.alerts.sound.device = " ".into();
        config.alerts.keywords = vec![
            Keyword::new("..."),
            Keyword {
                aliases: vec![String::new()],
                ..Keyword::new("FOH")
            },
        ];
        config.input.device = Some(String::new());
        config.transcription.model = String::new();
        config.transcription.vocabulary = vec!["ok".into(), "two\nlines".into(), " ".into()];
        config.logging.formats = vec![LogFormat::Txt, LogFormat::Txt];
        config.mcp.port = 80;
        assert_eq!(
            paths(&validate(&config)),
            [
                "channels[1].index",
                "channels[1].name",
                "channels[1].color",
                "channels[2].name",
                "channels[1].gate_dbfs",
                "vad.sensitivity",
                "vad.advanced.max_segment_ms",
                "alerts.sound.volume",
                "ui.font_scale",
                "mcp.port",
                "vad.advanced.close_threshold",
                "input.device",
                "alerts.sound.device",
                "transcription.model",
                "alerts.keywords[0]",
                "alerts.keywords[1].aliases[0]",
                "transcription.vocabulary[1]",
                "transcription.vocabulary[2]",
                "logging.formats[1]",
            ]
        );
    }

    #[test]
    fn sizes_are_limited() {
        let mut config = Config {
            channels: (1..=128).map(|i| channel(i, &format!("c{i}"))).collect(),
            ..Config::default()
        };
        config.channels[0].name = "ñ".repeat(MAX_CHANNEL_NAME_CHARS);
        let longest = "ñ".repeat(MAX_KEYWORD_CHARS);
        let keyword = Keyword {
            aliases: vec![longest.clone(); MAX_ALIASES],
            ..Keyword::new(longest)
        };
        config.alerts.keywords = vec![keyword; MAX_KEYWORDS];
        config.transcription.vocabulary = vec!["a".into(); MAX_VOCABULARY];
        assert_eq!(validate(&config), []);
        config.channels[0].name.push('x');
        config.channels.push(channel(1, "extra"));
        config.alerts.keywords.push(Keyword::new("b"));
        let first = &mut config.alerts.keywords[0];
        first.word.push('x');
        first.aliases[1].push('x');
        first.aliases.push("c".into());
        config.transcription.vocabulary.push("b".into());
        assert_eq!(
            paths(&validate(&config)),
            [
                "channels",
                "channels[0].name",
                "channels[128].index",
                "alerts.keywords",
                "alerts.keywords[0].aliases",
                "alerts.keywords[0]",
                "alerts.keywords[0].aliases[1]",
                "transcription.vocabulary"
            ]
        );
    }

    #[test]
    fn the_ranges_agree_with_the_schema() {
        let schema = crate::config::json_schema();
        for range in RANGES {
            let mut node = &schema;
            for part in range.path.replace("[].", ".items.").split('.') {
                if let Some(name) = node["$ref"].as_str() {
                    node = &schema["$defs"][name.rsplit('/').next().unwrap()];
                }
                node = if part == "items" {
                    &node["items"]
                } else {
                    &node["properties"][part]
                };
            }
            assert_eq!(node["minimum"].as_f64(), Some(range.min), "{}", range.path);
            assert_eq!(node["maximum"].as_f64(), Some(range.max), "{}", range.path);
        }
    }

    #[test]
    fn thresholds_are_compared_after_the_defaults() {
        let mut config = Config::default();
        config.vad.advanced.open_threshold = Some(0.3);
        let issues = validate(&config);
        assert_eq!(paths(&issues), ["vad.advanced.open_threshold"]);
        assert!(issues[0].message.contains("0.42"), "{}", issues[0]);
        config.vad.advanced.close_threshold = Some(0.3);
        assert_eq!(validate(&config), []);
    }

    #[test]
    fn all_type_errors_and_unknown_keys_are_reported_together() {
        let issues = rejected(json!({
            "vad": {"sensitivty": 40, "sensitivity": 300, "preset": "fast"},
            "mcp": {"port": 70000},
            "ui": {"font_scale": "big", "always_on_top": 1},
            "channels": [
                {"index": 0, "name": "A"},
                {"name": "B", "colour": "#fff"},
                {"index": 3},
                7,
                {"index": 9, "name": "a", "enabled": "yes"},
                {"index": 9, "name": "Z"}
            ],
            "logging": {"formats": ["docx", "jsonl"]},
            "alerts": {"keywords": ["ok", 5]},
        }));
        let mut found = paths(&issues);
        found.sort_unstable();
        assert_eq!(
            found,
            [
                "alerts.keywords[1]",
                "channels[0].index",
                "channels[1].colour",
                "channels[1].index",
                "channels[2].name",
                "channels[3]",
                "channels[4].enabled",
                "channels[4].name",
                "channels[5].index",
                "logging.formats[0]",
                "mcp.port",
                "ui.always_on_top",
                "ui.font_scale",
                "vad.preset",
                "vad.sensitivity",
                "vad.sensitivty",
            ]
        );
        let message = |path: &str| {
            let issue = issues.iter().find(|issue| issue.path == path).unwrap();
            issue.message.as_str()
        };
        assert_eq!(message("vad.sensitivity"), "must be 0 to 100, got 300");
        assert_eq!(
            message("channels[0].index"),
            "must be 1 to 128 (1-based input number), got 0"
        );
        assert_eq!(message("channels[2].name"), "is required");
        let unknown = message("vad.sensitivty");
        for key in ["sensitivity", "preset", "advanced"] {
            assert!(unknown.contains(key), "{unknown}");
        }
        assert!(message("vad.preset").contains("party-line"));
    }

    #[test]
    fn whole_numbers_are_explained() {
        let message = |value: Value| {
            rejected(json!({"vad": {"sensitivity": value}}))
                .remove(0)
                .message
        };
        assert_eq!(
            message(json!(50.5)),
            "must be a whole number from 0 to 100, got 50.5"
        );
        assert_eq!(message(json!(50.0)), "must be written without decimals: 50");
        assert_eq!(message(json!(-1)), "must be 0 to 100, got -1");
        assert_eq!(
            message(json!("high")),
            "must be a whole number from 0 to 100, got \"high\""
        );
    }

    #[test]
    fn documents_that_are_not_tables_are_refused() {
        for value in [json!(null), json!([1]), json!("x")] {
            assert_eq!(paths(&rejected(value)), ["."]);
        }
        assert_eq!(paths(&rejected(json!({"channels": 3}))), ["channels"]);
        assert_eq!(paths(&rejected(json!({"vad": []}))), ["vad"]);
        let lists = json!({
            "vad": {"advanced": [0.5]},
            "channels": [[1, "A"]],
            "alerts": {"keywords": [["FOH", []]]},
        });
        assert_eq!(
            paths(&rejected(lists)),
            ["vad.advanced", "channels[0]", "alerts.keywords[0]"]
        );
    }

    #[test]
    fn endless_mistakes_end() {
        let channels: Vec<Value> = (0..500).map(|i| json!({"bad": i})).collect();
        assert!(rejected(json!({"channels": channels})).len() >= MAX_TYPE_ISSUES);
    }

    #[test]
    fn channel_names_are_trimmed() {
        let config = from_value(json!({"channels": [{"index": 1, "name": "  SM "}]})).unwrap();
        assert_eq!(config.channels[0].name, "SM");
    }

    #[test]
    fn newer_and_impossible_versions_are_refused() {
        let issues = rejected(json!({"version": 99, "future": true}));
        assert_eq!(paths(&issues), ["version"]);
        assert!(issues[0].message.contains("update the app"));
        for version in [json!(0), json!(-1), json!("1"), json!(1.5)] {
            assert_eq!(paths(&rejected(json!({ "version": version }))), ["version"]);
        }
    }

    #[test]
    fn migrations_run_one_version_at_a_time() {
        let steps: &[Migration] = &[
            |document| {
                let value = document.remove("old").unwrap_or_default();
                document.insert("middle".into(), value);
            },
            |document| {
                let value = document.remove("middle").unwrap_or_default();
                document.insert("new".into(), value);
            },
        ];
        let mut value = json!({"version": 1, "old": 5});
        migrate(&mut value, steps).unwrap();
        assert_eq!(value, json!({"version": 3, "new": 5}));
        let mut value = json!({"version": 2, "middle": 6});
        migrate(&mut value, steps).unwrap();
        assert_eq!(value, json!({"version": 3, "new": 6}));
        assert!(migrate(&mut json!({"version": 4}), steps).is_err());
    }

    #[test]
    fn warnings_name_what_is_probably_wrong() {
        assert_eq!(warnings(&Config::default()).len(), 2);
        let mut config = Config::default();
        config.input.device = Some("x".into());
        config.channels = vec![channel(1, "SM")];
        assert_eq!(warnings(&config), Vec::<String>::new());
        config.vad.sensitivity = 24;
        config.mcp.require_token = false;
        config.mcp.access = McpAccess::ReadOnly;
        config.alerts.sound.enabled = true;
        config.alerts.muted = true;
        config.channels[0].enabled = false;
        assert_eq!(warnings(&config).len(), 5);
        config.mcp.enabled = false;
        assert_eq!(warnings(&config).len(), 4);
    }
}
