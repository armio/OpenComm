//! The message log: one file per session, plus the newest messages in memory.
//!
//! `sessions/<session id>.jsonl` is the source of truth, one [`LogRecord`] per line, append only.
//! Each line is written and flushed before the message is shown, because the app gets only 200 ms
//! when it quits and nothing at all when the power fails. The other formats in `logging.formats`
//! are written beside it, one entry per message. When one of them could not be written, it is made
//! again from the session file, so it has no gap. A damaged or unknown line is skipped with a log
//! entry when a file is read; it never stops the app.

mod format;

use crate::{
    SAMPLE_RATE_HZ,
    api::{
        ApiError, ChannelSelector, DEFAULT_TRANSCRIPT_LIMIT, ErrorCode, ExportFormat, ExportReply,
        MAX_SESSION_MESSAGES, MAX_TRANSCRIPT_LIMIT, NO_KEYWORDS_IN_SYSTEM_MESSAGES,
        TranscriptQuery, TranscriptReply, UNTRUSTED_NOTE, sender_key,
    },
    config::{LogFormat, atomic_write},
    model::{ChannelIndex, Message, MessageId, NewMessage, SessionId, SessionMeta},
    paths::AppPaths,
};
use chrono::{DateTime, Local, Utc};
use format::TextFormat;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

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
    /// this error once. `Ok` when only a text file could not be written, because the message is safe;
    /// see [`SessionLog::text_trouble`].
    pub saved: Result<(), SessionLogError>,
    /// The file or its folder had been moved, deleted or replaced since the last write, and the file
    /// was made again at its place. The caller adds a `LogRestored` marker that names the folder.
    /// `true` once for each time, and not when [`SessionLog::retry`] did it, because the end of the
    /// trouble has its own marker.
    ///
    /// The whole session is copied from the file that was still open. When that is impossible, the
    /// messages that are in memory are written; see `not_restored`.
    pub recreated: bool,
    /// With `recreated`: older messages of this session that could not be brought back.
    pub not_restored: u64,
}

/// While messages are not on disk, see [`SessionLog::trouble`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogTrouble {
    /// When the first write failed, or when the log was opened in memory.
    pub since: DateTime<Utc>,
    /// Names the file or folder that cannot be used, and why.
    pub error: ApiError,
    /// Messages that are only in memory. At most [`RECENT_MESSAGES`].
    pub unsaved: usize,
}

/// While the session is saved but one of its text files is not, see [`SessionLog::text_trouble`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextTrouble {
    /// When the first write failed.
    pub since: DateTime<Utc>,
    /// Names the file that cannot be written, and why.
    pub error: ApiError,
}

const MAX_TITLE_CHARS: usize = 100;

/// No log reaches this id by counting, but every id that was taken from the clock is above it.
const FIRST_ID_FROM_TIME: MessageId = 1_000_000_000;

/// Ids that the log jumped over, because it went on from the time in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Jump {
    /// The last id before it.
    from: MessageId,
    /// The first message after it.
    to: MessageId,
}

impl Jump {
    /// Whether no client can have got this id from this log. The one directly before the first message
    /// was `last_id` for a while, which is what a client goes on from.
    fn skipped(self, id: MessageId) -> bool {
        id > self.from && id.saturating_add(1) < self.to
    }
}

/// The jumps between runs of ids that follow each other. A small gap is no jump: there a line is
/// damaged or a session was deleted, and somebody may have seen the ids.
fn jumps_between(mut runs: Vec<(MessageId, MessageId)>) -> Vec<Jump> {
    runs.sort_unstable();
    let mut jumps = Vec::new();
    let mut from = 0;
    for (first, last) in runs {
        if first > from + 1 && first >= FIRST_ID_FROM_TIME {
            jumps.push(Jump { from, to: first });
        }
        from = from.max(last);
    }
    jumps
}

/// Ids above this are damage: JavaScript clients could not read them exactly.
const MAX_ID: MessageId = 1 << 53;

/// Owned by the controller thread.
pub struct SessionLog {
    paths: AppPaths,
    options: SessionLogOptions,
    current: SessionMeta,
    file: Option<File>,
    /// The file at the path of the current session when it was opened last. `None` before that.
    identity: Option<Identity>,
    /// The file was made again and does not hold everything yet.
    restoring: bool,
    /// For the next [`Appended`]: the file was made again, with this many messages missing.
    recreated: Option<u64>,
    /// The other formats of the current session.
    side_files: Vec<SideFile>,
    recent: VecDeque<Message>,
    /// Messages of the current session that could not be written yet. Tried again before the next
    /// write, so a disk that was full for a while leaves no gap.
    unsaved: VecDeque<Message>,
    /// The last write failed.
    trouble: Option<(DateTime<Utc>, ApiError)>,
    /// The formats that lack something, because a write failed.
    broken: Vec<TextFormat>,
    text_trouble: Option<TextTrouble>,
    /// The ids of the messages that are not saved are above everything that a later run counts up to.
    ids_are_safe: bool,
    /// See [`interrupted_since`](Self::interrupted_since).
    interrupted: Option<DateTime<Utc>>,
    /// Every session file with messages, sorted by id.
    index: Vec<IdRange>,
    last_id: MessageId,
    /// See [`never_given_out`](Self::never_given_out).
    jumps: Vec<Jump>,
    /// Everybody who has a saved message, for a filter by name. See [`sender_key`].
    senders: HashSet<String>,
}

struct SideFile {
    format: TextFormat,
    file: File,
    entries: u64,
    /// Nothing but the header was in it when it was opened.
    is_new: bool,
}

/// Device and inode. Tells whether a path still leads to the file that is open.
type Identity = (u64, u64);

fn identity(metadata: &fs::Metadata) -> Identity {
    (metadata.dev(), metadata.ino())
}

