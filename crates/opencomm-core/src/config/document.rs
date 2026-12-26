//! `config.toml` as text: errors with line numbers, and edits that keep comments and formatting.

use super::{Config, ConfigIssue, check};
use serde_json::{Map, Number, Value};
use toml_edit::{
    Array, ArrayOfTables, Document, DocumentMut, InlineTable, Item, Table, TableLike,
    Value as TomlValue,
};

/// Text of `config.toml` to validated configuration. Every issue has a line number where the path,
/// or its closest parent, exists in the text. The issues are sorted by line.
pub fn parse_toml(text: &str) -> Result<Config, Vec<ConfigIssue>> {
    let document = Document::parse(text).map_err(|error| {
        let mut issue = ConfigIssue::new(".", format!("TOML syntax: {}", error.message().trim()));
        issue.line = error.span().map(|span| line_of(text, span.start));
        vec![issue]
    })?;
    let mut issues = Vec::new();
    let value = item_value(document.as_item(), "", &mut issues);
    check::read(value, issues).map_err(|mut issues| {
        for issue in &mut issues {
            // A key that is not there belongs to the whole document.
            let offset = locate(&document, &issue.path);
            issue.line = offset.map(|offset| line_of(text, offset));
        }
        issues.sort_by_key(|issue| issue.line);
        issues
    })
}

/// Like [`parse_toml`], for a file that the user has already. A limit that a newer version added must not
/// make it invalid: what is above the limits of keywords and their aliases is left out, and named in the
/// second part, with paths and lines as in the file. A change still has to respect them.
pub fn read_toml(text: &str) -> Result<(Config, Vec<ConfigIssue>), Vec<ConfigIssue>> {
    let mut issues = match parse_toml(text) {
        Ok(config) => return Ok((config, Vec::new())),
        Err(issues) => issues,
    };
    let Ok(document) = Document::parse(text) else {
        return Err(issues);
    };
    let mut found = Vec::new();
    let mut value = item_value(document.as_item(), "", &mut found);
    let mut unused = check::leave_out(&mut value);
    if let Ok(config) = check::read(value, found) {
        for issue in &mut unused {
            let offset = locate(&document, &issue.path);
            issue.line = offset.map(|offset| line_of(text, offset));
        }
        return Ok((config, unused));
    }
    // Only what makes the file invalid.
    issues.retain(|issue| !check::is_left_out(issue));
    Err(issues)
}

fn line_of(text: &str, offset: usize) -> u32 {
    let before = &text.as_bytes()[..offset.min(text.len())];
    let breaks = before.iter().filter(|byte| **byte == b'\n').count();
    u32::try_from(breaks).unwrap_or(u32::MAX - 1) + 1
}

/// Byte offset of a config path, or of its closest existing parent.
fn locate(document: &Document<&str>, path: &str) -> Option<usize> {
    let mut item = document.as_item();
    let mut best = None;
    for part in path.split(['.', '[']) {
        let (key, next) = match part.strip_suffix(']').map(str::parse::<usize>) {
            Some(Ok(index)) => (None, item.get(index)),
            _ => match item.as_table_like().and_then(|t| t.get_key_value(part)) {
                Some((key, item)) => (key.span(), Some(item)),
                None => (None, None),
            },
        };
        let Some(next) = next else { break };
        if let Some(span) = key.or_else(|| next.span()) {
            best = Some(span.start);
        }
        item = next;
    }
    best
}

/// The untyped document, before the defaults are applied. Values that JSON cannot hold are noted
/// in `issues`.
fn item_value(item: &Item, path: &str, issues: &mut Vec<ConfigIssue>) -> Value {
    match item {
        Item::None => Value::Null,
        Item::Value(value) => toml_value(value, path, issues),
        Item::Table(table) => table_value(table, path, issues),
        Item::ArrayOfTables(tables) => tables
            .iter()
            .enumerate()
            .map(|(i, table)| table_value(table, &format!("{path}[{i}]"), issues))
            .collect(),
    }
}

