//! What the chat log shows. No drawing here, so it is tested without a window.
//!
//! The rows are the saved messages in the order of their ids, then the utterances that are still
//! spoken or transcribed. Only a few of those have a row, because a slow model lets many wait, and they
//! must not push the finished messages off the screen. Each change says which rows it touched, so the list measures only those.

use gpui::{Context, EventEmitter};
use opencomm_core::{
    events::AppEvent,
    model::{ChannelIndex, Message, MessageId, UtteranceId},
};
use std::{ops::Range, sync::Arc};

/// Older rows leave the screen above this number. They stay in the session log on disk.
const MAX_MESSAGES: usize = 20_000;
const TRIM: usize = 1_000;
/// At most this many rows for the utterances in progress.
const TAIL: usize = 3;
/// The same for the overlay, which is small.
const OVERLAY_TAIL: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Speaking,
    Transcribing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub utterance: UtteranceId,
    pub channel: ChannelIndex,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub phase: Phase,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Message(Arc<Message>),
    Pending(Pending),
    /// This many more utterances are in progress.
    Waiting(usize),
}

impl Row {
    /// Another state of the same row.
    fn replaces(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pending(a), Self::Pending(b)) => a.utterance == b.utterance,
            (Self::Waiting(_), Self::Waiting(_)) => true,
            _ => false,
        }
    }
}

/// Rows are positions in the visible list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The rows in the range were replaced by this many new ones.
    Splice(Range<usize>, usize),
    /// Same row, other content: its height may differ.
    Touch(usize),
    /// Everything is different.
    Reset,
    /// A new message arrived. `visible` is false when the filter hides it.
    Arrived { id: MessageId, visible: bool },
}

#[derive(Default)]
pub struct ChatLog {
    messages: Vec<Arc<Message>>,
    pending: Vec<Pending>,
    filter: Option<ChannelIndex>,
    /// The messages that pass the filter.
    shown: Vec<Arc<Message>>,
    /// Messages that arrived while the filter hid them.
    hidden: usize,
    /// Updates that came while the history is read. What is read can be older than they are.
    updates: Option<Vec<Arc<Message>>>,
}

impl EventEmitter<Change> for ChatLog {}

fn passes(filter: Option<ChannelIndex>, message: &Message) -> bool {
    // Markers about the whole device matter to every channel.
    filter.is_none() || message.channel.is_none() || message.channel == filter
}

/// The changes that turn one list of messages into another. Both are in the order of the ids. The
/// last rows come first, so each change leaves the positions of those that follow as they were.
fn differences(before: &[Arc<Message>], after: &[Arc<Message>]) -> Vec<Change> {
    let mut changes = Vec::new();
    let (mut old, mut new) = (before.len(), after.len());
    while old > 0 || new > 0 {
        let (last_old, last_new) = (old, new);
        while let Some((a, b)) = before[..old].last().zip(after[..new].last())
            && a.id == b.id
        {
            (old, new) = (old - 1, new - 1);
            if a != b {
                changes.push(Change::Touch(old));
            }
        }
        if (old, new) != (last_old, last_new) {
            continue;
        }
        // Until both have the same message again, or one of them ends.
        loop {
            match (before[..old].last(), after[..new].last()) {
                (Some(a), Some(b)) if a.id == b.id => break,
                (Some(a), Some(b)) if a.id > b.id => old -= 1,
                (Some(_), None) => old -= 1,
                (_, Some(_)) => new -= 1,
                (None, None) => break,
            }
        }
        changes.push(Change::Splice(old..last_old, last_new - new));
    }
    changes
}

impl ChatLog {
    pub fn len(&self) -> usize {
        self.shown.len() + self.shown_pending().count().min(TAIL)
    }

    pub fn row(&self, ix: usize) -> Option<Row> {
        match self.shown.get(ix) {
            Some(message) => Some(Row::Message(message.clone())),
            None => self.tail(TAIL).into_iter().nth(ix - self.shown.len()),
        }
    }

    pub fn filter(&self) -> Option<ChannelIndex> {
        self.filter
    }

    pub fn hidden(&self) -> usize {
        self.hidden
    }

    #[cfg(test)]
    pub fn last_id(&self) -> MessageId {
        self.messages.last().map_or(0, |m| m.id)
    }

    pub fn message(&self, id: MessageId) -> Option<&Arc<Message>> {
        let ix = self.messages.binary_search_by_key(&id, |m| m.id).ok()?;
        self.messages.get(ix)
    }