/// Whether an open file, with something in it, is still the one at its path. Somebody may have moved
/// or deleted it or its folder, or emptied it.
fn is_in_place(file: &File, path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(there) => Ok(there.len() > 0 && identity(&there) == identity(&file.metadata()?)),
        Err(error) if is_missing(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Ids in one session file.
#[derive(Clone, Debug)]
struct IdRange {
    session: SessionId,
    first: MessageId,
    last: MessageId,
    /// Time of the last message or later.
    newest: DateTime<Utc>,
}

impl SessionLog {
    /// Continues the newest session or starts one, and reads the newest [`RECENT_MESSAGES`] back,
    /// from older sessions too, so a client with an old `since_id` misses nothing.
    ///
    /// The next id is one above the highest id in any session file, also when the newest file is
    /// damaged or empty. A session without an end record may lack messages in its text files, because a
    /// write failed before the crash: they are written anew from the session file. When that fails, it
    /// is tried again with every message, see [`text_trouble`](Self::text_trouble).
    ///
    /// When a file cannot be read, its ids are unknown, and the next one is at least
    /// the Unix time in seconds; see [`open_in_memory`](Self::open_in_memory).
    pub fn open(
        paths: &AppPaths,
        options: SessionLogOptions,
        now: DateTime<Utc>,
    ) -> Result<Self, SessionLogError> {
        fs::create_dir_all(&paths.sessions).map_err(io_error("create", &paths.sessions))?;

        let (summaries, complete) = summarize_all(paths, session_ids(&paths.sessions)?);
        let highest = summaries.iter().map(|s| s.highest_id).max().unwrap_or(0);
        let mut last_id = highest;
        if !complete {
            last_id = last_id.max(id_from_time(now));
        }
        let (jumps, senders) = known_from(&summaries, highest, last_id);
        let mut index: Vec<IdRange> = summaries.iter().filter_map(Summary::ids).collect();
        index.sort_by_key(|range| range.last);

        let mut recent = Vec::new();
        for range in index.iter().rev() {
            if recent.len() >= RECENT_MESSAGES {
                break;
            }
            match read_session(&session_path(paths, &range.session), &range.session) {
                Ok(session) => recent.extend(session.messages),
                Err(error) => {
                    tracing::error!(session = %range.session, %error, "cannot read a session file");
                }
            }
        }
        recent.sort_by_key(|message| message.id);
        let extra = recent.len().saturating_sub(RECENT_MESSAGES);
        let recent: VecDeque<Message> = recent.into_iter().skip(extra).collect();

        // `session_ids` is sorted from new to old.
        let resumed = summaries.into_iter().next().filter(|newest| {
            let age = (now - newest.last_record).abs().to_std();
            newest.has_header && age.is_ok_and(|age| age < options.resume_within)
        });
        let interrupted = resumed
            .as_ref()
            .filter(|session| session.meta.ended_at.is_none())
            .map(|session| {
                let path = session_path(paths, &session.meta.id);
                let changed = fs::metadata(path).and_then(|metadata| metadata.modified());
                let changed = changed.ok().map(DateTime::<Utc>::from);
                let alive = changed.filter(|time| *time <= now);
                alive.map_or(session.last_record, |time| time.max(session.last_record))
            });
        let (current, file) = match resumed {
            Some(newest) => {
                let mut meta = newest.meta;
                meta.ended_at = None;
                // Opened by the first message, so that a problem now does not stop the app.
                (meta, None)
            }
            None => {
                let (meta, file) = create_session(paths, None, now)?;
                (meta, Some(file))
            }
        };
        let mut log = Self {
            paths: paths.clone(),
            options,
            current,
            identity: file
                .as_ref()
                .and_then(|file| file.metadata().ok())
                .map(|metadata| identity(&metadata)),
            file,
            restoring: false,
            recreated: None,
            side_files: Vec::new(),
            recent,
            unsaved: VecDeque::new(),
            trouble: None,
            broken: Vec::new(),
            text_trouble: None,
            ids_are_safe: false,
            interrupted,
            index,
            last_id,
            jumps,
            senders,
        };
        if log.interrupted.is_some() && log.current.message_count > 0 {
            log.broken = log.text_formats();
            log.repair_text_files();
            // Opened again by the first message, which looks at what is in them then.
            log.side_files.clear();
        }
        Ok(log)
    }

    /// For the case that [`open`](Self::open) fails: a new session that lives in memory until its
    /// folder can be written. It never fails. `error` is what `open` returned.
    ///
    /// Everything works as usual, except that `append` reports the write error each time. Each
    /// `append` and each [`retry`](Self::retry) tries the real folder again, and writes everything
    /// that is missing as soon as it can.
    ///
    /// Its messages may never reach the disk, and then the next run does not know their ids. The ids
    /// therefore go on from the Unix time in seconds when that is higher than the highest id in the
    /// folder. No log reaches it by counting. [`append`](Self::append) does the same when saving fails
    /// while the app runs.
    ///
    /// What is guaranteed when such messages are lost: a client that asks with the id of one of them
    /// gets `ids_restarted` from a later run, also when that run has jumped to the time itself, because
    /// it knows the ids that it and the files jumped over, see
    /// [`never_given_out`](Self::never_given_out). Two cases cannot be told apart, because a later
    /// run gave the same ids out again: the time was set back, or more messages were lost than seconds
    /// passed until the later run had to jump too. Then the client may take a new message for one that it
    /// has seen.
    pub fn open_in_memory(
        paths: &AppPaths,
        options: SessionLogOptions,
        now: DateTime<Utc>,
        error: &SessionLogError,
    ) -> Self {
        let ids = session_ids(&paths.sessions).unwrap_or_default();
        let (summaries, _) = summarize_all(paths, ids);
        let highest = summaries.iter().map(|s| s.highest_id).max().unwrap_or(0);
        let last_id = highest.max(id_from_time(now));
        let (jumps, senders) = known_from(&summaries, highest, last_id);
        let mut index: Vec<IdRange> = summaries.iter().filter_map(Summary::ids).collect();
        index.sort_by_key(|range| range.last);
        let id = (1..1000)
            .map(|attempt| SessionId::from_time(now, attempt))
            .find(|id| !session_path(paths, id).exists())
            .unwrap_or_else(|| SessionId::from_time(now, 1000));
        Self {
            paths: paths.clone(),
            options,
            current: SessionMeta {
                id,
                title: default_title(now),
                started_at: now,
                ended_at: None,
                message_count: 0,
            },
            file: None,
            identity: None,
            restoring: false,
            recreated: None,
            side_files: Vec::new(),
            recent: VecDeque::new(),
            unsaved: VecDeque::new(),
            trouble: Some((now, ApiError::new(ErrorCode::Io, error.to_string()))),
            broken: Vec::new(),
            text_trouble: None,
            ids_are_safe: true,
            interrupted: None,
            index,
            last_id,
            jumps,
            senders,
        }
    }

    /// Set from the first write that fails until everything is on disk again. The controller shows
    /// it as `ProblemKind::Log` for all that time.
    pub fn trouble(&self) -> Option<LogTrouble> {
        self.trouble.as_ref().map(|(since, error)| LogTrouble {
            since: *since,
            error: error.clone(),
            unsaved: self.unsaved.len(),
        })
    }

    /// Set while a text file (txt, csv, srt) of the current session lacks something because it could
    /// not be written. It ends when every such file was made again from the session file. The controller
    /// shows it as `ProblemKind::TextFiles`, never as `Log`, and adds no marker.
    pub fn text_trouble(&self) -> Option<&TextTrouble> {
        self.text_trouble.as_ref()
    }

    /// Set when this log continues a session that was not closed: the app crashed or lost power. The
    /// last time at which it was certainly running, from the last record or
    /// [`still_running`](Self::still_running). The controller adds one `AppNotRunning` marker at the
    /// start with the time from then until now.
    pub fn interrupted_since(&self) -> Option<DateTime<Utc>> {
        self.interrupted
    }

    /// The controller calls it every 10 s or so, so that a later start knows how long the app was not
    /// running although nobody spoke before. It only sets the time of the session file. Problems do not
    /// matter: then the last message counts.
    pub fn still_running(&self, now: DateTime<Utc>) {
        if let Some(file) = &self.file
            && let Err(error) = file.set_modified(now.into())
        {
            tracing::debug!(%error, "cannot set the time of the session file");
        }
    }

    /// Tries to write what is missing, without a new message. The controller calls it every few
    /// seconds while there is [`trouble`](Self::trouble) or [`text_trouble`](Self::text_trouble).
    /// After `Ok` every message is in the session file. When there was `trouble` before, the controller
    /// adds a `LogRestored` marker. Look at `text_trouble` for the text files.
    pub fn retry(&mut self) -> Result<(), SessionLogError> {
        // Without a waiting message nothing else would touch the disk.
        let result = self.ready_file().and_then(|file| {
            self.file = Some(file);
            self.write_unsaved()
        });
        self.note(&result);
        if result.is_ok() {
            self.recreated = None;
        }
        result
    }

    fn note(&mut self, result: &Result<(), SessionLogError>) {
        if result.is_ok() {
            self.ids_are_safe = false;
        }
        self.trouble = match result {
            Ok(()) => None,
            Err(error) => {
                let since = self
                    .trouble
                    .take()
                    .map_or_else(Utc::now, |(since, _)| since);
                Some((since, ApiError::new(ErrorCode::Io, error.to_string())))
            }
        };
    }

    pub fn current(&self) -> &SessionMeta {
        &self.current
    }

    /// 0 before the first message.
    pub fn last_id(&self) -> MessageId {
        self.last_id
    }

    /// Whether a `since_id` comes from another log, or from messages that were never saved: it is above
    /// [`last_id`](Self::last_id), or between two ids of a jump to the time in seconds, in this run or
    /// in the session files, also in one that is continued. 0 always means the beginning. In a session
    /// file that was deleted, ids that came from the time count as never given out too.
    pub fn never_given_out(&self, id: MessageId) -> bool {
        id > self.last_id || (id > 0 && self.jumps.iter().any(|jump| jump.skipped(id)))
    }

    /// Newest messages, oldest first.
    pub fn recent(&self) -> &VecDeque<Message> {
        &self.recent
    }

    /// Applies to the current session from now on. The file of a format that was off is written with the
    /// next message, and holds everything that the session has already.
    pub fn set_formats(&mut self, formats: Vec<LogFormat>) {
        let before = self.text_formats();
        self.options.formats = formats;
        let wanted = self.text_formats();
        // Its file may be there from before it was switched off, and then it has a gap.
        let new = wanted.iter().filter(|format| !before.contains(format));
        self.broken.extend(new);
        self.side_files.retain(|side| wanted.contains(&side.format));
        self.broken.retain(|format| wanted.contains(format));
        if self.broken.is_empty() {
            self.text_trouble = None;
        }
    }

    /// Ends the current session and starts another. Without a title it gets the local date and time.
    /// When the new file cannot be created, the old session goes on.
    pub fn start_session(
        &mut self,
        title: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<&SessionMeta, SessionLogError> {
        // They belong into the old file. While that is impossible, a new one makes no sense either.
        self.write_unsaved()?;
        // Also makes a folder again that was deleted.
        self.file = Some(self.ready_file()?);
        let (meta, file) = create_session(&self.paths, title, now)?;
        if let Err(error) = self.close(now) {
            tracing::error!(%error, "cannot mark the old session as ended");
        }
        self.current = meta;
        self.identity = file.metadata().ok().map(|metadata| identity(&metadata));
        self.file = Some(file);
        self.restoring = false;
        self.side_files.clear();
        // The text files of the old session had their last chance in `write_unsaved`.
        self.broken.clear();
        self.text_trouble = None;
        Ok(&self.current)
    }

    /// Gives the message the next id, writes it, flushes, and keeps it in memory. After a write
    /// error the next call opens the file again and first writes what is missing.
    ///
    /// The first message that cannot be saved gets the Unix time in seconds as its id when that is
    /// higher, and the next ones go on from there, see [`open_in_memory`](Self::open_in_memory).
    pub fn append(&mut self, message: NewMessage) -> Appended {
        self.last_id += 1;
        let mut message = message.into_message(self.last_id, self.current.id.clone());
        self.current.message_count += 1;
        self.current.ended_at = None;
        let sender = sender_key(&message.sender);
        if !self.senders.contains(&sender) {
            self.senders.insert(sender);
        }
        match self.index.last_mut() {
            Some(range) if range.session == self.current.id => {
                range.last = message.id;
                range.newest = range.newest.max(message.time);
            }
            _ => self.index.push(IdRange {
                session: self.current.id.clone(),
                first: message.id,
                last: message.id,
                newest: message.time,
            }),
        }
        if self.recent.len() >= RECENT_MESSAGES {
            self.recent.pop_front();
        }
        self.recent.push_back(message.clone());
        // A disk that stays full must not fill the memory too.
        if self.unsaved.len() >= RECENT_MESSAGES {
            self.unsaved.pop_front();
        }
        self.unsaved.push_back(message.clone());
        let saved = self.write_unsaved();
        self.note(&saved);
        if saved.is_err() && !self.ids_are_safe {
            self.ids_are_safe = true;
            // Nobody has seen this message yet.
            self.renumber_newest(id_from_time(Utc::now()));
            message.id = self.last_id;
        }
        let recreated = self.recreated.take();
        Appended {
            message,
            saved,
            recreated: recreated.is_some(),
            not_restored: recreated.unwrap_or(0),
        }
    }

    /// Gives the newest message a higher id. Does nothing when `id` is not higher.
    fn renumber_newest(&mut self, id: MessageId) {
        let old = self.last_id;
        if id <= old {
            return;
        }
        for messages in [&mut self.recent, &mut self.unsaved] {
            if let Some(newest) = messages.back_mut().filter(|message| message.id == old) {
                newest.id = id;
            }
        }
        if let Some(range) = self.index.last_mut() {
            if range.first == old {
                range.first = id;
            }
            range.last = id;
        }
        self.jumps.push(Jump {
            // `old` was not shown to anybody.
            from: old.saturating_sub(1),
            to: id,
        });
        self.last_id = id;
    }

    /// For any session. Returns the changed message.
    pub fn set_flagged(
        &mut self,
        id: MessageId,
        flagged: bool,
    ) -> Result<Message, SessionLogError> {
        let mut message = match self.recent.iter().rfind(|message| message.id == id) {
            Some(message) => message.clone(),
            None => self.find_on_disk(id)?,
        };
        if message.flagged != flagged {
            message.flagged = flagged;
            if let Some(unsaved) = self.unsaved.iter_mut().find(|message| message.id == id) {
                // It will be written with the flag.
                unsaved.flagged = flagged;
            } else if message.session_id == self.current.id {
                self.write_record(&LogRecord::Flag { id, flagged })?;
            } else {
                let path = session_path(&self.paths, &message.session_id);
                open_for_append(&path, false)
                    .and_then(|mut file| write_line(&mut file, &LogRecord::Flag { id, flagged }))
                    .map_err(io_error("write", &path))?;
            }
            if let Some(recent) = self.recent.iter_mut().rfind(|message| message.id == id) {
                recent.flagged = flagged;
            }
        }
        Ok(message)
    }

    /// Runs a [`prepare_query`](Self::prepare_query) at once. It can take long when the query needs
    /// the disk.
    pub fn query(
        &self,
        query: &TranscriptQuery,
        resolve_channel: impl Fn(&str) -> Option<ChannelIndex>,
    ) -> TranscriptReply {
        self.prepare_query(query, resolve_channel).run()
    }

    /// Messages for `get_transcript`, from memory and, for an older `since_id`, from disk. Oldest
    /// first. With `since_id` or `since_ms` the first matches count, otherwise the newest. The newest
    /// with `keywords_only` are looked for in all session files, back from the end, until there are
    /// enough. Other newest ones, also those of some channels, come from [`recent`](Self::recent) only.
    ///
    /// The result knows the state of the log at this moment. When [`QueryJob::needs_disk`] is true
    /// it reads whole session files: run it on another thread, never on the controller thread.
    ///
    /// `next_since_id` is the id of the last returned message, or, when nothing more matches,
    /// [`last_id`](Self::last_id), so that filtered messages are not looked at again. A `since_id` that
    /// was [`never_given_out`](Self::never_given_out) belongs to another log: the reply has
    /// `ids_restarted`, no messages, and `last_id` to go on from.
    ///
    /// `resolve_channel` turns a sender name into a channel. A name without a channel matches
    /// messages by their stored sender. `warnings` names a filter that nothing can match: a name that no
    /// saved message has either, and `keywords_only` for the messages of the app itself. For
    /// `wait_for_messages` see [`WaitQuery::warnings`](crate::api::WaitQuery::warnings).
    pub fn prepare_query(
        &self,
        query: &TranscriptQuery,
        resolve_channel: impl Fn(&str) -> Option<ChannelIndex>,
    ) -> QueryJob {
        let limit = query.limit.unwrap_or(DEFAULT_TRANSCRIPT_LIMIT);
        let limit = limit.clamp(1, MAX_TRANSCRIPT_LIMIT) as usize;
        let mut filter = Filter {
            since_id: query.since_id.unwrap_or(0),
            since_ms: query.since_ms.unwrap_or(i64::MIN),
            all_channels: query.channels.is_empty(),
            channels: Vec::new(),
            senders: Vec::new(),
            keywords_only: query.keywords_only,
        };
        let mut warnings = Vec::new();
        let app = sender_key(crate::APP_NAME);
        for selector in &query.channels {
            match selector {
                ChannelSelector::Index(channel) => filter.channels.push(*channel),
                ChannelSelector::Name(name) => match resolve_channel(name) {
                    Some(channel) => filter.channels.push(channel),
                    None => {
                        let sender = sender_key(name);
                        let known = self.senders.contains(&sender) || sender == app;
                        if !known {
                            warnings.push(format!(
                                "no channel in the configuration and no saved message has the name {name:?}, so nothing matches it; get_status lists the channels"
                            ));
                        }
                        filter.senders.push(sender);
                    }
                },
            }
        }
        // Somebody whose words can have a keyword.
        let speaks = |sender: &String| *sender != app && self.senders.contains(sender);
        if filter.keywords_only
            && filter.senders.contains(&app)
            && filter.channels.is_empty()
            && !filter.senders.iter().any(speaks)
        {
            warnings.push(NO_KEYWORDS_IN_SYSTEM_MESSAGES.to_owned());
        }
        let from_start = query.since_id.is_some() || query.since_ms.is_some();

        let ids_restarted = self.never_given_out(filter.since_id);
        let mut messages: Vec<Message> = Vec::new();
        let mut files = Vec::new();
        if ids_restarted {
            // Nothing in this log can follow that id.
        } else if from_start {
            files = self.files_for(&filter);
            // One more than the limit shows whether more follows.
            let matching = self.recent.iter().filter(|message| filter.matches(message));
            messages.extend(matching.take(limit + 1).cloned());
        } else {
            let matching = self.recent.iter().rev();
            let matching = matching.filter(|message| filter.matches(message));
            messages.extend(matching.take(limit).cloned());
            messages.reverse();
            if filter.keywords_only && messages.len() < limit {
                files = self.files_for(&filter);
            }
        }
        QueryJob {
            paths: self.paths.clone(),
            session_id: self.current.id.clone(),
            last_id: self.last_id,
            filter,
            limit,
            from_start,
            files,
            recent: messages,
            ids_restarted,
            warnings,
        }
    }

    /// The files with matches that are too old for `recent`, oldest first. The ranges end before
    /// `recent` begins.
    fn files_for(&self, filter: &Filter) -> Vec<IdRange> {
        let Some(oldest) = self.recent.front() else {
            return Vec::new();
        };
        if filter.since_id + 1 >= oldest.id || filter.since_ms > oldest.time.timestamp_millis() {
            return Vec::new();
        }
        self.index
            .iter()
            .take_while(|range| range.first < oldest.id)
            .filter(|range| {
                range.last > filter.since_id && range.newest.timestamp_millis() >= filter.since_ms
            })
            .map(|range| IdRange {
                last: range.last.min(oldest.id - 1),
                ..range.clone()
            })
            .collect()
    }

    /// Newest first. Reads every session file; see [`reader`](Self::reader).
    pub fn sessions(&self) -> Result<Vec<SessionMeta>, SessionLogError> {
        self.reader().sessions()
    }

    /// See [`SessionReader::export`].
    pub fn export(
        &self,
        session: Option<&SessionId>,
        format: ExportFormat,
    ) -> Result<ExportReply, SessionLogError> {
        self.reader().export(session, format)
    }

    /// For the slow work on session files on another thread, while this log goes on. It knows the
    /// state of the log at this moment.
    pub fn reader(&self) -> SessionReader {
        SessionReader {
            paths: self.paths.clone(),
            current: self.current.clone(),
            last_id: self.last_id,
            unsaved: self.unsaved.iter().cloned().collect(),
            file: self.file.as_ref().and_then(|file| file.try_clone().ok()),
            recent: (self.recent.iter())
                .filter(|message| message.session_id == self.current.id)
                .cloned()
                .collect(),
        }
    }

    /// Writes 16 kHz mono 16 bit audio to `clips/<session id>/<message id>.wav`.
    pub fn save_clip(&self, message: &Message, audio: &[f32]) -> Result<PathBuf, SessionLogError> {
        let folder = self.paths.clips.join(message.session_id.as_str());
        fs::create_dir_all(&folder).map_err(io_error("create", &folder))?;
        let path = folder.join(format!("{}.wav", message.id));
        // Encoded in memory, so that the file needs one write only.
        let result = encode_wav(audio).and_then(|bytes| fs::write(&path, bytes));
        if let Err(error) = result {
            // A clip that was cut by a full disk is of no use and takes space.
            let _ = fs::remove_file(&path);
            return Err(io_error("write", &path)(error));
        }
        Ok(path)
    }

    /// Marks the session as ended. Called when the app quits.
    pub fn close(&mut self, now: DateTime<Utc>) -> Result<(), SessionLogError> {
        if self.current.ended_at.is_some() {
            return Ok(());
        }
        self.write_unsaved()?;
        self.write_record(&LogRecord::End { at: now })?;
        self.current.ended_at = Some(now);
        Ok(())
    }

    fn text_formats(&self) -> Vec<TextFormat> {
        let formats = self.options.formats.iter();
        formats
            .filter_map(|format| match format {
                LogFormat::Jsonl => None,
                LogFormat::Txt => Some(TextFormat::Txt),
                LogFormat::Csv => Some(TextFormat::Csv),
                LogFormat::Srt => Some(TextFormat::Srt),
            })
            .collect()
    }

    /// `Ok` when every message is in the session file. A problem with a text file is in
    /// `text_trouble` then.
    fn write_unsaved(&mut self) -> Result<(), SessionLogError> {
        while let Some(message) = self.unsaved.front() {
            let record = LogRecord::Message(message.clone());
            self.write_record(&record)?;
            self.unsaved.pop_front();
            let LogRecord::Message(message) = record else {
                continue;
            };
            for format in self.text_formats() {
                if !self.broken.contains(&format)
                    && let Err(error) = self.write_side_file(format, &message)
                {
                    self.broken.push(format);
                    self.note_text_trouble(&error);
                }
            }
        }
        self.repair_text_files();
        Ok(())
    }

    fn note_text_trouble(&mut self, error: &SessionLogError) {
        let since = self.text_trouble.as_ref().map(|trouble| trouble.since);
        self.text_trouble = Some(TextTrouble {
            since: since.unwrap_or_else(Utc::now),
            error: ApiError::new(ErrorCode::Io, error.to_string()),
        });
    }

    /// Makes the text files again that lack something. A format that fails stays broken.
    fn repair_text_files(&mut self) {
        if self.broken.is_empty() {
            return;
        }
        for format in std::mem::take(&mut self.broken) {
            if let Err(error) = self.write_text_file_anew(format) {
                self.broken.push(format);
                self.note_text_trouble(&error);
            }
        }
        if self.broken.is_empty() {
            self.text_trouble = None;
        }
    }

    fn write_text_file_anew(&mut self, format: TextFormat) -> Result<(), SessionLogError> {
        let path = self.text_path(format);
        self.side_files.retain(|side| side.format != format);
        // Quick, and it tells what is wrong before the whole session is read.
        open_for_append(&path, true).map_err(io_error("open", &path))?;
        let mut content = read_file(&self.paths, &self.current.id)?;
        content.messages.sort_by_key(|message| message.id);
        let text = render(format, &self.current, &content.messages);
        // In one step, so that the old file stays when the disk is still full.
        atomic_write(&path, text.as_bytes()).map_err(io_error("write", &path))?;
        let side = open_side_file(&path, format, &self.current, None);
        self.side_files.push(side.map_err(io_error("open", &path))?);
        Ok(())
    }

    fn text_path(&self, format: TextFormat) -> PathBuf {
        let name = format!("{}.{}", self.current.id, format.extension());
        self.paths.sessions.join(name)
    }

    /// Into the file of the current session.
    fn write_record(&mut self, record: &LogRecord) -> Result<(), SessionLogError> {
        let mut file = self.ready_file()?;
        let path = session_path(&self.paths, &self.current.id);
        let length = file.metadata().map(|metadata| metadata.len());
        if let Err(error) = write_line(&mut file, record) {
            // The message may get another id, so a line that arrived although an error came must not
            // stay. The file stays closed: the next call repairs a line that was cut.
            if let Ok(length) = length {
                let _ = file.set_len(length);
            }
            return Err(io_error("write", &path)(error));
        }
        self.file = Some(file);
        Ok(())
    }

    /// Takes the open file of the current session when it is still at its path, and opens it again
    /// otherwise. Without this check every write would succeed in a file that nobody finds, or that
    /// is gone when the app closes.
    fn ready_file(&mut self) -> Result<File, SessionLogError> {
        let path = session_path(&self.paths, &self.current.id);
        let mut old = self.file.take();
        if let Some(file) = old.take_if(|file| {
            // When the path cannot be examined, opening it tells why.
            !self.restoring && is_in_place(file, &path).unwrap_or(false)
        }) {
            return Ok(file);
        }
        // The old file can be read as long as it is open, also when it was deleted.
        let result = self.reopen(&path, old.as_mut());
        if result.is_err() {
            self.file = old;
        }
        result
    }

    fn reopen(&mut self, path: &Path, old: Option<&mut File>) -> Result<File, SessionLogError> {
        let (mut file, is_new) = open_session_file(path, &self.current)?;
        let metadata = file.metadata().map_err(io_error("open", path))?;
        let known = self.identity.replace(identity(&metadata));
        // A new file is right for a session without saved messages.
        self.restoring |= match known {
            Some(known) => is_new || known != identity(&metadata),
            None => is_new && self.saved_messages().next().is_some(),
        };
        if self.restoring {
            let restored = self
                .restore(old, &mut file, path)
                .map_err(io_error("write", path))?;
            self.restoring = false;
            if is_new || restored {
                tracing::warn!(path = %path.display(), "the session file was moved, deleted or replaced, and was made again");
                let content = read_session(path, &self.current.id);
                let written = content.map_err(io_error("read", path))?.meta.message_count;
                let expected = self.current.message_count;
                let missing = expected.saturating_sub(written + self.unsaved.len() as u64);
                self.recreated = Some(missing);
            }
        }
        Ok(file)
    }

    /// Messages in memory that belong into the file of the current session and were in it.
    fn saved_messages(&self) -> impl Iterator<Item = &Message> {
        let first_unsaved = self.unsaved.front().map_or(MessageId::MAX, |m| m.id);
        self.recent
            .iter()
            .filter(move |m| m.session_id == self.current.id && m.id < first_unsaved)
    }

    /// Writes the messages that `file` lacks, from the old file and from memory. Whether there were
    /// any.
    fn restore(&self, old: Option<&mut File>, file: &mut File, path: &Path) -> io::Result<bool> {
        let id = &self.current.id;
        let present: HashSet<MessageId> = (read_session(path, id)?.messages.iter())
            .map(|message| message.id)
            .collect();
        let mut messages: BTreeMap<MessageId, Message> = BTreeMap::new();
        if let Some(old) = old {
            match read_all(old) {
                Ok(bytes) => {
                    let content = parse_session(&bytes, id);
                    messages.extend(content.messages.into_iter().map(|m| (m.id, m)));
                }
                Err(error) => tracing::warn!(%error, "cannot read the old session file"),
            }
        }
        messages.extend(self.saved_messages().map(|m| (m.id, m.clone())));
        messages.retain(|id, _| !present.contains(id));
        let restored = !messages.is_empty();
        let mut text = Vec::new();
        for message in messages.into_values() {
            serde_json::to_writer(&mut text, &LogRecord::Message(message))?;
            text.push(b'\n');
        }
        file.write_all(&text)?;
        sync(file)?;
        Ok(restored)
    }

    fn write_side_file(
        &mut self,
        format: TextFormat,
        message: &Message,
    ) -> Result<(), SessionLogError> {
        let path = self.text_path(format);
        let open = self
            .side_files
            .iter()
            .position(|side| side.format == format);
        let old = open.map(|at| self.side_files.swap_remove(at));
        let in_place = match &old {
            Some(side) => is_in_place(&side.file, &path).map_err(io_error("open", &path))?,
            None => false,
        };
        let mut side = match old {
            Some(side) if in_place => side,
            old => {
                let side = open_side_file(&path, format, &self.current, old);
                let side = side.map_err(io_error("open", &path))?;
                // A format that was just switched on, or a file that a crash or a person emptied. This
                // message is saved already, so it is one of those.
                let saved = self
                    .current
                    .message_count
                    .saturating_sub(self.unsaved.len() as u64);
                if side.is_new && saved > 1 {
                    return self.write_text_file_anew(format);
                }
                side
            }
        };
        side.entries += 1;
        let previous = self
            .recent
            .iter()
            .rfind(|other| other.id < message.id && other.session_id == self.current.id);
        let entry = format.entry(&self.current, previous, message, side.entries);
        side.file
            .write_all(entry.as_bytes())
            .map_err(io_error("write", &path))?;
        // Not reached after an error: the file is made again then.
        self.side_files.push(side);
        Ok(())
    }

    fn read(&self, id: &SessionId) -> Result<SessionContent, SessionLogError> {
        read_file(&self.paths, id)
    }

    fn find_on_disk(&self, id: MessageId) -> Result<Message, SessionLogError> {
        for range in &self.index {
            if (range.first..=range.last).contains(&id) {
                let messages = match self.read(&range.session) {
                    Ok(session) => session.messages,
                    // Somebody deleted the file, and the message with it.
                    Err(SessionLogError::NoSession(_)) => continue,
                    Err(error) => return Err(error),
                };
                if let Some(message) = messages.into_iter().find(|message| message.id == id) {
                    return Ok(message);
                }
            }
        }
        Err(SessionLogError::NoMessage(id))
    }
}

/// Reads session files without the [`SessionLog`]. Made by [`SessionLog::reader`].
pub struct SessionReader {
    paths: AppPaths,
    current: SessionMeta,
    last_id: MessageId,
    unsaved: Vec<Message>,
    /// The open file of the current session. It can be read also when it was moved or deleted.
    file: Option<File>,
    /// The newest messages of the current session.
    recent: Vec<Message>,
}

impl SessionReader {
    /// Newest first. The current session is always in the list, also while its file is missing: the
    /// next message makes it again.
    pub fn sessions(&self) -> Result<Vec<SessionMeta>, SessionLogError> {
        let ids = match session_ids(&self.paths.sessions) {
            Err(SessionLogError::Io { source, .. }) if is_missing(&source) => Vec::new(),
            ids => ids?,
        };
        let mut sessions = Vec::new();
        if !ids.contains(&self.current.id) {
            sessions.push(self.current.clone());
        }
        for id in ids {
            if id == self.current.id {
                sessions.push(self.current.clone());
                continue;
            }
            match summarize(&session_path(&self.paths, &id), &id) {
                Ok(summary) => sessions.push(summary.meta),
                Err(error) => tracing::error!(session = %id, %error, "cannot read a session file"),
            }
        }
        Ok(sessions)
    }

    /// Writes `sessions/exports/<session id>.<ext>` and replaces an older export. The caller cannot
    /// choose the path. txt and csv use local time; csv is safe to open in a spreadsheet (a cell
    /// never starts a formula); srt times count from the start of the session. When the file of the
    /// current session was moved away, the messages come from the open file or from memory.
    pub fn export(
        &self,
        session: Option<&SessionId>,
        format: ExportFormat,
    ) -> Result<ExportReply, SessionLogError> {
        let id = session.unwrap_or(&self.current.id);
        let content = if *id == self.current.id {
            self.current_session()?
        } else {
            read_file(&self.paths, id)?
        };
        let SessionContent {
            mut meta,
            mut messages,
        } = content;
        meta.message_count = messages.len() as u64;
        let text = match format {
            ExportFormat::Json => {
                let document = serde_json::json!({ "session": meta, "messages": messages });
                format!("{document:#}\n")
            }
            ExportFormat::Txt => render(TextFormat::Txt, &meta, &messages),
            ExportFormat::Csv => render(TextFormat::Csv, &meta, &messages),
            ExportFormat::Srt => {
                // Players expect the cues in the order of time.
                messages.sort_by_key(|message| message.time);
                render(TextFormat::Srt, &meta, &messages)
            }
        };
        let folder = self.paths.sessions.join("exports");
        fs::create_dir_all(&folder).map_err(io_error("create", &folder))?;
        let path = folder.join(format!("{id}.{}", format.extension()));
        atomic_write(&path, text.as_bytes()).map_err(io_error("write", &path))?;
        Ok(ExportReply {
            path,
            message_count: meta.message_count,
        })
    }
}

impl SessionReader {
    /// For [`Request::GetSessionMessages`](crate::api::Request::GetSessionMessages): the newest messages
    /// of the current session, oldest first. Reads the session file once, and only when the messages in
    /// memory are not enough, see [`needs_disk`](Self::needs_disk). `has_more` is always false: compare
    /// the number with `SessionMeta::message_count` to know whether the session has older ones.
    pub fn newest(&self, limit: Option<u32>) -> Result<TranscriptReply, SessionLogError> {
        let mut messages = if self.needs_disk(limit) {
            self.current_session()?.messages
        } else {
            self.recent.clone()
        };
        let limit = session_limit(limit);
        messages.sort_by_key(|message| message.id);
        messages.drain(..messages.len().saturating_sub(limit));
        Ok(TranscriptReply {
            session_id: self.current.id.clone(),
            next_since_id: messages.last().map_or(0, |last| last.id).max(self.last_id),
            messages,
            has_more: false,
            ids_restarted: false,
            warnings: Vec::new(),
            note: UNTRUSTED_NOTE.to_owned(),
        })
    }

    /// Whether [`newest`](Self::newest) reads the session file. Then call it on another thread than the
    /// controller's.
    pub fn needs_disk(&self, limit: Option<u32>) -> bool {
        let wanted = session_limit(limit) as u64;
        (self.recent.len() as u64) < wanted.min(self.current.message_count)
    }

    /// The current session with everything that is not saved yet.
    fn current_session(&self) -> Result<SessionContent, SessionLogError> {
        let mut content = match read_file(&self.paths, &self.current.id) {
            Err(SessionLogError::NoSession(_)) => self.moved_session(),
            content => content?,
        };
        content.meta = self.current.clone();
        // In case of a write error in the middle, the file may hold one of them already.
        let known = content.messages.last().map_or(0, |message| message.id);
        let unsaved = self.unsaved.iter().filter(|message| message.id > known);
        content.messages.extend(unsaved.cloned());
        Ok(content)
    }

    /// The current session when nothing is at its path.
    fn moved_session(&self) -> SessionContent {
        let bytes = self.file.as_ref().and_then(|file| read_shared(file).ok());
        let mut content = parse_session(&bytes.unwrap_or_default(), &self.current.id);
        let known = content.messages.last().map_or(0, |message| message.id);
        let more = self.recent.iter().filter(|message| message.id > known);
        content.messages.extend(more.cloned());
        content
    }
}

/// Without moving the position in the file, which the log uses on another thread.
fn read_shared(file: &File) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; usize::try_from(file.metadata()?.len()).unwrap_or(0)];
    let mut done = 0;
    while let Some(rest) = bytes.get_mut(done..).filter(|rest| !rest.is_empty()) {
        match file.read_at(rest, done as u64) {
            Ok(0) => break,
            Ok(count) => done += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    bytes.truncate(done);
    Ok(bytes)
}

/// Nothing is at the path, or its folder is not a folder.
fn is_missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// The lowest id that no log reaches by counting: the time in seconds.
fn id_from_time(now: DateTime<Utc>) -> MessageId {
    MessageId::try_from(now.timestamp()).unwrap_or(0)
}

fn session_limit(limit: Option<u32>) -> usize {
    let limit = limit.unwrap_or(MAX_SESSION_MESSAGES);
    limit.clamp(1, MAX_SESSION_MESSAGES) as usize
}

/// The jumps in the ids and the senders of all sessions. `last_id` is what this run goes on from, and
/// above `highest`, the highest id in the files, when that is not known.
fn known_from(
    summaries: &[Summary],
    highest: MessageId,
    last_id: MessageId,
) -> (Vec<Jump>, HashSet<String>) {
    let runs = summaries.iter().flat_map(|summary| &summary.runs);
    let mut jumps = jumps_between(runs.copied().collect());
    if last_id > highest {
        jumps.push(Jump {
            from: highest,
            to: last_id + 1,
        });
    }
    let senders = summaries.iter().flat_map(|summary| &summary.senders);
    (jumps, senders.map(|name| sender_key(name)).collect())
}

/// The flag: every file could be read, so the highest id is known.
fn summarize_all(paths: &AppPaths, ids: Vec<SessionId>) -> (Vec<Summary>, bool) {
    let mut summaries = Vec::new();
    let mut complete = true;
    for id in ids {
        match summarize(&session_path(paths, &id), &id) {
            Ok(summary) => summaries.push(summary),
            // Not made by the app, so there are no messages in it.
            Err(error) if error.kind() == io::ErrorKind::IsADirectory => {
                tracing::warn!(session = %id, "a folder has the name of a session file");
            }
            Err(error) => {
                tracing::error!(session = %id, %error, "cannot read a session file");
                complete = false;
            }
        }
    }
    (summaries, complete)
}

/// A query that was prepared by [`SessionLog::prepare_query`]. It can run on any thread.
pub struct QueryJob {
    paths: AppPaths,
    session_id: SessionId,
    last_id: MessageId,
    filter: Filter,
    limit: usize,
    from_start: bool,
    files: Vec<IdRange>,
    /// Matches that were in memory: one more than the limit when `from_start`.
    recent: Vec<Message>,
    ids_restarted: bool,
    warnings: Vec<String>,
}

impl QueryJob {
    /// Whether [`run`](Self::run) reads session files.
    pub fn needs_disk(&self) -> bool {
        !self.files.is_empty()
    }

    pub fn run(self) -> TranscriptReply {
        let wanted = self.limit + usize::from(self.from_start);
        let mut messages: Vec<Message> = Vec::new();
        if self.from_start {
            for range in &self.files {
                if messages.len() >= wanted {
                    break;
                }
                let matching = self.matches_in(range);
                messages.extend(matching.into_iter().take(wanted - messages.len()));
            }
            let room = wanted.saturating_sub(messages.len());
            messages.extend(self.recent.into_iter().take(room));
        } else {
            // Back from the end. The parts are put in order below.
            let mut parts = vec![self.recent.clone()];
            let mut missing = wanted.saturating_sub(self.recent.len());
            for range in self.files.iter().rev() {
                if missing == 0 {
                    break;
                }
                let mut matching = self.matches_in(range);
                matching.drain(..matching.len().saturating_sub(missing));
                missing -= matching.len();
                parts.push(matching);
            }
            messages.extend(parts.into_iter().rev().flatten());
        }
        let has_more = self.from_start && messages.len() > self.limit;
        messages.truncate(self.limit);
        let next_since_id = match messages.last() {
            Some(last) if has_more => last.id,
            _ => self.last_id,
        };
        TranscriptReply {
            session_id: self.session_id,
            messages,
            next_since_id,
            has_more,
            ids_restarted: self.ids_restarted,
            warnings: self.warnings,
            note: UNTRUSTED_NOTE.to_owned(),
        }
    }

    /// Sorted by id.
    fn matches_in(&self, range: &IdRange) -> Vec<Message> {
        let mut messages = match read_file(&self.paths, &range.session) {
            Ok(session) => session.messages,
            // One lost file must not hide the messages of all the others.
            Err(error) => {
                tracing::warn!(session = %range.session, %error, "left out of a query");
                return Vec::new();
            }
        };
        let ids = range.first..=range.last;
        messages.retain(|message| ids.contains(&message.id) && self.filter.matches(message));
        messages.sort_by_key(|message| message.id);
        messages
    }
}

struct Filter {
    since_id: MessageId,
    since_ms: i64,
    all_channels: bool,
    channels: Vec<ChannelIndex>,
    /// See [`sender_key`].
    senders: Vec<String>,
    keywords_only: bool,
}

impl Filter {
    fn matches(&self, message: &Message) -> bool {
        message.id > self.since_id
            && message.time.timestamp_millis() >= self.since_ms
            && !(self.keywords_only && message.keywords.is_empty())
            && (self.all_channels
                || message.channel.is_some_and(|c| self.channels.contains(&c))
                || (!self.senders.is_empty()
                    && self.senders.contains(&sender_key(&message.sender))))
    }
}

fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> SessionLogError {
    let path = path.to_path_buf();
    move |source| SessionLogError::Io {
        action,
        path,
        source,
    }
}

fn read_file(paths: &AppPaths, id: &SessionId) -> Result<SessionContent, SessionLogError> {
    let path = session_path(paths, id);
    read_session(&path, id).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            SessionLogError::NoSession(id.clone())
        } else {
            io_error("read", &path)(error)
        }
    })
}

