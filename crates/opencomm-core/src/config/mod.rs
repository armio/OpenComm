//! The configuration that users and agents edit.
//!
//! The doc comments of the fields end up in the JSON Schema, so they are written for the person or
//! the agent who edits the file. Every key is optional and has a default. Unknown keys are errors.
//!
//! How a change travels: [`ConfigStore`] validates and saves it, the controller hands the new
//! configuration to the capture, the engine and the MCP server, and publishes
//! `AppEvent::ConfigChanged` to the UI.

mod check;
mod document;
mod store;

pub use check::{from_value, keyword_problem, validate, warnings};
pub use document::{parse_toml, read_toml, render_toml};
pub use store::{ConfigChange, ConfigStore, ConfigStoreError, ReloadOutcome, atomic_write};

use crate::{DEFAULT_MODEL_ID, model::ChannelIndex};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;

/// Raise it only for incompatible changes, together with a migration step in [`from_value`].
pub const CONFIG_VERSION: u32 = 1;

/// Value of `alerts.sound.device` that means the internal speakers of the Mac and nothing else.
pub const AUTO_OUTPUT: &str = "auto";

pub const DEFAULT_MCP_PORT: u16 = 47823;
pub const MAX_CHANNEL_NAME_CHARS: usize = 40;
pub const MAX_KEYWORDS: usize = 100;
/// Of one keyword. A file can have more, from an older version; see [`read_toml`].
pub const MAX_ALIASES: usize = 20;
/// Of a keyword or an alias. With the other limits it keeps the search in a message quick.
pub const MAX_KEYWORD_CHARS: usize = 60;
pub const MAX_VOCABULARY: usize = 200;

/// OpenComm configuration (config.toml). Every key is optional; missing keys take the default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Config format version. Leave at 1.
    pub version: u32,
    pub input: InputConfig,
    pub transcription: TranscriptionConfig,
    pub vad: VadConfig,
    pub alerts: AlertsConfig,
    pub logging: LoggingConfig,
    pub ui: UiConfig,
    pub mcp: McpConfig,
    /// Input channels to transcribe. Each one is a sender in the chat log.
    #[schemars(length(max = 128))]
    pub channels: Vec<ChannelConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            input: Default::default(),
            transcription: Default::default(),
            vad: Default::default(),
            alerts: Default::default(),
            logging: Default::default(),
            ui: Default::default(),
            mcp: Default::default(),
            channels: Vec::new(),
        }
    }
}

impl Config {
    pub fn channel(&self, index: ChannelIndex) -> Option<&ChannelConfig> {
        self.channels.iter().find(|c| c.index == index)
    }

    pub fn enabled_channels(&self) -> impl Iterator<Item = &ChannelConfig> {
        self.channels.iter().filter(|c| c.enabled)
    }

    /// Identifies the content: equal configurations have equal revisions, also in another process
    /// or after a restart. Compare it only for equality. It stays below 2^48, so that JavaScript
    /// clients read it exactly.
    pub fn revision(&self) -> u64 {
        // FNV-1a: stable across Rust versions, unlike the hasher of the standard library.
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in self.to_value().to_string().bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        (hash ^ (hash >> 48)) & 0xffff_ffff_ffff
    }