    /// The newest messages, oldest first, then a short tail, for the overlay.
    pub fn latest(&self, count: usize) -> Vec<Row> {
        let start = self.shown.len().saturating_sub(count);
        let messages = self.shown.iter().skip(start).cloned().map(Row::Message);
        messages.chain(self.tail(OVERLAY_TAIL)).collect()
    }

    pub fn position(&self, id: MessageId) -> Option<usize> {
        self.shown.binary_search_by_key(&id, |m| m.id).ok()
    }

    fn shown_pending(&self) -> impl Iterator<Item = &Pending> {
        self.pending
            .iter()
            .filter(|p| self.filter.is_none_or(|channel| channel == p.channel))
    }

    /// The utterances in progress in at most `rows` rows. When there are more, those that are spoken
    /// now come first, then those that wait longest.
    fn tail(&self, rows: usize) -> Vec<Row> {
        let pending: Vec<_> = self.shown_pending().collect();
        if pending.len() <= rows {
            return pending.into_iter().cloned().map(Row::Pending).collect();
        }
        let kept = rows.saturating_sub(1);
        let mut order: Vec<usize> = (0..pending.len()).collect();
        order.sort_by_key(|ix| pending.get(*ix).is_none_or(|p| p.phase != Phase::Speaking));
        order.truncate(kept);
        order.sort_unstable();
        let folded = Row::Waiting(pending.len() - kept);
        order
            .into_iter()
            .filter_map(|ix| pending.get(ix).map(|p| Row::Pending((*p).clone())))
            .chain([folded])
            .collect()
    }

    /// Changes the utterances in progress and says which of their rows are different now.
    fn change_pending(&mut self, changes: &mut Vec<Change>, edit: impl FnOnce(&mut Vec<Pending>)) {
        let before = self.tail(TAIL);
        edit(&mut self.pending);
        let after = self.tail(TAIL);
        let same = before.iter().zip(&after).take_while(|(a, b)| a == b);
        let first = same.count();
        let (old, new) = (&before[first..], &after[first..]);
        let same = old.iter().rev().zip(new.iter().rev());
        let last = same.take_while(|(a, b)| a == b).count();
        let (old, new) = (&old[..old.len() - last], &new[..new.len() - last]);
        let start = self.shown.len() + first;
        if old.len() == new.len() && old.iter().zip(new).all(|(a, b)| a.replaces(b)) {
            changes.extend((start..start + old.len()).map(Change::Touch));
        } else {
            changes.push(Change::Splice(start..start + old.len(), new.len()));
        }
    }

    /// Empties the log for another session. Utterances in progress stay: their messages follow.
    pub fn clear(&mut self) -> Vec<Change> {
        self.messages.clear();
        self.shown.clear();
        self.hidden = 0;
        self.updates = None;
        vec![Change::Reset]
    }

    pub fn set_filter(&mut self, filter: Option<ChannelIndex>) -> Vec<Change> {
        if self.filter == filter {
            return Vec::new();
        }
        self.filter = filter;
        self.hidden = 0;
        self.shown = self
            .messages
            .iter()
            .filter(|m| passes(filter, m))
            .cloned()
            .collect();
        vec![Change::Reset]
    }

    /// Stored messages will come. An update that arrives before them is newer than they are.
    pub fn expect_history(&mut self) {
        self.updates = Some(Vec::new());
    }

    pub fn history_is_complete(&mut self) {
        self.updates = None;
    }

    /// Merges messages from the stored transcript in one step. They are not new, so nothing announces
    /// them, and whoever reads older messages stays where they are.
    pub fn load(&mut self, mut messages: Vec<Message>) -> Vec<Change> {
        messages.sort_by_key(|m| m.id);
        let mut stored = messages.into_iter().map(Arc::new).peekable();
        let mut merged = Vec::with_capacity(self.messages.len() + stored.len());
        for known in std::mem::take(&mut self.messages) {
            while let Some(older) = stored.next_if(|m| m.id < known.id) {
                merged.push(older);
            }
            // The stored one can have changed while events were lost.
            merged.push(match stored.next_if(|m| m.id == known.id) {
                Some(same) if same != known => same,
                _ => known,
            });
        }
        merged.extend(stored);
        merged.dedup_by_key(|m| m.id);
        for update in self.updates.iter().flatten() {
            if let Ok(ix) = merged.binary_search_by_key(&update.id, |m| m.id)
                && let Some(message) = merged.get_mut(ix)
            {
                message.clone_from(update);
            }
        }
        merged.drain(..merged.len().saturating_sub(MAX_MESSAGES));
        self.messages = merged;
        let shown = self.messages.iter().filter(|m| passes(self.filter, m));
        let before = std::mem::replace(&mut self.shown, shown.cloned().collect());
        differences(&before, &self.shown)
    }