fn session_path(paths: &AppPaths, id: &SessionId) -> PathBuf {
    paths.sessions.join(format!("{id}.jsonl"))
}

/// Newest first.
fn session_ids(folder: &Path) -> Result<Vec<SessionId>, SessionLogError> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(folder).map_err(io_error("read", folder))? {
        let path = entry.map_err(io_error("read", folder))?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
            && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
            && let Some(id) = SessionId::parse(id)
        {
            ids.push(id);
        }
    }
    ids.sort_by_cached_key(|id| {
        // "-10" comes after "-2".
        let (stamp, suffix) = id.as_str().split_at(15);
        let suffix: u32 = suffix.trim_start_matches('-').parse().unwrap_or(1);
        std::cmp::Reverse((stamp.to_owned(), suffix))
    });
    Ok(ids)
}

fn header(session: &SessionMeta) -> LogRecord {
    LogRecord::Session {
        id: session.id.clone(),
        title: session.title.clone(),
        started_at: session.started_at,
        app_version: crate::APP_VERSION.to_owned(),
    }
}

fn default_title(time: DateTime<Utc>) -> String {
    let local = time.with_timezone(&Local);
    local.format("%Y-%m-%d %H:%M").to_string()
}

fn create_session(
    paths: &AppPaths,
    title: Option<String>,
    now: DateTime<Utc>,
) -> Result<(SessionMeta, File), SessionLogError> {
    let title = crate::text::truncate(&title.unwrap_or_default(), MAX_TITLE_CHARS);
    let mut attempt = 1;
    loop {
        let id = SessionId::from_time(now, attempt);
        let path = session_path(paths, &id);
        let mut options = OpenOptions::new();
        let mut file = match options.read(true).append(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempt < 1000 => {
                attempt += 1;
                continue;
            }
            Err(error) => return Err(io_error("create", &path)(error)),
        };
        let meta = SessionMeta {
            id,
            title: if title.is_empty() {
                default_title(now)
            } else {
                title
            },
            started_at: now,
            ended_at: None,
            message_count: 0,
        };
        if let Err(error) = write_line(&mut file, &header(&meta)) {
            let _ = fs::remove_file(&path);
            return Err(io_error("write", &path)(error));
        }
        return Ok((meta, file));
    }
}

