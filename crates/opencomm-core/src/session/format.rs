//! The readable forms of a session: txt, csv, srt.

use crate::model::{Message, MessageKind, SessionMeta};
use chrono::{DateTime, Local, Utc};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextFormat {
    Txt,
    Csv,
    Srt,
}

impl TextFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Csv => "csv",
            Self::Srt => "srt",
        }
    }

    /// Written once, at the start of a file.
    pub fn header(self, session: &SessionMeta) -> String {
        match self {
            Self::Txt => format!(
                "{}\n{} ({})\n\n",
                one_line(&session.title),
                local(session.started_at),
                utc_offset(session.started_at)
            ),
            // Without the byte order mark, Excel shows "micrófono" as "micrÃ³fono".
            Self::Csv => {
                "\u{feff}id,time,utc_offset,channel,sender,kind,language,text,duration_ms,keywords,flagged,unclear\r\n"
                    .into()
            }
            Self::Srt => String::new(),
        }
    }

    /// `previous` is the message before in the same file. `number` counts the entries of the file
    /// from 1.
    pub fn entry(
        self,
        session: &SessionMeta,
        previous: Option<&Message>,
        message: &Message,
        number: u64,
    ) -> String {
        match self {
            Self::Txt => format!(
                "{}{}  {}{}: {}{}\n",
                offset_change(
                    previous.map_or(session.started_at, |m| m.time),
                    message.time
                ),
                local(message.time),
                if message.flagged { "* " } else { "" },
                one_line(&message.sender),
                unclear_tag(message),
                one_line(message.readable_text())
            ),
            Self::Csv => csv_row(message),
            Self::Srt => {
                let (start, end) = cue(session, message);
                format!(
                    "{number}\n{} --> {}\n{}: {}{}\n\n",
                    srt_time(start),
                    srt_time(end),
                    // An arrow in the text would look like the time line of a cue.
                    one_line(&message.sender).replace("-->", "->"),
                    unclear_tag(message),
                    one_line(message.readable_text()).replace("-->", "->")
                )
            }
        }
    }
}

/// A reader must not take a bad guess of the speech model for what was said.
fn unclear_tag(message: &Message) -> &'static str {
    // The placeholder for a message without text says it already.
    if message.unclear && !message.not_understood() {
        "[unclear] "
    } else {
        ""
    }
}

fn local(time: DateTime<Utc>) -> String {
    let local = time.with_timezone(&Local);
    local.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// In its own column, because a spreadsheet does not read a time with an offset as a time, and would
/// take "-04:00" for a formula.
fn utc_offset(time: DateTime<Utc>) -> String {
    format!("UTC{}", time.with_timezone(&Local).format("%:z"))
}

/// When summer time ends, the same hour comes twice.
fn offset_change(before: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let offset = utc_offset(now);
    if offset == utc_offset(before) {
        String::new()
    } else {
        format!("--- from here on the times are {offset} ---\n")
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn csv_row(message: &Message) -> String {
    let kind = match message.kind {
        MessageKind::Speech => "speech",
        MessageKind::System => "system",
    };
    let language = serde_json::to_value(message.language).unwrap_or_default();
    let mut keywords: Vec<&str> = Vec::new();
    for hit in &message.keywords {
        if !keywords.contains(&hit.keyword.as_str()) {
            keywords.push(&hit.keyword);
        }
    }
    let channel = message.channel.map(|channel| channel.to_string());
    format!(
        "{},{},{},{},{},{kind},{},{},{},{},{},{}\r\n",
        message.id,
        local(message.time),
        utc_offset(message.time),
        channel.unwrap_or_default(),
        csv_text(&message.sender),
        language.as_str().unwrap_or_default(),
        csv_text(message.readable_text()),
        message.duration_ms,
        csv_text(&keywords.join("; ")),
        message.flagged,
        message.unclear
    )
}

/// Quoted, and never a formula: a spreadsheet would run `=HYPERLINK(...)` that somebody spoke or
/// typed. An apostrophe in front makes it text.
fn csv_text(text: &str) -> String {
    let text = one_line(text);
    let formula = text.starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠']);
    let apostrophe = if formula { "'" } else { "" };
    format!("\"{apostrophe}{}\"", text.replace('"', "\"\""))
}

/// A cue shorter than this cannot be read.
const MIN_CUE_MS: i64 = 1500;

/// Milliseconds from the start of the session.
fn cue(session: &SessionMeta, message: &Message) -> (i64, i64) {
    let start = (message.time - session.started_at)
        .num_milliseconds()
        .max(0);
    (
        start,
        start + i64::from(message.duration_ms).max(MIN_CUE_MS),
    )
}

fn srt_time(ms: i64) -> String {
    let (seconds, ms) = (ms / 1000, ms % 1000);
    let mut text = String::new();
    // Writing to a String cannot fail.
    let _ = write!(
        text,
        "{:02}:{:02}:{:02},{ms:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    text
}