    /// Forgets all utterances in progress, after events were lost.
    pub fn drop_pending(&mut self) -> Vec<Change> {
        let mut changes = Vec::new();
        self.change_pending(&mut changes, Vec::clear);
        changes
    }

    /// Changes caused by one event of the backend. Other events change nothing.
    pub fn apply(&mut self, event: &AppEvent) -> Vec<Change> {
        let mut changes = Vec::new();
        match event {
            AppEvent::SpeechStarted {
                utterance,
                channel,
                started_at,
            } => {
                if !self.pending.iter().any(|p| p.utterance == *utterance) {
                    let started = Pending {
                        utterance: *utterance,
                        channel: *channel,
                        started_at: *started_at,
                        phase: Phase::Speaking,
                    };
                    self.change_pending(&mut changes, |pending| pending.push(started));
                }
            }
            AppEvent::SpeechEnded { utterance, .. } | AppEvent::Transcribing { utterance, .. } => {
                self.change_pending(&mut changes, |pending| {
                    if let Some(pending) = pending.iter_mut().find(|p| p.utterance == *utterance) {
                        pending.phase = Phase::Transcribing;
                    }
                });
            }
            AppEvent::SegmentDropped { utterance, .. } => {
                self.remove_pending(*utterance, &mut changes);
            }
            AppEvent::Message { message, utterance } => {
                if let Some(utterance) = utterance {
                    self.remove_pending(*utterance, &mut changes);
                }
                if self.insert(message.clone(), &mut changes) {
                    let visible = passes(self.filter, message);
                    self.hidden += usize::from(!visible);
                    changes.push(Change::Arrived {
                        id: message.id,
                        visible,
                    });
                }
            }
            AppEvent::MessageUpdated(message) => {
                if let Some(updates) = &mut self.updates {
                    updates.push(message.clone());
                }
                if self.message(message.id).is_some() {
                    self.insert(message.clone(), &mut changes);
                }
            }
            _ => {}
        }
        changes
    }

    fn remove_pending(&mut self, utterance: UtteranceId, changes: &mut Vec<Change>) {
        self.change_pending(changes, |pending| {
            pending.retain(|p| p.utterance != utterance);
        });
    }

    /// Keeps the order of the ids. True when the message was not there before.
    fn insert(&mut self, message: Arc<Message>, changes: &mut Vec<Change>) -> bool {
        let id = message.id;
        let visible = passes(self.filter, &message);
        match self.messages.binary_search_by_key(&id, |m| m.id) {
            Ok(ix) => {
                self.messages[ix] = message.clone();
                if let Some(row) = self.position(id) {
                    self.shown[row] = message;
                    changes.push(Change::Touch(row));
                }
                false
            }
            Err(ix) => {
                self.messages.insert(ix, message.clone());
                if visible && let Err(row) = self.shown.binary_search_by_key(&id, |m| m.id) {
                    self.shown.insert(row, message);
                    changes.push(Change::Splice(row..row, 1));
                }
                self.trim(changes);
                true
            }
        }
    }

    fn trim(&mut self, changes: &mut Vec<Change>) {
        if self.messages.len() <= MAX_MESSAGES {
            return;
        }
        self.messages.drain(..TRIM);
        let oldest = self.messages.first().map_or(0, |m| m.id);
        let gone = self.shown.partition_point(|m| m.id < oldest);
        if gone > 0 {
            self.shown.drain(..gone);
            changes.push(Change::Splice(0..gone, 0));
        }
    }