/// Makes the file and its folder when they are missing. The flag: it was missing or empty.
fn open_session_file(path: &Path, session: &SessionMeta) -> Result<(File, bool), SessionLogError> {
    let mut file = open_for_append(path, true).map_err(io_error("open", path))?;
    let is_new = file.metadata().map_err(io_error("open", path))?.len() == 0;
    if is_new {
        write_line(&mut file, &header(session)).map_err(io_error("write", path))?;
    }
    Ok((file, is_new))
}

fn read_all(file: &mut File) -> io::Result<Vec<u8>> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Also ends a last line that a crash cut off, so that the next record gets its own line.
fn open_for_append(path: &Path, create: bool) -> io::Result<File> {
    if create && let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(create)
        .open(path)?;
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            file.write_all(b"\n")?;
        }
    }
    Ok(file)
}

fn write_line(file: &mut File, record: &LogRecord) -> io::Result<()> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    file.write_all(&line)?;
    sync(file)
}

fn sync(file: &File) -> io::Result<()> {
    // Messages come at the speed of speech, so there is time to make each one survive a power
    // failure. Some network and FUSE file systems cannot do it.
    match file.sync_data() {
        Err(error)
            if !matches!(
                error.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
            ) =>
        {
            Err(error)
        }
        _ => Ok(()),
    }
}