fn table_value(table: &dyn TableLike, path: &str, issues: &mut Vec<ConfigIssue>) -> Value {
    let mut object = Map::new();
    for (key, item) in table.iter() {
        let path = if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        };
        object.insert(key.to_owned(), item_value(item, &path, issues));
    }
    Value::Object(object)
}

fn toml_value(value: &TomlValue, path: &str, issues: &mut Vec<ConfigIssue>) -> Value {
    match value {
        TomlValue::String(text) => text.value().as_str().into(),
        TomlValue::Integer(number) => (*number.value()).into(),
        TomlValue::Boolean(value) => (*value.value()).into(),
        TomlValue::Float(number) => match Number::from_f64(*number.value()) {
            Some(number) => Value::Number(number),
            None => {
                let message = format!("must be a finite number, got {}", number.value());
                issues.push(ConfigIssue::new(path, message));
                Value::Null
            }
        },
        TomlValue::Datetime(date) => {
            let message = format!("write \"{}\" in quotes", date.value());
            issues.push(ConfigIssue::new(path, message));
            Value::Null
        }
        TomlValue::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| toml_value(item, &format!("{path}[{i}]"), issues))
            .collect(),
        TomlValue::InlineTable(table) => table_value(table, path, issues),
    }
}

/// The raw content of a file that [`read_toml`] accepts.
pub(super) fn raw_value(text: &str) -> Value {
    match Document::parse(text) {
        Ok(document) => item_value(document.as_item(), "", &mut Vec::new()),
        Err(_) => Value::Object(Map::new()),
    }
}

/// A complete file: a `#:schema` line for editors, then every key. Never writes `channels = []`,
/// because a `[[channels]]` added by hand would then be a duplicate key.
pub fn render_toml(config: &Config) -> String {
    let body = toml_edit::ser::to_string_pretty(config)
        .map_err(|error| error.to_string())
        .and_then(|text| text.parse::<DocumentMut>().map_err(|e| e.to_string()))
        .map(|mut document| {
            if config.channels.is_empty() {
                document.remove("channels");
            }
            document.to_string()
        });
    let body = body.unwrap_or_else(|error| {
        // Plain data with text keys always converts. A file without keys means the defaults.
        tracing::error!(%error, "cannot write the configuration as TOML");
        String::new()
    });
    format!("#:schema ./config.schema.json\n{body}")
}

/// Changes `text` so that its raw content becomes `target`, and touches only what differs. `want`
/// is the configuration that `target` stands for. If the edited text does not give exactly that,
/// the file is written new, because a correct file matters more than its comments.
pub(super) fn edit_toml(text: &str, target: &Map<String, Value>, want: &Config) -> String {
    if let Ok(mut document) = text.parse::<DocumentMut>() {
        let mut target = target.clone();
        let channels = target.remove("channels");
        // Taken out of the generic edit: channels are matched by index, not replaced whole.
        let old = document.get("channels").cloned();
        if let Some(old) = &old {
            target.insert("channels".into(), item_value(old, "", &mut Vec::new()));
        }
        edit_table(document.as_table_mut(), &target);
        edit_channels(document.as_table_mut(), old, channels);
        let edited = document.to_string();
        if read_toml(&edited).is_ok_and(|(config, _)| config == *want) {
            return edited;
        }
        tracing::warn!("cannot edit config.toml in place; writing it new without its comments");
    }
    render_toml(want)
}