    /// As JSON, defaults included. This is what `get_config` returns.
    pub fn to_value(&self) -> Value {
        // Serializing plain data with string keys cannot fail.
        serde_json::to_value(self).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InputConfig {
    /// Input device: the exact `id` (preferred, stable) or `name` from list_audio_devices. Unset = no device chosen yet; the app never guesses and never changes to another device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Name of that device, written by the app. When no device has the id, the only input with this name is used, unless device_name_shared is true. Remove it when you change device by hand. While device_name_shared is true and device stays the same, a change of it is ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// Written by the app: true once two inputs with this name were connected at the same time. From then on only the id counts, and the app never opens another input with this name by itself. It stays when device is set to an input with the same name, and goes when that input has another name or device is removed. A request to set it to false is ignored.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub device_name_shared: bool,
    /// Start capturing when the app launches.
    pub auto_start: bool,
}

impl InputConfig {
    /// The name that two inputs had at the same time, when `device_name_shared` says so. A `device` that
    /// is this name and not an id is never opened.
    pub fn shared_name(&self) -> Option<&str> {
        let name = self.device_name.as_deref().or(self.device.as_deref());
        name.filter(|_| self.device_name_shared)
    }
}

/// Whether two names of a device are the same for a person who typed one of them: without regard to
/// letter case and outer spaces. The names in a device list are compared exactly.
pub fn is_same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelConfig {
    /// Input channel number, 1-based (1 = first input of the device, as printed on the hardware or in Dante Controller).
    pub index: ChannelIndex,
    /// Sender name shown in the chat log, for example "Stage Manager". Must be unique (case-insensitive).
    #[schemars(length(min = 1, max = 40))]
    pub name: String,
    /// "#RRGGBB". Unset = automatic color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"^#[0-9A-Fa-f]{6}$"))]
    pub color: Option<String>,
    /// false keeps the channel configured but does not transcribe it.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// false: messages of this channel never raise an alert. They still appear in the log.
    #[serde(default = "yes")]
    pub alerts: bool,
    /// Ignore everything quieter than this level in dBFS, -100 to -10. Raise it above the level of music that bleeds into this channel. Unset = chosen by vad.sensitivity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = -100.0, max = -10.0))]
    pub gate_dbfs: Option<f64>,
}

fn yes() -> bool {
    true
}

impl ChannelConfig {
    /// An enabled channel with default settings.
    pub fn new(index: ChannelIndex, name: impl Into<String>) -> Self {
        Self {
            index,
            name: name.into(),
            color: None,
            enabled: true,
            alerts: true,
            gate_dbfs: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TranscriptionConfig {
    /// Model id from list_models. Spanish, English and sentences that mix both need no language setting. If the model is not downloaded, the previous model stays in use until download_model finishes.
    pub model: String,
    /// Names, cue words and gear that the speech model should prefer when it hears something close, most important first. Only models with uses_vocabulary in list_models use it.
    #[schemars(length(max = 200))]
    pub vocabulary: Vec<String>,
    /// CPU threads for speech recognition, 1 to 16. The graphics processor does most of the work on a Mac.
    #[schemars(range(min = 1, max = 16))]
    pub threads: u16,
    /// Seconds that speech may wait for its transcription, 3 to 120. Older speech is not transcribed; the log says how much was lost on which channel. A low value keeps the log current when the model is too slow.
    #[schemars(range(min = 3, max = 120))]
    pub max_wait_s: u16,
    /// Transcribe a message a second time, with slightly different audio, and mark it as unclear when the two texts say different things. A short message is transcribed a third time before it is marked, so a check can take up to three times as long. Other speech goes first: the check is left out when the first transcription took more than about a second or other speech waits, and it is broken off when other speech arrives. The part that is running then may still need most of its time, so other speech can wait up to about a second for it. A message without a complete check is not marked for this reason. On a slow computer mostly short commands are checked. false: never.
    pub double_check: bool,
}

impl Default for TranscriptionConfig {
    fn default() -> Self {
        Self {
            model: DEFAULT_MODEL_ID.to_owned(),
            vocabulary: Vec::new(),
            threads: 2,
            max_wait_s: 12,
            double_check: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum VadPreset {
    /// A message ends after 0.7 s of silence.
    #[default]
    Default,
    /// A message ends after 0.4 s of silence. Better when several people answer each other quickly on one channel, but splits more sentences.
    PartyLine,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct VadConfig {
    /// Speech detection sensitivity, 0 (only clear speech) to 100 (catch everything). Below 25 real messages get lost.
    #[schemars(range(min = 0, max = 100))]
    pub sensitivity: u8,
    pub preset: VadPreset,
    /// Fine tuning. Each value replaces the one chosen by sensitivity and preset.
    #[serde(skip_serializing_if = "VadAdvanced::is_empty")]
    pub advanced: VadAdvanced,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            sensitivity: 50,
            preset: VadPreset::Default,
            advanced: VadAdvanced::default(),
        }
    }
}

impl VadConfig {
    /// `(open, close)` probabilities in effect: the ones of `sensitivity`, replaced by `advanced`.
    /// The voice detector uses the same curve; validation needs it to compare the two.
    pub fn thresholds(&self) -> (f64, f64) {
        let position = f64::from(self.sensitivity.min(100)) / 50.0;
        let curve = |low: f64, middle: f64, high: f64| {
            if position < 1.0 {
                low + (middle - low) * position
            } else {
                middle + (high - middle) * (position - 1.0)
            }
        };
        (
            self.advanced
                .open_threshold
                .unwrap_or_else(|| curve(0.88, 0.72, 0.50)),
            self.advanced
                .close_threshold
                .unwrap_or_else(|| curve(0.55, 0.42, 0.35)),
        )
    }
}

/// Applied in this order: sensitivity, preset, these values, then `channels[].gate_dbfs`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct VadAdvanced {
    /// Probability of speech needed to begin a message, 0.05 to 0.99.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.05, max = 0.99))]
    pub open_threshold: Option<f64>,
    /// Probability needed to keep it going, 0.01 to open_threshold.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.01, max = 0.99))]
    pub close_threshold: Option<f64>,
    /// Shortest speech that counts, in milliseconds. Above 128, short commands such as "go" get lost.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 32, max = 1000))]
    pub min_speech_ms: Option<u32>,
    /// Audio kept from before the speech, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 1000))]
    pub pre_roll_ms: Option<u32>,
    /// Audio kept after the speech, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 1000))]
    pub post_roll_ms: Option<u32>,
    /// Silence that ends a message, in milliseconds. Adds the same delay to every message.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 100, max = 5000))]
    pub close_silence_ms: Option<u32>,
    /// Longest message, in milliseconds. Continuous speech is cut here and goes on in the next message.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 2000, max = 29000))]
    pub max_segment_ms: Option<u32>,
    /// How far speech must stand out from steady background noise to begin a message, in dB. 6 helps with constant music bleed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0.0, max = 30.0))]
    pub min_snr_db: Option<f64>,
}

impl VadAdvanced {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// In the file either `"audio"` or `{ word = "FOH", aliases = ["front of house"], exact = true }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "KeywordRepr", into = "KeywordRepr")]
#[schemars(with = "KeywordRepr")]
pub struct Keyword {
    pub word: String,
    pub aliases: Vec<String>,
    /// Only the word and the aliases as they are written, without the spellings that
    /// [`KeywordMatcher::find`](crate::text::KeywordMatcher::find) adds by itself.
    pub exact: bool,
}

impl Keyword {
    pub fn new(word: impl Into<String>) -> Self {
        Self {
            word: word.into(),
            aliases: Vec::new(),
            exact: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    untagged,
    expecting = "a keyword must be a text or a table with `word` and optional `aliases` and `exact`"
)]
enum KeywordRepr {
    /// A word or phrase, at most 60 characters.
    Word(#[schemars(length(max = 60))] String),
    WithAliases(KeywordTable),
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeywordTable {
    /// The keyword as shown to the user, at most 60 characters.
    #[schemars(length(max = 60))]
    word: String,
    /// Other spellings that count as this keyword, for example what the speech model writes by mistake. At most 20, with at most 60 characters each.
    #[serde(default)]
    #[schemars(length(max = 20), inner(length(max = 60)))]
    aliases: Vec<String>,
    /// true: match only the word and its aliases as they are written, still without regard to case, accents and punctuation. Switches off the other spellings that alerts.keywords describes. Use it when a keyword raises false alerts, for example "standby" in "I stand by what I said".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    exact: bool,
}

impl From<KeywordRepr> for Keyword {
    fn from(repr: KeywordRepr) -> Self {
        match repr {
            KeywordRepr::Word(word) => Self::new(word),
            KeywordRepr::WithAliases(KeywordTable {
                word,
                aliases,
                exact,
            }) => Self {
                word,
                aliases,
                exact,
            },
        }
    }
}

impl From<Keyword> for KeywordRepr {
    fn from(keyword: Keyword) -> Self {
        let Keyword {
            word,
            aliases,
            exact,
        } = keyword;
        if aliases.is_empty() && !exact {
            Self::Word(word)
        } else {
            Self::WithAliases(KeywordTable {
                word,
                aliases,
                exact,
            })
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AlertsConfig {
    /// Flash the window on every new message.
    pub visual: bool,
    /// Show a macOS notification (without sound) on every new message.
    pub notification: bool,
    /// Bounce the Dock icon and show the number of unread messages on it.
    pub dock: bool,
    /// Silences sound, notifications and the Dock bounce. The flash and the unread count stay.
    pub muted: bool,
    /// Words that raise the stronger alert, also in unclear messages: a text, or a table with word, aliases and exact. At most 100, each with at most 20 aliases. Matches whole words, ignores case, accents and punctuation, so FOH also matches F-O-H and F.O.H. Also matches other spellings of the speech model: standby = "stand by", CH12 = "CH 12" = "CH twelve", Q42 = "cue 42" = "pie 42" = "cue four two" = "cue cuarenta y dos", but not "cue 42.5" or "cue 42 seconds". Of several numbers in a row, the longest beginning that is a keyword counts, without a countdown or a time at the end: "cue four two" is Q42, or Q4 without a keyword Q42; "cue five three two one" is Q5; "cue three two minutes" is Q3. In doubt a cue is reported. standby also matches the Spanish calls "prevenidos" and "atentos". A keyword with exact = true has none of these other spellings.
    #[schemars(length(max = 100))]
    pub keywords: Vec<Keyword>,
    pub sound: SoundConfig,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            visual: true,
            notification: true,
            dock: true,
            muted: false,
            keywords: vec![
                Keyword::new("audio"),
                Keyword::new("sonido"),
                Keyword {
                    word: "FOH".to_owned(),
                    // What the speech model sometimes writes for the spoken letters.
                    aliases: vec!["front of house".to_owned(), "iPhone H".to_owned()],
                    exact: false,
                },
            ],
            sound: SoundConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SoundConfig {
    /// Play a sound on new messages.
    pub enabled: bool,
    /// Output for the alert sound: "auto", or an id or exact name from list_audio_devices. "auto" uses only the built-in speakers of the Mac. If the device is missing there is no sound: the app never plays on the system default output, because it may feed the PA.
    pub device: String,
    /// 0.0 to 1.0.
    #[schemars(range(min = 0.0, max = 1.0))]
    pub volume: f64,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            device: AUTO_OUTPUT.to_owned(),
            volume: 0.5,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    Jsonl,
    Txt,
    Csv,
    Srt,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingConfig {
    /// Files written during each session. jsonl is always written, because the app reads it back.
    pub formats: Vec<LogFormat>,
    /// Save the audio of each message as a WAV file. Uses about 2 MB per minute of speech.
    pub save_audio_clips: bool,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            formats: vec![LogFormat::Jsonl, LogFormat::Txt],
            save_audio_clips: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UiLanguage {
    /// The language of the system.
    #[default]
    Auto,
    En,
    Es,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum TimeFormat {
    #[default]
    #[serde(rename = "24h")]
    H24,
    #[serde(rename = "12h")]
    H12,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    /// Size of all text, 1.0 = normal.
    #[schemars(range(min = 0.5, max = 4.0))]
    pub font_scale: f64,
    /// Language of the buttons and labels. Does not change the transcription.
    pub language: UiLanguage,
    /// Keep the main window above other apps.
    pub always_on_top: bool,
    /// Show a small second window with the newest messages above other apps.
    pub compact_overlay: bool,
    pub time_format: TimeFormat,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            font_scale: 1.0,
            language: UiLanguage::Auto,
            always_on_top: false,
            compact_overlay: false,
            time_format: TimeFormat::H24,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpAccess {
    /// Agents can read and change everything.
    #[default]
    Full,
    /// Agents can only use the tools that change nothing.
    ReadOnly,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    /// Serve MCP over HTTP on 127.0.0.1. The stdio bridge and the command line use a private Unix socket and work either way.
    pub enabled: bool,
    #[schemars(range(min = 1024, max = 65535))]
    pub port: u16,
    /// Require "Authorization: Bearer <token>" on HTTP. The token is in the mcp-token file beside config.toml, never in this file.
    pub require_token: bool,
    /// Applies to HTTP and to the stdio bridge, not to the command line.
    pub access: McpAccess,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: DEFAULT_MCP_PORT,
            require_token: true,
            access: McpAccess::Full,
        }
    }
}

/// Whether an agent that is connected through MCP may change the value at this path, one of
/// `ConfigChange::changed`. The settings of the agent server belong to the user: with them an agent
/// could lock itself out, or give itself more access. The port is allowed, because an agent has to
/// change it when another program uses it. The command line, the file and the UI may change all.
pub fn agent_may_change(path: &str) -> bool {
    path == "mcp.port" || !(path == "mcp" || path.starts_with("mcp."))
}

/// What a configuration change does to a running show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfigEffect {
    /// The input device is reopened: about a second of audio is missed.
    CaptureRestart,
    /// The input device was removed: capture stops. It starts again by itself when a device is set, unless the user stops it.
    CaptureStop,
    /// The speech model is loaded again. The old one stays in use until then.
    ModelReload,
    /// HTTP clients must connect again.
    McpRestart,
}

/// One problem, addressed by its path in the configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigIssue {
    /// For example "channels[1].name". "." means the whole document.
    pub path: String,
    pub message: String,
    /// 1-based line in config.toml, when the problem is in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

impl ConfigIssue {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
            line: None,
        }
    }
}

impl fmt::Display for ConfigIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(line) = self.line {
            write!(f, "line {line}: ")?;
        }
        // "." is the whole document, which is no place to look at.
        if self.path != "." {
            write!(f, "{}: ", self.path)?;
        }
        f.write_str(&self.message)
    }
}

/// RFC 7396: objects merge key by key, null removes, everything else replaces.
pub fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    if let Value::Object(target) = target {
        for (key, value) in patch {
            if value.is_null() {
                target.remove(key);
            } else {
                merge_patch(target.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
    }
}

/// JSON Schema of [`Config`].
pub fn json_schema() -> Value {
    schemars::schema_for!(Config).to_value()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_cannot_change_their_own_access() {
        for path in ["mcp", "mcp.access", "mcp.enabled", "mcp.require_token"] {
            assert!(!agent_may_change(path), "{path}");
        }
        for path in ["mcp.port", "vad.sensitivity", "channels[0].name"] {
            assert!(agent_may_change(path), "{path}");
        }
    }

    #[test]
    fn defaults_survive_a_json_round_trip() {
        let config = Config::default();
        let back: Config = serde_json::from_value(config.to_value()).unwrap();
        assert_eq!(back, config);
        assert_eq!(serde_json::from_str::<Config>("{}").unwrap(), config);
    }

    #[test]
    fn the_revision_depends_only_on_the_content() {
        let mut config = Config::default();
        let before = config.revision();
        assert_eq!(before, Config::default().revision());
        assert!(before < 1 << 48);
        config.alerts.muted = true;
        assert_ne!(config.revision(), before);
    }

    #[test]
    fn keywords_are_texts_or_tables() {
        let json = r#"{"keywords":["audio",{"word":"FOH","aliases":["iPhone H"]}]}"#;
        let alerts: AlertsConfig = serde_json::from_str(json).unwrap();
        assert_eq!(alerts.keywords[0], Keyword::new("audio"));
        assert_eq!(alerts.keywords[1].aliases, ["iPhone H"]);
        let value = serde_json::to_value(&alerts).unwrap();
        assert_eq!(value["keywords"][0], "audio");
        assert_eq!(value["keywords"][1]["word"], "FOH");

        let error = serde_json::from_str::<AlertsConfig>(r#"{"keywords":[3]}"#).unwrap_err();
        assert!(error.to_string().contains("a keyword must be"), "{error}");
    }

    #[test]
    fn the_schema_describes_ranges_and_keywords() {
        let schema = json_schema().to_string();
        for part in ["\"maximum\":128", "aliases", "party-line", "12h"] {
            assert!(schema.contains(part), "{part} is missing in {schema}");
        }
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(serde_json::from_str::<Config>(r#"{"alert":{}}"#).is_err());
        assert!(serde_json::from_str::<Config>(r#"{"vad":{"advanced":{"x":1}}}"#).is_err());
    }
}