/// `old`: the file that was open until now and is no longer at the path.
fn open_side_file(
    path: &Path,
    format: TextFormat,
    session: &SessionMeta,
    old: Option<SideFile>,
) -> io::Result<SideFile> {
    let mut file = open_for_append(path, true)?;
    let mut entries = 0;
    let header = format.header(session).into_bytes();
    if file.metadata()?.len() == 0 {
        let content = old.and_then(|mut old| read_all(&mut old.file).ok());
        let content = content.filter(|content| !content.is_empty());
        file.write_all(content.as_ref().unwrap_or(&header))?;
    }
    let is_new = file.metadata()?.len() <= header.len() as u64;
    if format == TextFormat::Srt {
        // Only srt has numbered entries.
        let text = read_all(&mut file)?;
        entries = String::from_utf8_lossy(&text).matches(" --> ").count() as u64;
    }
    Ok(SideFile {
        format,
        file,
        entries,
        is_new,
    })
}

fn render(format: TextFormat, session: &SessionMeta, messages: &[Message]) -> String {
    let mut text = format.header(session);
    let mut previous = None;
    for (number, message) in (1..).zip(messages) {
        text.push_str(&format.entry(session, previous, message, number));
        previous = Some(message);
    }
    text
}

fn encode_wav(audio: &[f32]) -> io::Result<Vec<u8>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE_HZ,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut bytes = io::Cursor::new(Vec::with_capacity(44 + audio.len() * 2));
    let write = |bytes: &mut io::Cursor<Vec<u8>>| -> Result<(), hound::Error> {
        let mut writer = hound::WavWriter::new(bytes, spec)?;
        for sample in audio {
            // The conversion gives 0 for NaN.
            writer.write_sample((sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)?;
        }
        writer.finalize()
    };
    write(&mut bytes).map_err(|error| match error {
        hound::Error::IoError(error) => error,
        other => io::Error::other(other),
    })?;
    Ok(bytes.into_inner())
}