fn edit_table(table: &mut dyn TableLike, target: &Map<String, Value>) {
    let stale: Vec<String> = table
        .iter()
        .map(|(key, _)| key.to_owned())
        .filter(|key| target.get(key).is_none_or(Value::is_null))
        .collect();
    for key in stale {
        table.remove(&key);
    }
    for (key, value) in in_order(target) {
        match table.get_mut(key) {
            Some(item) if item_value(item, "", &mut Vec::new()) == *value => {}
            Some(item) => {
                if let (Value::Object(target), Some(table)) = (value, item.as_table_like_mut()) {
                    edit_table(table, target);
                } else if let Some(mut new) = to_toml(value) {
                    if let Some(old) = item.as_value() {
                        if let (Some(old), Some(new)) = (old.as_array(), new.as_array_mut()) {
                            keep_line_breaks(old, new);
                        }
                        // The decor holds the comment behind the value.
                        *new.decor_mut() = old.decor().clone();
                    }
                    *item = Item::Value(new);
                }
            }
            None => {
                if let Value::Object(target) = value {
                    let mut new = Table::new();
                    edit_table(&mut new, target);
                    table.insert(key, Item::Table(new));
                } else if let Some(new) = to_toml(value) {
                    table.insert(key, Item::Value(new));
                }
            }
        }
    }
}

/// What names an entry comes first, as a person would write it.
fn in_order(object: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut pairs: Vec<_> = object.iter().collect();
    pairs.sort_by_key(|(key, _)| !["index", "name", "word"].contains(&key.as_str()));
    pairs
}

fn keep_line_breaks(old: &Array, new: &mut Array) {
    let broken = old
        .iter()
        .next()
        .and_then(|first| first.decor().prefix()?.as_str())
        .is_some_and(|prefix| prefix.contains('\n'));
    if broken && !new.is_empty() {
        for value in new.iter_mut() {
            value.decor_mut().set_prefix("\n    ");
        }
        new.set_trailing("\n");
        new.set_trailing_comma(true);
    }
}

/// `None` for null, which TOML does not have.
fn to_toml(value: &Value) -> Option<TomlValue> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(value) => (*value).into(),
        Value::String(text) => text.as_str().into(),
        Value::Number(number) => match number.as_i64() {
            Some(number) => number.into(),
            None => number.as_f64()?.into(),
        },
        Value::Array(items) => TomlValue::Array(items.iter().filter_map(to_toml).collect()),
        Value::Object(object) => {
            let pairs = in_order(object)
                .into_iter()
                .filter_map(|(key, value)| Some((key, to_toml(value)?)));
            TomlValue::InlineTable(pairs.collect::<InlineTable>())
        }
    })
}

/// Keys of a channel that mean `true` when they are missing.
const TRUE_BY_DEFAULT: [&str; 2] = ["enabled", "alerts"];

