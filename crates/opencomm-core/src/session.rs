//! The message log: one file per session, plus the newest messages in memory.
//!
//! `sessions/<session id>.jsonl` is the source of truth, one [`LogRecord`] per line, append only.
//! Each line is written and flushed before the message is shown, because the app gets only 200 ms
//! when it quits and nothing at all when the power fails. The other formats in `logging.formats`
//! are written beside it, one entry per message. A damaged or unknown line is skipped with a log
//! entry when a file is read; it never stops the app.

use crate::{
    api::{ApiError, ErrorCode, ExportFormat, ExportReply, TranscriptQuery, TranscriptReply},
    config::LogFormat,
    model::{ChannelIndex, Message, MessageId, NewMessage, SessionId, SessionMeta},
    paths::AppPaths,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, fs::File, path::PathBuf, time::Duration};

/// Messages kept in memory for the UI and for agents.
pub const RECENT_MESSAGES: usize = 5000;

/// One line of a session file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogRecord {
    /// Always the first line.
    Session {
        id: SessionId,
        title: String,
        started_at: DateTime<Utc>,
        app_version: String,
    },
    Message(Message),
    /// The flag of an earlier message changed.
    Flag {
        id: MessageId,
        flagged: bool,
    },
    /// The session was closed. More records can follow when it was resumed.
    End {
        at: DateTime<Utc>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionLogOptions {
    pub formats: Vec<LogFormat>,
    /// The newest session goes on when its last record is younger than this, so a crash or a quick
    /// restart during a show does not split the log.
    pub resume_within: Duration,
}

impl Default for SessionLogOptions {
    fn default() -> Self {
        Self {
            formats: vec![LogFormat::Jsonl, LogFormat::Txt],
            resume_within: Duration::from_secs(2 * 60 * 60),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionLogError {
    #[error("no session {0}")]
    NoSession(SessionId),
    #[error("no message {0}")]
    NoMessage(MessageId),
    #[error("{action} {}: {source}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
}

impl From<SessionLogError> for ApiError {
    fn from(error: SessionLogError) -> Self {
        let code = match error {
            SessionLogError::Io { .. } => ErrorCode::Io,
            _ => ErrorCode::NotFound,
        };
        Self::new(code, error.to_string())
    }
}

/// Result of [`SessionLog::append`].
#[derive(Debug)]
pub struct Appended {
    pub message: Message,
    /// The message is valid and in memory also when saving failed (disk full): show it, and report
    /// this error once.
    pub saved: Result<(), SessionLogError>,
}

/// Owned by the controller thread.
pub struct SessionLog {
    paths: AppPaths,
    options: SessionLogOptions,
    current: SessionMeta,
    file: Option<File>,
    recent: VecDeque<Message>,
    last_id: MessageId,
}

impl SessionLog {
    /// Continues the newest session or starts one, and reads the newest [`RECENT_MESSAGES`] back,
    /// from older sessions too, so a client with an old `since_id` misses nothing.
    ///
    /// The next id is one above the highest id in any session file, also when the newest file is
    /// damaged or empty.
    pub fn open(
        paths: &AppPaths,
        options: SessionLogOptions,
        now: DateTime<Utc>,
    ) -> Result<Self, SessionLogError> {
        let _ = (paths, options, now);
        unimplemented!("opencomm-core, phase 2")
    }

    pub fn current(&self) -> &SessionMeta {
        &self.current
    }

    /// 0 before the first message.
    pub fn last_id(&self) -> MessageId {
        self.last_id
    }

    /// Newest messages, oldest first.
    pub fn recent(&self) -> &VecDeque<Message> {
        &self.recent
    }

    /// Applies to the current session from now on. A new format begins with the next message.
    pub fn set_formats(&mut self, formats: Vec<LogFormat>) {
        let _ = (formats, &mut self.options);
        unimplemented!("opencomm-core, phase 2")
    }

    /// Ends the current session and starts another. Without a title it gets the local date and time.
    /// When the new file cannot be created, the old session goes on.
    pub fn start_session(
        &mut self,
        title: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<&SessionMeta, SessionLogError> {
        let _ = (title, now, &self.paths);
        unimplemented!("opencomm-core, phase 2")
    }

    /// Gives the message the next id, writes it, flushes, and keeps it in memory. After a write
    /// error the next call opens the file again.
    pub fn append(&mut self, message: NewMessage) -> Appended {
        let _ = (message, &mut self.file);
        unimplemented!("opencomm-core, phase 2")
    }

    /// For any session. Returns the changed message.
    pub fn set_flagged(
        &mut self,
        id: MessageId,
        flagged: bool,
    ) -> Result<Message, SessionLogError> {
        let _ = (id, flagged);
        unimplemented!("opencomm-core, phase 2")
    }

    /// Messages for `get_transcript`, from memory and, for an older `since_id`, from disk. Oldest
    /// first. With `since_id` or `since_ms` the first matches count, otherwise the newest.
    ///
    /// `next_since_id` is the id of the last returned message, or, when nothing more matches,
    /// [`last_id`](Self::last_id), so that filtered messages are not looked at again.
    ///
    /// `resolve_channel` turns a sender name into a channel. A name without a channel matches
    /// messages by their stored sender.
    pub fn query(
        &self,
        query: &TranscriptQuery,
        resolve_channel: impl Fn(&str) -> Option<ChannelIndex>,
    ) -> Result<TranscriptReply, SessionLogError> {
        let _ = (query, resolve_channel);
        unimplemented!("opencomm-core, phase 2")
    }

    /// Newest first.
    pub fn sessions(&self) -> Result<Vec<SessionMeta>, SessionLogError> {
        unimplemented!("opencomm-core, phase 2")
    }

    /// Writes `sessions/exports/<session id>.<ext>` and replaces an older export. The caller cannot
    /// choose the path. txt and csv use local time; csv is safe to open in a spreadsheet (a cell
    /// never starts a formula); srt times count from the start of the session.
    pub fn export(
        &self,
        session: Option<&SessionId>,
        format: ExportFormat,
    ) -> Result<ExportReply, SessionLogError> {
        let _ = (session, format);
        unimplemented!("opencomm-core, phase 2")
    }

    /// Writes 16 kHz mono 16 bit audio to `clips/<session id>/<message id>.wav`.
    pub fn save_clip(&self, message: &Message, audio: &[f32]) -> Result<PathBuf, SessionLogError> {
        let _ = (message, audio);
        unimplemented!("opencomm-core, phase 2")
    }

    /// Marks the session as ended. Called when the app quits.
    pub fn close(&mut self, now: DateTime<Utc>) -> Result<(), SessionLogError> {
        let _ = now;
        unimplemented!("opencomm-core, phase 2")
    }
}