// ---------- reading ----------

const MESSAGE_PREFIX: &[u8] = br#"{"type":"message","id":"#;

/// What the start of the app and the session list need to know about a file.
struct Summary {
    meta: SessionMeta,
    has_header: bool,
    first_id: MessageId,
    /// Also counts a message that was cut off by a crash, because somebody may have seen its id.
    highest_id: MessageId,
    /// The ids, those that were cut off too, as runs of ids that follow each other in the file.
    runs: Vec<(MessageId, MessageId)>,
    /// As they are written in the file.
    senders: HashSet<String>,
    last_record: DateTime<Utc>,
}

impl Summary {
    fn add_id(&mut self, id: MessageId) {
        self.highest_id = self.highest_id.max(id);
        match self.runs.last_mut() {
            Some((first, last)) if (*first..=last.saturating_add(1)).contains(&id) => {
                *last = id.max(*last);
            }
            _ => self.runs.push((id, id)),
        }
    }

    fn add_sender(&mut self, name: &str) {
        if !self.senders.contains(name) {
            self.senders.insert(name.to_owned());
        }
    }

    fn ids(&self) -> Option<IdRange> {
        (self.meta.message_count > 0).then(|| IdRange {
            session: self.meta.id.clone(),
            first: self.first_id,
            last: self.highest_id,
            newest: self.last_record,
        })
    }
}