fn edit_channels(root: &mut Table, old: Option<Item>, channels: Option<Value>) {
    let channels = match channels {
        Some(Value::Array(channels)) if !channels.is_empty() => channels,
        _ => {
            root.remove("channels");
            return;
        }
    };
    if let Some(old) = &old
        && item_value(old, "", &mut Vec::new()).as_array() == Some(&channels)
    {
        return;
    }
    let mut blocks: Vec<Table> = match old {
        Some(Item::ArrayOfTables(tables)) => tables.into_iter().collect(),
        _ => Vec::new(),
    };
    // The writer sorts tables by position. One position for all keeps them together and in order.
    let position = blocks.iter().filter_map(Table::position).min();
    let mut tables = ArrayOfTables::new();
    for channel in &channels {
        let Some(channel) = channel.as_object() else {
            continue;
        };
        let index = channel.get("index").and_then(Value::as_i64);
        let block = blocks
            .iter()
            .position(|block| block.get("index").and_then(Item::as_integer) == index);
        let mut table = Table::new();
        let mut target = channel.clone();
        if let Some(block) = block {
            table = blocks.remove(block);
            for key in TRUE_BY_DEFAULT {
                let written = table.get(key).and_then(Item::as_bool);
                let wanted = target.get(key).and_then(Value::as_bool);
                if written.unwrap_or(true) == wanted.unwrap_or(true) {
                    match written {
                        Some(value) => target.insert(key.into(), value.into()),
                        None => target.remove(key),
                    };
                }
            }
        }
        edit_table(&mut table, &target);
        table.set_position(position);
        tables.push(table);
    }
    let tables = Item::ArrayOfTables(tables);
    match root.get_mut("channels") {
        Some(slot) => *slot = tables,
        None => {
            root.insert("channels", tables);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ChannelConfig, Keyword, from_value, merge_patch};
    use crate::model::ChannelIndex;
    use serde_json::json;

    fn problems(text: &str) -> Vec<(String, Option<u32>)> {
        let issues = parse_toml(text).unwrap_err();
        issues.into_iter().map(|i| (i.path, i.line)).collect()
    }

    fn patched(text: &str, patch: Value) -> String {
        let mut value = raw_value(text);
        merge_patch(&mut value, &patch);
        let want = from_value(value.clone()).unwrap();
        let edited = edit_toml(text, value.as_object().unwrap(), &want);
        assert_eq!(parse_toml(&edited).unwrap(), want, "{edited}");
        edited
    }

    #[test]
    fn problems_have_a_path_and_a_line() {
        let at = |path: &str, line| (path.to_owned(), Some(line));
        assert_eq!(
            problems("[vad]\nsensitivty = 40\n"),
            [at("vad.sensitivty", 2)]
        );
        assert_eq!(
            problems("[vad]\nsensitivity = \"high\"\n"),
            [at("vad.sensitivity", 2)]
        );
        let channels = "[[channels]]\nindex = 1\nname = \"A\"\n\n[[channels]]\nindex = 1\n\
                        name = \"a\"\ncolor = \"red\"\n[ui]\nfont_scale = 9\n";
        assert_eq!(
            problems(channels),
            [
                at("channels[1].index", 6),
                at("channels[1].name", 7),
                at("channels[1].color", 8),
                at("ui.font_scale", 10),
            ]
        );
        // The path does not exist, so the line is the one of its block.
        assert_eq!(
            problems("version = 1\n\n[[channels]]\nindex = 4\n"),
            [at("channels[0].name", 3)]
        );
        assert_eq!(problems("\nversion = 99"), [at("version", 2)]);
        assert_eq!(
            problems("alerts.keywords = [\n  \"a\",\n  \"\",\n]"),
            [at("alerts.keywords[1]", 3)]
        );
    }

    #[test]
    fn syntax_errors_and_duplicate_keys_have_a_line() {
        assert_eq!(problems("[ui\nfont_scale = 1"), [(".".into(), Some(1))]);
        assert_eq!(
            problems("[vad]\nsensitivity = 1\nsensitivity = 2\n"),
            [(".".into(), Some(3))]
        );
        assert_eq!(
            problems("channels = []\n[[channels]]\nindex = 1\nname = \"A\"\n")[0].0,
            "."
        );
        let issue = &parse_toml("a = 1\na = 2").unwrap_err()[0];
        assert!(issue.message.contains("duplicate key"), "{issue}");
        // The path of the whole document says nothing to a reader. Others stay.
        assert!(issue.to_string().starts_with("line 2: TOML"), "{issue}");
        let issue = &parse_toml("ui.font_scale = 90").unwrap_err()[0];
        let named = "line 1: ui.font_scale: ";
        assert!(issue.to_string().starts_with(named), "{issue}");
    }

    #[test]
    fn numbers_must_be_finite_and_dates_quoted() {
        let text = "[ui]\nfont_scale = nan\n[[channels]]\nindex = 1\nname = 2027-01-01\n\
                    gate_dbfs = -inf\n";
        assert_eq!(
            problems(text),
            [
                ("ui.font_scale".into(), Some(2)),
                ("channels[0].name".into(), Some(5)),
                ("channels[0].gate_dbfs".into(), Some(6)),
            ]
        );
    }

    #[test]
    fn a_rendered_file_reads_back() {
        let mut config = Config::default();
        let file = render_toml(&config);
        assert!(file.starts_with("#:schema ./config.schema.json\n"));
        assert!(!file.contains("channels"), "{file}");
        assert_eq!(parse_toml(&file).unwrap(), config);
        assert_eq!(parse_toml("").unwrap(), config);

        let appended = format!("{file}\n[[channels]]\nindex = 1\nname = \"SM\"\n");
        assert_eq!(parse_toml(&appended).unwrap().channels.len(), 1);

        config.channels = vec![ChannelConfig::new(
            ChannelIndex::new(2).unwrap(),
            "Señal \"x\"",
        )];
        config.channels[0].gate_dbfs = Some(-45.0);
        config.vad.advanced.min_snr_db = Some(6.0);
        config.input.device = Some("coreaudio:DVS".into());
        assert_eq!(parse_toml(&render_toml(&config)).unwrap(), config);
        config.alerts.keywords = vec![Keyword {
            word: "FOH".into(),
            aliases: vec!["front of house".into()],
            exact: true,
        }];
        assert_eq!(parse_toml(&render_toml(&config)).unwrap(), config);
        config.alerts.keywords.clear();
        assert_eq!(parse_toml(&render_toml(&config)).unwrap(), config);
    }

    const SHOW: &str = "# my show\n[vad]\n# booth is quiet\nsensitivity = 40 # was 50\n\n\
        [alerts]\nkeywords = [\n    \"audio\",\n]\n\n\
        # Stage left\n[[channels]]\nindex = 2 # DVS 2\nname = \"SM\"\nenabled = true\n\n\
        # The boss\n[[channels]]\nindex = 1\nname = \"Director\" # Ana\n\n\
        [ui]\nfont_scale = 1.5\n";

    #[test]
    fn an_edit_changes_only_what_differs() {
        let edited = patched(SHOW, json!({"vad": {"sensitivity": 60}}));
        assert_eq!(edited, SHOW.replace("sensitivity = 40", "sensitivity = 60"));
        assert_eq!(patched(SHOW, json!({"ui": {"font_scale": 1.5}})), SHOW);

        let edited = patched(
            SHOW,
            json!({"alerts": {"keywords": ["foh", {"word": "x", "aliases": ["y"]}],
                   "sound": {"volume": 0.2}}, "ui": {"font_scale": null}}),
        );
        assert!(edited.contains("\n    \"foh\",\n    { word"), "{edited}");
        assert!(edited.contains("[alerts.sound]\nvolume = 0.2"), "{edited}");
        assert!(!edited.contains("font_scale"), "{edited}");
        assert!(edited.contains("# booth is quiet"), "{edited}");
    }

    #[test]
    fn channels_keep_their_comments_when_the_list_changes() {
        let edited = patched(
            SHOW,
            json!({"channels": [
                {"index": 1, "name": "Boss"},
                {"index": 2, "name": "SM", "color": "#112233"},
                {"color": "#000000", "index": 7, "name": "LX"}
            ]}),
        );
        for part in [
            "# The boss\n[[channels]]\nindex = 1\nname = \"Boss\" # Ana",
            "# Stage left\n[[channels]]\nindex = 2 # DVS 2\nname = \"SM\"\nenabled = true\ncolor",
            "[[channels]]\nindex = 7\nname = \"LX\"\ncolor = \"#000000\"",
            "# my show",
        ] {
            assert!(edited.contains(part), "{part}\nis missing in\n{edited}");
        }
        let removed = patched(SHOW, json!({"channels": []}));
        assert!(!removed.contains("channels"), "{removed}");
        assert!(
            patched(&removed, json!({"channels": [{"index": 1, "name": "A"}]}))
                .contains("[[channels]]")
        );
    }

    #[test]
    fn other_ways_to_write_the_same_file_can_be_edited() {
        for text in [
            "vad.sensitivity = 40\nchannels = [{ index = 1, name = \"A\" }]\n",
            "vad = { sensitivity = 40 }\n[[alerts.keywords]]\nword = \"a\"\n",
            "[ui]\nfont_scale = 1\n[[channels]]\nindex = 1\nname = \"A\"",
            "",
        ] {
            patched(
                text,
                json!({
                    "vad": {"sensitivity": 70, "advanced": {"min_snr_db": 6}},
                    "alerts": {"keywords": ["b"], "sound": {"enabled": true}},
                    "channels": [{"index": 3, "name": "C"}, {"index": 1, "name": "B"}],
                }),
            );
        }
    }
}