    /// Runs a change and tells the views about it.
    pub fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Self) -> Vec<Change>) {
        let changes = change(self);
        if changes.is_empty() {
            return;
        }
        for change in changes {
            cx.emit(change);
        }
        cx.notify();
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use chrono::Utc;
    use opencomm_core::{
        events::DropReason,
        model::{Language, NewMessage, SessionId, SystemMarker},
    };

    pub fn channel(number: u16) -> ChannelIndex {
        ChannelIndex::new(number).unwrap()
    }

    pub fn message(id: MessageId, on: Option<u16>, text: &str) -> Message {
        let mut message = NewMessage::system(SystemMarker::CaptureStarted, Utc::now(), text)
            .into_message(id, SessionId::from_time(Utc::now(), 1));
        if let Some(number) = on {
            message.kind = opencomm_core::model::MessageKind::Speech;
            message.marker = None;
            message.channel = Some(channel(number));
            message.sender = format!("Ch {number}");
            message.language = Language::Es;
        }
        message
    }

    pub fn said(id: MessageId, on: u16, utterance: Option<u64>) -> AppEvent {
        AppEvent::Message {
            message: Arc::new(message(id, Some(on), "Sonido, ¿me copian?")),
            utterance: utterance.map(UtteranceId),
        }
    }

    pub fn started(utterance: u64, on: u16) -> AppEvent {
        AppEvent::SpeechStarted {
            utterance: UtteranceId(utterance),
            channel: channel(on),
            started_at: Utc::now(),
        }
    }

    /// Applies the changes to a plain count, as the list widget does.
    fn follow(count: &mut usize, changes: &[Change]) {
        for change in changes {
            match change {
                Change::Splice(range, new) => {
                    assert!(range.end <= *count, "{range:?} of {count}");
                    *count = *count - range.len() + new;
                }
                Change::Touch(ix) => assert!(ix < count),
                Change::Reset | Change::Arrived { .. } => {}
            }
        }
    }

    #[test]
    fn a_message_replaces_its_pending_row() {
        let mut log = ChatLog::default();
        assert_eq!(log.apply(&started(1, 1)), [Change::Splice(0..0, 1)]);
        assert_eq!(log.apply(&started(2, 2)), [Change::Splice(1..1, 1)]);
        let transcribing = AppEvent::Transcribing {
            utterance: UtteranceId(1),
            channel: channel(1),
        };
        assert_eq!(log.apply(&transcribing), [Change::Touch(0)]);
        assert_eq!(log.apply(&transcribing), []);
        assert_eq!(
            log.apply(&said(7, 1, Some(1))),
            [
                Change::Splice(0..1, 0),
                Change::Splice(0..0, 1),
                Change::Arrived {
                    id: 7,
                    visible: true
                }
            ]
        );
        assert!(matches!(log.row(0), Some(Row::Message(m)) if m.id == 7));
        assert!(matches!(log.row(1), Some(Row::Pending(p)) if p.utterance == UtteranceId(2)));
        let dropped = AppEvent::SegmentDropped {
            utterance: UtteranceId(2),
            channel: channel(2),
            reason: DropReason::Filtered,
        };
        assert_eq!(log.apply(&dropped), [Change::Splice(1..2, 0)]);
        assert_eq!((log.len(), log.row(1)), (1, None));
    }

    #[test]
    fn the_filter_hides_other_channels_but_not_the_markers() {
        let mut log = ChatLog::default();
        log.load(vec![
            message(1, None, "started"),
            message(2, Some(1), "a"),
            message(3, Some(2), "b"),
        ]);
        log.apply(&started(1, 1));
        log.apply(&started(2, 2));
        assert_eq!(log.set_filter(Some(channel(2))), [Change::Reset]);
        assert_eq!(log.len(), 3);
        assert_eq!(
            log.apply(&said(4, 1, Some(1))),
            [Change::Arrived {
                id: 4,
                visible: false
            }]
        );
        assert_eq!((log.len(), log.hidden()), (3, 1));
        log.apply(&said(5, 2, Some(2)));
        assert_eq!((log.len(), log.hidden()), (3, 1));
        log.set_filter(None);
        assert_eq!((log.len(), log.hidden()), (5, 0));
    }

    #[test]
    fn the_changes_always_match_the_rows() {
        let mut log = ChatLog::default();
        let mut count = 0;
        for step in 0..400_u64 {
            let on = (step % 3 + 1) as u16;
            let event = match step % 5 {
                0 | 1 => started(step, on),
                2 => said(1000 - step / 5 * 2, on, Some(step - 2)),
                3 => said(1001 + step, on, Some(step - 2)),
                _ => said(1001 + step - 1, on, None),
            };
            follow(&mut count, &log.apply(&event));
            assert_eq!(count, log.len(), "step {step}");
            if step == 200 {
                log.set_filter(Some(channel(2)));
                count = log.len();
            }
        }
        let ids: Vec<_> = log.messages.iter().map(|m| m.id).collect();
        assert!(ids.is_sorted());
        follow(&mut count, &log.drop_pending());
        assert_eq!(count, log.len());
    }

    #[test]
    fn waiting_utterances_never_push_the_messages_away() {
        let mut log = ChatLog::default();
        let mut count = 0;
        follow(&mut count, &log.load(vec![message(1, Some(1), "a")]));
        for utterance in 0..64 {
            follow(&mut count, &log.apply(&started(utterance, 1)));
            let ended = AppEvent::Transcribing {
                utterance: UtteranceId(utterance),
                channel: channel(1),
            };
            follow(&mut count, &log.apply(&ended));
            assert_eq!(count, log.len());
        }
        follow(&mut count, &log.apply(&started(64, 2)));
        assert_eq!(count, 1 + TAIL);
        let row = |ix| log.row(ix);
        // The one that waits longest, the one that speaks now, and the number of the others.
        assert!(matches!(row(1), Some(Row::Pending(p)) if p.utterance == UtteranceId(0)));
        assert!(matches!(row(2), Some(Row::Pending(p)) if p.utterance == UtteranceId(64)));
        assert_eq!((row(3), row(4)), (Some(Row::Waiting(63)), None));

        let overlay = log.latest(8);
        assert_eq!(overlay.len(), 3);
        assert!(matches!(&overlay[0], Row::Message(m) if m.id == 1));
        assert!(matches!(&overlay[1], Row::Pending(p) if p.utterance == UtteranceId(64)));
        assert_eq!(overlay[2], Row::Waiting(64));

        for utterance in 0..=64 {
            follow(
                &mut count,
                &log.apply(&said(10 + utterance, 1, Some(utterance))),
            );
            assert_eq!(count, log.len());
        }
        assert_eq!(count, 66);
    }

    #[test]
    fn the_history_joins_what_is_on_screen_without_a_jump() {
        let texts = |ids: Range<u64>| ids.map(|id| message(id, Some(1), "x")).collect::<Vec<_>>();
        let mut log = ChatLog::default();
        let mut count = 0;
        // The newest at once, then a live message, then all of them.
        log.expect_history();
        follow(&mut count, &log.load(texts(501..1001)));
        follow(&mut count, &log.apply(&said(1001, 1, None)));
        let mut flagged = message(3, Some(1), "x");
        flagged.flagged = true;
        // Its row does not exist yet, and the file was read before the flag.
        assert_eq!(log.apply(&AppEvent::MessageUpdated(Arc::new(flagged))), []);
        let changes = log.load(texts(1..1001));
        assert!(!changes.contains(&Change::Reset));
        assert!(changes.contains(&Change::Splice(0..0, 500)), "{changes:?}");
        follow(&mut count, &changes);
        assert_eq!((count, log.len()), (1001, 1001));
        assert!(log.message(3).unwrap().flagged);
        log.history_is_complete();
        assert_eq!(log.load(Vec::new()), []);

        // Gaps in the middle, an unknown end, and never more than the limit.
        let mut log = ChatLog::default();
        let mut count = 0;
        let ids = |ids: &[u64]| ids.iter().map(|id| message(*id, Some(1), "x")).collect();
        follow(&mut count, &log.load(ids(&[2, 5, 6, 9])));
        let changes = log.load(ids(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        follow(&mut count, &changes);
        assert_eq!((count, log.len()), (10, 10));
        let all = texts(1..MAX_MESSAGES as u64 + 5_001);
        follow(&mut count, &log.load(all));
        assert_eq!((count, log.len()), (MAX_MESSAGES, MAX_MESSAGES));
        assert!(matches!(log.row(0), Some(Row::Message(m)) if m.id == 5_001));
    }

    #[test]
    fn a_flag_changes_one_row_and_unknown_messages_are_ignored() {
        let mut log = ChatLog::default();
        log.load((1..=3).map(|id| message(id, Some(1), "x")).collect());
        let mut flagged = message(2, Some(1), "x");
        flagged.flagged = true;
        assert_eq!(
            log.apply(&AppEvent::MessageUpdated(Arc::new(flagged))),
            [Change::Touch(1)]
        );
        assert!(log.message(2).unwrap().flagged);
        let unknown = AppEvent::MessageUpdated(Arc::new(message(9, Some(1), "x")));
        assert_eq!(log.apply(&unknown), []);
        // The same message again, as after lost events, is not new.
        assert_eq!(log.apply(&said(3, 1, None)), [Change::Touch(2)]);
    }

    #[test]
    fn the_oldest_rows_leave_when_the_log_is_very_long() {
        let mut log = ChatLog::default();
        let all = (1..=MAX_MESSAGES as u64).map(|id| message(id, Some(1), "x"));
        log.load(all.collect());
        let mut count = log.len();
        assert_eq!(count, MAX_MESSAGES);
        follow(
            &mut count,
            &log.apply(&said(MAX_MESSAGES as u64 + 1, 1, None)),
        );
        assert_eq!(count, log.len());
        assert_eq!(count, MAX_MESSAGES + 1 - TRIM);
        assert_eq!(log.latest(2).len(), 2);
    }
}