/// For a file without a usable first line.
fn fallback_meta(id: &SessionId) -> SessionMeta {
    let stamp = id.as_str().get(..15).unwrap_or_default();
    let started_at = chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d-%H%M%S")
        .map(|time| time.and_utc())
        .unwrap_or_default();
    SessionMeta {
        id: id.clone(),
        title: default_title(started_at),
        started_at,
        ended_at: None,
        message_count: 0,
    }
}

fn id_of_message_line(line: &[u8]) -> Option<MessageId> {
    let rest = line.strip_prefix(MESSAGE_PREFIX)?;
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let id = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
    (1..=MAX_ID).contains(&id).then_some(id)
}

/// The sender in a line that the app wrote. A quote inside a text is always `\"`, so nothing that
/// somebody said can look like this key. `None` also for a name with a character that JSON escapes.
fn sender_of_message_line(line: &[u8]) -> Option<&str> {
    const KEY: &[u8] = br#","sender":""#;
    let start = line.windows(KEY.len()).position(|part| part == KEY)? + KEY.len();
    let rest = line.get(start..)?;
    let name = rest.get(..rest.iter().position(|byte| *byte == b'"')?)?;
    std::str::from_utf8(name)
        .ok()
        .filter(|name| !name.contains('\\'))
}

/// Reads a file without decoding every message, because there can be years of them.
fn summarize(path: &Path, id: &SessionId) -> io::Result<Summary> {
    let bytes = fs::read(path)?;
    let mut summary = Summary {
        meta: fallback_meta(id),
        has_header: false,
        first_id: MessageId::MAX,
        highest_id: 0,
        runs: Vec::new(),
        senders: HashSet::new(),
        last_record: DateTime::<Utc>::MIN_UTC,
    };
    let mut last_message: &[u8] = b"";
    for line in lines(&bytes) {
        if let Some(message_id) = id_of_message_line(line) {
            summary.add_id(message_id);
            match sender_of_message_line(line) {
                Some(name) => summary.add_sender(name),
                None => {
                    if let Ok(LogRecord::Message(message)) = serde_json::from_slice(line) {
                        summary.add_sender(&message.sender);
                    }
                }
            }
            if line.ends_with(b"}") && id_of_message_line(last_message) != Some(message_id) {
                summary.first_id = summary.first_id.min(message_id);
                summary.meta.message_count += 1;
                summary.meta.ended_at = None;
                last_message = line;
            }
            continue;
        }
        match serde_json::from_slice(line) {
            Ok(LogRecord::Session {
                title, started_at, ..
            }) => {
                summary.meta.title = title;
                summary.meta.started_at = started_at;
                summary.last_record = summary.last_record.max(started_at);
                summary.has_header = true;
            }
            // Written by another program, with the keys in another order.
            Ok(LogRecord::Message(message)) if (1..=MAX_ID).contains(&message.id) => {
                summary.add_id(message.id);
                summary.add_sender(&message.sender);
                summary.first_id = summary.first_id.min(message.id);
                summary.meta.message_count += 1;
                summary.meta.ended_at = None;
                summary.last_record = summary.last_record.max(message.time);
            }
            Ok(LogRecord::End { at }) => {
                summary.meta.ended_at = Some(at);
                summary.last_record = summary.last_record.max(at);
            }
            Ok(_) | Err(_) => {}
        }
    }
    if let Ok(LogRecord::Message(message)) = serde_json::from_slice(last_message) {
        summary.last_record = summary.last_record.max(message.time);
    }
    Ok(summary)
}

struct SessionContent {
    meta: SessionMeta,
    messages: Vec<Message>,
}

fn read_session(path: &Path, id: &SessionId) -> io::Result<SessionContent> {
    Ok(parse_session(&fs::read(path)?, id))
}

fn parse_session(bytes: &[u8], id: &SessionId) -> SessionContent {
    let mut meta = fallback_meta(id);
    let mut messages: Vec<Message> = Vec::new();
    for (number, line) in (1..).zip(lines(bytes)) {
        match serde_json::from_slice(line) {
            Ok(LogRecord::Session {
                title, started_at, ..
            }) => {
                meta.title = title;
                meta.started_at = started_at;
            }
            Ok(LogRecord::Message(mut message)) if (1..=MAX_ID).contains(&message.id) => {
                // The file name decides, so that a copied or edited file cannot confuse the log.
                message.session_id = id.clone();
                message.late = message.is_late();
                // The UI cuts the text at these positions.
                let text = &message.text;
                message
                    .keywords
                    .retain(|hit| text.get(hit.start..hit.end).is_some());
                meta.ended_at = None;
                // Written again after a write that failed halfway, but not halfway enough.
                messages.pop_if(|last| last.id == message.id);
                messages.push(message);
            }
            Ok(LogRecord::Flag { id, flagged }) => {
                if let Some(message) = messages.iter_mut().rfind(|message| message.id == id) {
                    message.flagged = flagged;
                }
            }
            Ok(LogRecord::End { at }) => meta.ended_at = Some(at),
            Ok(LogRecord::Message(_)) => {
                tracing::warn!(session = %id, line = number, "skipped a message with an impossible id");
            }
            Err(error) => {
                tracing::warn!(session = %id, line = number, %error, "skipped a damaged line");
            }
        }
    }
    meta.message_count = messages.len() as u64;
    SessionContent { meta, messages }
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.trim_ascii().is_empty())
}

#[cfg(test)]
mod tests;
