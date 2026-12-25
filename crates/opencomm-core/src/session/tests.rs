use super::*;
use crate::model::{KeywordHit, Language, MessageKind, SystemMarker};
use chrono::TimeDelta;

struct Home {
    _dir: tempfile::TempDir,
    paths: AppPaths,
}

fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(dir.path());
    paths.create().unwrap();
    Home { _dir: dir, paths }
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + seconds, 0).unwrap()
}

fn options(formats: &[LogFormat]) -> SessionLogOptions {
    SessionLogOptions {
        formats: formats.to_vec(),
        ..Default::default()
    }
}

fn channel(number: u16) -> ChannelIndex {
    ChannelIndex::new(number).unwrap()
}

fn speech(number: u16, sender: &str, text: &str, seconds: i64) -> NewMessage {
    NewMessage {
        time: at(seconds),
        kind: MessageKind::Speech,
        marker: None,
        loss: None,
        channel: Some(channel(number)),
        sender: sender.into(),
        text: text.into(),
        language: Language::Es,
        duration_ms: 2500,
        latency_ms: Some(300),
        keywords: Vec::new(),
        continued: false,
        unclear: false,
    }
}

impl Home {
    fn open(&self, seconds: i64) -> SessionLog {
        SessionLog::open(&self.paths, options(&[LogFormat::Jsonl]), at(seconds)).unwrap()
    }
    fn file(&self, log: &SessionLog, extension: &str) -> PathBuf {
        let name = format!("{}.{extension}", log.current().id);
        self.paths.sessions.join(name)
    }
}

fn add(log: &mut SessionLog, text: &str, seconds: i64) -> Message {
    let appended = log.append(speech(1, "SM", text, seconds));
    appended.saved.unwrap();
    appended.message
}

fn texts(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.text.as_str()).collect()
}

fn ids(messages: &[Message]) -> Vec<MessageId> {
    messages.iter().map(|m| m.id).collect()
}

fn append_raw(path: &Path, bytes: &[u8]) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
}

fn query(log: &SessionLog, query: TranscriptQuery) -> TranscriptReply {
    log.query(&query, |name| (name == "SM").then(|| channel(1)))
}

#[test]
fn messages_are_on_disk_at_once_and_survive_a_restart() {
    let home = home();
    let mut log = home.open(0);
    assert_eq!((log.last_id(), log.current().message_count), (0, 0));
    let first = add(&mut log, "Prevenidos con el telón", 1);
    assert_eq!(first.id, 1);
    let on_disk = fs::read_to_string(home.file(&log, "jsonl")).unwrap();
    assert_eq!(on_disk.lines().count(), 2);
    assert!(on_disk.starts_with(r#"{"type":"session","id":"20270115-080000""#));
    // `summarize` depends on this order of the keys.
    assert_eq!(
        id_of_message_line(on_disk.lines().nth(1).unwrap().as_bytes()),
        Some(1)
    );
    let session = log.current().id.clone();
    drop(log); // as in a crash: not closed

    let mut log = home.open(60);
    assert_eq!(log.current().id, session);
    assert_eq!(log.current().message_count, 1);
    assert_eq!(log.recent()[0], first);
    assert_eq!(add(&mut log, "Dale", 61).id, 2);
}

#[test]
fn an_old_session_is_not_resumed_but_its_ids_and_messages_go_on() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    log.close(at(2)).unwrap();
    let old = log.current().clone();
    assert_eq!(old.ended_at, Some(at(2)));

    let day = 24 * 60 * 60;
    let mut log = home.open(day);
    assert_ne!(log.current().id, old.id);
    assert_eq!(add(&mut log, "two", day).id, 2);
    assert_eq!(
        texts(&query(&log, Default::default()).messages),
        ["one", "two"]
    );
    let sessions = log.sessions().unwrap();
    assert_eq!(sessions, [log.current().clone(), old]);
}

#[test]
fn a_closed_session_is_open_again_after_a_quick_restart() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    log.close(at(2)).unwrap();
    log.close(at(3)).unwrap();
    let mut log = home.open(4);
    assert_eq!(log.current().ended_at, None);
    add(&mut log, "two", 5);
    let id = log.current().id.clone();
    let summary = summarize(&home.file(&log, "jsonl"), &id).unwrap();
    assert_eq!(
        (summary.meta.message_count, summary.meta.ended_at),
        (2, None)
    );
}

#[test]
fn a_line_cut_by_a_crash_is_skipped_and_its_id_not_used_again() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    let path = home.file(&log, "jsonl");
    drop(log);
    append_raw(&path, br#"{"type":"message","id":2,"session_id":"2027"#);

    let mut log = home.open(5);
    assert_eq!(log.last_id(), 2);
    assert_eq!(log.current().message_count, 1);
    assert_eq!(add(&mut log, "three", 6).id, 3);
    drop(log);
    let log = home.open(7);
    assert_eq!(
        texts(&query(&log, Default::default()).messages),
        ["one", "three"]
    );
    assert_eq!(log.current().message_count, 2);
}

#[test]
fn damage_never_stops_the_log() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    let path = home.file(&log, "jsonl");
    append_raw(
        &path,
        b"\xff\xfe\x00 garbage\n\n{\"type\":\"future\"}\n{\"type\":\"message\",\"id\":0}\n\
          {\"type\":\"message\",\"id\":99999999999999999999}\n\
          {\"type\":\"message\",\"id\":18446744073709551615,\"x\":1}\n",
    );
    add(&mut log, "two", 2);
    // Newer files that are empty or damaged, and files that are none of ours.
    for (name, content) in [
        ("20270115-090000.jsonl", &b""[..]),
        ("20270115-090001.jsonl", b"{\"type\":\"sess"),
        ("notes.jsonl", b"{\"type\":\"message\",\"id\":500}"),
    ] {
        fs::write(home.paths.sessions.join(name), content).unwrap();
    }
    fs::create_dir(home.paths.sessions.join("20270115-090002.jsonl")).unwrap();

    let mut log = home.open(3600);
    assert_eq!(log.last_id(), 2);
    assert_eq!(add(&mut log, "three", 3601).id, 3);
    assert_eq!(
        texts(&query(&log, Default::default()).messages),
        ["one", "two", "three"]
    );
}

#[test]
fn a_message_that_was_written_twice_counts_once() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    let path = home.file(&log, "jsonl");
    let line = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .nth(1)
        .unwrap()
        .to_owned();
    append_raw(&path, format!("{line}\n").as_bytes());
    let log = home.open(2);
    assert_eq!((log.recent().len(), log.current().message_count), (1, 1));
}

#[test]
fn keyword_positions_that_do_not_fit_the_text_are_dropped() {
    let home = home();
    let mut log = home.open(0);
    let mut message = speech(1, "SM", "ñu", 1);
    let hit = |start, end| KeywordHit {
        keyword: "x".into(),
        start,
        end,
    };
    message.keywords = vec![hit(0, 3), hit(1, 3), hit(0, 9), hit(2, 0)];
    log.append(message).saved.unwrap();
    let log = home.open(1);
    assert_eq!(log.recent()[0].keywords, [hit(0, 3)]);
}

#[test]
fn a_query_continues_where_the_last_one_ended() {
    let home = home();
    let mut log = home.open(0);
    for i in 1..=5 {
        let (number, sender) = if i % 2 == 0 {
            (2, "Director")
        } else {
            (1, "SM")
        };
        log.append(speech(number, sender, &format!("m{i}"), i))
            .saved
            .unwrap();
    }
    let since = |since_id, limit| TranscriptQuery {
        since_id: Some(since_id),
        limit: Some(limit),
        ..Default::default()
    };
    let reply = query(&log, since(0, 2));
    assert_eq!(
        (ids(&reply.messages), reply.has_more, reply.next_since_id),
        (vec![1, 2], true, 2)
    );
    let reply = query(&log, since(reply.next_since_id, 3));
    assert_eq!(
        (ids(&reply.messages), reply.has_more, reply.next_since_id),
        (vec![3, 4, 5], false, 5)
    );
    let reply = query(&log, since(5, 3));
    assert_eq!(
        (ids(&reply.messages), reply.has_more, reply.next_since_id),
        (vec![], false, 5)
    );
    assert!(!reply.ids_restarted);
    // An id of another log. Going on from it would hide every message until the ids reach it.
    let reply = query(&log, since(9, 3));
    assert!(reply.ids_restarted && reply.messages.is_empty());
    assert_eq!(reply.next_since_id, 5);

    let newest = query(
        &log,
        TranscriptQuery {
            limit: Some(2),
            ..Default::default()
        },
    );
    assert_eq!(
        (ids(&newest.messages), newest.has_more, newest.next_since_id),
        (vec![4, 5], false, 5)
    );
    // The limit is brought into its range.
    assert_eq!(query(&log, since(0, 0)).messages.len(), 1);

    let from_time = TranscriptQuery {
        since_ms: Some(at(4).timestamp_millis()),
        ..Default::default()
    };
    assert_eq!(ids(&query(&log, from_time).messages), [4, 5]);

    let on = |selectors: Vec<ChannelSelector>, since_id| TranscriptQuery {
        channels: selectors,
        since_id,
        limit: Some(2),
        ..Default::default()
    };
    let reply = query(&log, on(vec![ChannelSelector::Index(channel(2))], Some(0)));
    assert_eq!((ids(&reply.messages), reply.next_since_id), (vec![2, 4], 5));
    let reply = query(&log, on(vec![ChannelSelector::Name("SM".into())], None));
    assert_eq!(ids(&reply.messages), [3, 5]);
    // Not a channel any more, but still the sender of old messages.
    let reply = query(
        &log,
        on(vec![ChannelSelector::Name(" director".into())], None),
    );
    assert_eq!(ids(&reply.messages), [2, 4]);
    let reply = query(
        &log,
        on(vec![ChannelSelector::Name("nobody".into())], Some(0)),
    );
    assert_eq!((reply.messages.len(), reply.next_since_id), (0, 5));
}

/// Writes a session file directly: thousands of synced messages would take too long.
fn write_session(home: &Home, id: &str, message_ids: std::ops::RangeInclusive<u64>) {
    let id = SessionId::parse(id).unwrap();
    let mut meta = fallback_meta(&id);
    meta.title = format!("show {id}");
    let mut text = serde_json::to_string(&header(&meta)).unwrap() + "\n";
    for number in message_ids {
        let new = speech(1, "SM", &format!("m{number}"), number as i64);
        let record = LogRecord::Message(new.into_message(number, id.clone()));
        text += &(serde_json::to_string(&record).unwrap() + "\n");
    }
    fs::write(home.paths.sessions.join(format!("{id}.jsonl")), text).unwrap();
}

#[test]
fn memory_is_bounded_and_older_messages_come_from_disk() {
    let home = home();
    let more = RECENT_MESSAGES as u64;
    write_session(&home, "20270113-080000", 1..=10);
    write_session(&home, "20270114-080000", 11..=20);
    write_session(&home, "20270114-080000-2", 21..=more + 15);
    let mut log = home.open(0);
    assert_eq!(log.recent().len(), RECENT_MESSAGES);
    assert_eq!(log.recent()[0].id, 16);
    assert_eq!(add(&mut log, "new", 1).id, more + 16);
    assert_eq!(log.recent().len(), RECENT_MESSAGES);
    assert_eq!(log.recent()[0].id, 17);

    let since = |since_id, limit| TranscriptQuery {
        since_id: Some(since_id),
        limit: Some(limit),
        ..Default::default()
    };
    // Across two old files and the memory, without a gap or a repetition.
    let reply = query(&log, since(5, 20));
    assert_eq!(ids(&reply.messages), (6..=25).collect::<Vec<_>>());
    assert!(reply.has_more);
    assert_eq!(ids(&query(&log, since(0, 3)).messages), [1, 2, 3]);
    let from_time = TranscriptQuery {
        since_ms: Some(at(9).timestamp_millis()),
        limit: Some(3),
        ..Default::default()
    };
    assert_eq!(ids(&query(&log, from_time).messages), [9, 10, 11]);

    // A flag on a message that is only on disk.
    let flagged = log.set_flagged(3, true).unwrap();
    assert_eq!((flagged.id, flagged.flagged), (3, true));
    assert_eq!(flagged.session_id.as_str(), "20270113-080000");
    assert!(query(&log, since(2, 1)).messages[0].flagged);
}

#[test]
fn flags_are_saved_and_can_be_taken_back() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    add(&mut log, "two", 2);
    assert!(log.set_flagged(1, true).unwrap().flagged);
    log.set_flagged(2, true).unwrap();
    log.set_flagged(2, false).unwrap();
    let lines = || {
        fs::read_to_string(home.file(&log, "jsonl"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(lines(), 6);
    assert!(log.recent()[0].flagged && !log.recent()[1].flagged);
    let error = log.set_flagged(3, true).unwrap_err();
    assert_eq!(ApiError::from(error).code, ErrorCode::NotFound);
    log.set_flagged(1, true).unwrap(); // no change, no record
    assert_eq!(
        fs::read_to_string(home.file(&log, "jsonl"))
            .unwrap()
            .lines()
            .count(),
        6
    );
    let log = home.open(3);
    assert!(log.recent()[0].flagged && !log.recent()[1].flagged);
}

#[test]
fn a_new_session_gets_its_own_file_and_continues_the_ids() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    let first = log.current().id.clone();
    let title = Some(" Sound\ncheck ".into());
    // In the same second as the first one.
    let second = log.start_session(title, at(0)).unwrap().clone();
    assert_eq!(
        (second.title.as_str(), second.message_count),
        ("Sound check", 0)
    );
    assert_eq!(second.id.as_str(), format!("{first}-2"));
    let message = add(&mut log, "two", 2);
    assert_eq!((message.id, message.session_id), (2, second.id.clone()));
    let title = log
        .start_session(Some("  ".into()), at(5))
        .unwrap()
        .title
        .clone();
    assert_eq!(title, default_title(at(5)));
    let sessions = log.sessions().unwrap();
    assert_eq!(sessions.len(), 3);
    assert_eq!(
        (&sessions[1].id, sessions[1].message_count),
        (&second.id, 1)
    );
    assert_eq!(
        (&sessions[2].id, sessions[2].ended_at),
        (&first, Some(at(0)))
    );
    assert_eq!(log.recent().len(), 2);
}

#[test]
fn sessions_of_one_second_sort_by_number() {
    let home = home();
    for name in [
        "20270101-000000-10",
        "20270101-000000-2",
        "20270101-000000",
        "20270102-000000",
    ] {
        fs::write(home.paths.sessions.join(format!("{name}.jsonl")), "").unwrap();
    }
    let ids = session_ids(&home.paths.sessions).unwrap();
    let names: Vec<&str> = ids.iter().map(SessionId::as_str).collect();
    assert_eq!(
        names,
        [
            "20270102-000000",
            "20270101-000000-10",
            "20270101-000000-2",
            "20270101-000000"
        ]
    );
}

#[test]
fn messages_that_cannot_be_saved_are_shown_and_saved_later() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    // Tests may run as root, so permissions do not stop them. A folder in the place of the file does.
    log.file = None;
    let path = home.file(&log, "jsonl");
    let aside = home.paths.sessions.join("aside");
    fs::rename(&path, &aside).unwrap();
    fs::create_dir(&path).unwrap();

    let mut lost = Vec::new();
    for (seconds, text) in [(2, "two"), (3, "three")] {
        let appended = log.append(speech(1, "SM", text, seconds));
        lost.push(appended.message.id);
        assert!(matches!(appended.saved, Err(SessionLogError::Io { .. })));
    }
    // Above everything that the next run counts up to, if they never reach the disk.
    let two = lost[0];
    assert!(two > 1_700_000_000 && lost == [two, two + 1]);
    assert_eq!(log.recent().len(), 3);
    assert!(log.set_flagged(two, true).unwrap().flagged);
    let session = log.current().id.clone();
    assert!(log.start_session(None, at(4)).is_err());
    assert_eq!(log.current().id, session);

    fs::remove_dir(&path).unwrap();
    fs::rename(&aside, &path).unwrap();
    add(&mut log, "four", 5);
    let log = home.open(6);
    assert_eq!(
        ids(log.recent().iter().cloned().collect::<Vec<_>>().as_slice()),
        [1, two, two + 1, two + 2]
    );
    assert!(log.recent()[1].flagged);
}

#[test]
fn a_deleted_folder_is_created_again() {
    let home = home();
    let mut log = home.open(0);
    log.file = None;
    fs::remove_dir_all(&home.paths.sessions).unwrap();
    add(&mut log, "one", 1);
    let title = log.current().title.clone();
    let log = home.open(2);
    assert_eq!((&log.current().title, log.last_id()), (&title, 1));
}

#[test]
fn the_other_formats_are_written_live() {
    let home = home();
    let all = [
        LogFormat::Jsonl,
        LogFormat::Txt,
        LogFormat::Csv,
        LogFormat::Srt,
    ];
    let mut log = SessionLog::open(&home.paths, options(&all), at(0)).unwrap();
    add(&mut log, "one", 1);
    drop(log);
    let mut log = SessionLog::open(&home.paths, options(&all), at(2)).unwrap();
    add(&mut log, "two", 3);
    let read = |extension| fs::read_to_string(home.file(&log, extension)).unwrap();
    let (txt, csv, srt) = (read("txt"), read("csv"), read("srt"));
    assert!(
        txt.contains("  SM: one\n") && txt.ends_with("  SM: two\n"),
        "{txt}"
    );
    assert_eq!(txt.lines().count(), 5);
    assert_eq!(
        (csv.lines().count(), csv.matches("id,time").count()),
        (3, 1)
    );
    assert_eq!(
        srt,
        "1\n00:00:01,000 --> 00:00:03,500\nSM: one\n\n\
         2\n00:00:03,000 --> 00:00:05,500\nSM: two\n\n"
    );

    log.set_formats(vec![LogFormat::Jsonl, LogFormat::Srt]);
    add(&mut log, "three", 4);
    assert_eq!(fs::read_to_string(home.file(&log, "txt")).unwrap(), txt);
    assert!(
        fs::read_to_string(home.file(&log, "srt"))
            .unwrap()
            .contains("\n3\n")
    );
}

#[test]
fn a_problem_with_another_format_is_reported_but_the_message_is_safe() {
    let home = home();
    let both = [LogFormat::Jsonl, LogFormat::Txt];
    let mut log = SessionLog::open(&home.paths, options(&both), at(0)).unwrap();
    let txt = home.file(&log, "txt");
    fs::create_dir(&txt).unwrap();
    // The message is saved, so this is no trouble with the log, and its id stays small.
    assert_eq!(add(&mut log, "one", 1).id, 1);
    assert!(log.unsaved.is_empty());
    assert_eq!(home.open(2).recent().len(), 1);
    let trouble = log.text_trouble().unwrap().clone();
    assert!(trouble.error.message.contains(".txt"), "{}", trouble.error);
    // Solved only when the file works, and it is the same trouble all the time.
    for _ in 0..3 {
        log.retry().unwrap();
        assert_eq!(log.text_trouble(), Some(&trouble));
        assert_eq!(log.trouble(), None);
    }
    fs::remove_dir(&txt).unwrap();
    log.retry().unwrap();
    assert_eq!(log.text_trouble(), None);
    assert_eq!(
        fs::read_to_string(&txt).unwrap(),
        export(&log, ExportFormat::Txt)
    );
    // Without the format there is nothing to repair.
    fs::remove_file(&txt).unwrap();
    fs::create_dir(&txt).unwrap();
    add(&mut log, "two", 3);
    assert!(log.text_trouble().is_some());
    log.set_formats(vec![LogFormat::Jsonl]);
    assert_eq!(log.text_trouble(), None);
}

fn export(log: &SessionLog, format: ExportFormat) -> String {
    let reply = log.export(None, format).unwrap();
    let id = &log.current().id;
    assert!(
        reply
            .path
            .ends_with(format!("sessions/exports/{id}.{}", format.extension()))
    );
    assert_eq!(reply.message_count, log.current().message_count);
    fs::read_to_string(reply.path).unwrap()
}

#[test]
fn exports_have_the_right_form() {
    let home = home();
    let mut log = home.open(0);
    let mut first = speech(1, "=SM", "+Dijo \"dale\",\n\n1 --> 2", 3661);
    first.keywords = vec![
        KeywordHit {
            keyword: "FOH".into(),
            start: 0,
            end: 1,
        },
        KeywordHit {
            keyword: "FOH".into(),
            start: 2,
            end: 3,
        },
        KeywordHit {
            keyword: "audio".into(),
            start: 3,
            end: 4,
        },
    ];
    log.append(first).saved.unwrap();
    let marker = NewMessage::system(SystemMarker::AudioMissed, at(10), "Audio was missed");
    log.append(marker).saved.unwrap();
    // Speech that began before the session.
    log.append(speech(2, "Ana", "Señal", -5)).saved.unwrap();
    log.set_flagged(3, true).unwrap();

    let time = |seconds| {
        at(seconds)
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S,UTC%:z")
    };
    let local = |seconds| {
        at(seconds)
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S")
    };
    let day_time = |seconds| time(seconds).to_string().replace(',', " (") + ")";
    assert_eq!(
        export(&log, ExportFormat::Csv),
        format!(
            "\u{feff}id,time,utc_offset,channel,sender,kind,language,text,duration_ms,keywords,flagged,unclear\r\n\
             1,{},1,\"'=SM\",speech,es,\"'+Dijo \"\"dale\"\", 1 --> 2\",2500,\"FOH; audio\",false,false\r\n\
             2,{},,\"OpenComm\",system,unknown,\"Audio was missed\",0,\"\",false,false\r\n\
             3,{},2,\"Ana\",speech,es,\"Señal\",2500,\"\",true,false\r\n",
            time(3661),
            time(10),
            time(-5)
        )
    );
    assert_eq!(
        export(&log, ExportFormat::Srt),
        "1\n00:00:00,000 --> 00:00:02,500\nAna: Señal\n\n\
         2\n00:00:10,000 --> 00:00:11,500\nOpenComm: Audio was missed\n\n\
         3\n01:01:01,000 --> 01:01:03,500\n=SM: +Dijo \"dale\", 1 -> 2\n\n"
    );
    let txt = export(&log, ExportFormat::Txt);
    assert!(txt.starts_with(&format!("{}\n{}\n\n", log.current().title, day_time(0))));
    assert!(
        txt.contains(&format!("{}  * Ana: Señal\n", local(-5))),
        "{txt}"
    );
    let json: serde_json::Value = serde_json::from_str(&export(&log, ExportFormat::Json)).unwrap();
    assert_eq!(json["session"]["id"], log.current().id.as_str());
    assert_eq!(json["messages"][2]["flagged"], true);
    let back: Message = serde_json::from_value(json["messages"][0].clone()).unwrap();
    assert_eq!(back, log.recent()[0]);

    // A second export replaces the first, and an export is not a session.
    export(&log, ExportFormat::Csv);
    assert_eq!(log.sessions().unwrap().len(), 1);
    let unknown = SessionId::parse("20200101-000000").unwrap();
    let error = log.export(Some(&unknown), ExportFormat::Txt).unwrap_err();
    assert!(matches!(error, SessionLogError::NoSession(_)));
}

#[test]
fn unclear_messages_are_marked_everywhere() {
    let home = home();
    let mut log = home.open(0);
    let mut message = speech(1, "SM", "sube el monitor", 1);
    message.unclear = true;
    log.append(message).saved.unwrap();
    add(&mut log, "dale", 2);
    let marked = "SM: [unclear] sube el monitor\n";
    for format in [ExportFormat::Txt, ExportFormat::Srt] {
        let text = export(&log, format);
        assert!(
            text.contains(marked) && text.contains("SM: dale\n"),
            "{text}"
        );
    }
    let csv = export(&log, ExportFormat::Csv);
    let last_cells: Vec<_> = csv.lines().map(|l| l.rsplit(',').next().unwrap()).collect();
    assert_eq!(last_cells, ["unclear", "true", "false"]);
    let log = home.open(3);
    assert!(log.recent()[0].unclear && !log.recent()[1].unclear);
}

#[test]
fn a_deleted_old_session_does_not_hide_the_others() {
    let home = home();
    let more = RECENT_MESSAGES as u64;
    write_session(&home, "20270113-080000", 1..=10);
    write_session(&home, "20270114-080000", 11..=20);
    write_session(&home, "20270114-090000", 21..=more + 20);
    let mut log = home.open(0);
    fs::remove_file(home.paths.sessions.join("20270113-080000.jsonl")).unwrap();
    let since = TranscriptQuery {
        since_id: Some(0),
        limit: Some(12),
        ..Default::default()
    };
    let reply = query(&log, since);
    assert_eq!(ids(&reply.messages), (11..=22).collect::<Vec<_>>());
    assert!(reply.has_more);
    let error = log.set_flagged(3, true).unwrap_err();
    assert!(matches!(error, SessionLogError::NoMessage(3)), "{error}");
}

#[test]
fn clips_are_16_bit_wav_files() {
    let home = home();
    let mut log = home.open(0);
    let message = add(&mut log, "one", 1);
    let path = log
        .save_clip(&message, &[0.0, 2.0, -1.0, f32::NAN])
        .unwrap();
    assert!(path.ends_with(format!("clips/{}/1.wav", message.session_id)));
    let mut wav = hound::WavReader::open(path).unwrap();
    assert_eq!((wav.spec().sample_rate, wav.spec().channels), (16_000, 1));
    let samples: Vec<i16> = wav.samples().map(Result::unwrap).collect();
    assert_eq!(samples, [0, i16::MAX, -i16::MAX, 0]);
}

#[test]
fn a_clock_that_was_set_back_does_not_break_the_order() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    let earlier = at(0) - TimeDelta::days(3);
    let mut log = SessionLog::open(&home.paths, options(&[]), earlier).unwrap();
    assert_eq!(add(&mut log, "two", 2).id, 2);
    let log = home.open(10);
    assert_eq!(log.last_id(), 2);
    assert_eq!(
        texts(&query(&log, Default::default()).messages),
        ["one", "two"]
    );
}

#[test]
fn a_query_that_needs_the_disk_can_run_on_another_thread() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "old", 1);
    add(&mut log, "older than memory", 2);
    log.recent.pop_front();
    let since = |since_id| TranscriptQuery {
        since_id: Some(since_id),
        ..Default::default()
    };
    assert!(!log.prepare_query(&since(1), |_| None).needs_disk());
    let job = log.prepare_query(&since(0), |_| None);
    assert!(job.needs_disk());
    let run = std::thread::spawn(move || job.run());
    // The log goes on, and the job does not see it.
    add(&mut log, "new", 3);
    let reply = run.join().unwrap();
    assert_eq!((ids(&reply.messages), reply.next_since_id), (vec![1, 2], 2));
}

#[test]
fn a_log_in_memory_keeps_the_ids_going_and_reaches_the_disk_later() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "saved", 1);
    drop(log);

    let error = SessionLogError::NoMessage(0);
    let options = options(&[LogFormat::Jsonl]);
    let folder = home.paths.sessions.clone();
    let away = home.paths.config_dir.join("away");
    // Readable, but the new file cannot be made: the ids are known, and may still never be saved.
    let log = SessionLog::open_in_memory(&home.paths, options.clone(), at(10), &error);
    assert_eq!(log.last_id(), id_from_time(at(10)));
    assert_eq!(log.trouble().unwrap().unsaved, 0);

    // A file in place of the folder: nothing can be read or written, not even by root.
    fs::rename(&folder, &away).unwrap();
    fs::write(&folder, "").unwrap();
    let mut log = SessionLog::open_in_memory(&home.paths, options, at(20), &error);
    let first = MessageId::try_from(at(20).timestamp()).unwrap() + 1;
    let appended = log.append(speech(1, "SM", "in memory", 21));
    assert_eq!(appended.message.id, first);
    assert!(appended.saved.is_err());
    assert!(log.retry().is_err());
    let trouble = log.trouble().unwrap();
    assert_eq!((trouble.since, trouble.unsaved), (at(20), 1));
    assert_eq!(
        texts(&query(&log, TranscriptQuery::default()).messages),
        ["in memory"]
    );

    fs::remove_file(&folder).unwrap();
    fs::rename(&away, &folder).unwrap();
    log.retry().unwrap();
    assert_eq!(log.trouble(), None);
    add(&mut log, "on disk again", 22);
    drop(log);
    let log = home.open(30);
    let all: Vec<_> = log.recent().iter().map(|m| m.id).collect();
    assert_eq!(all, [1, first, first + 1]);
}

#[test]
fn speech_that_was_not_understood_has_a_placeholder_in_files() {
    let home = home();
    let mut log = SessionLog::open(
        &home.paths,
        options(&[LogFormat::Txt, LogFormat::Csv, LogFormat::Srt]),
        at(0),
    )
    .unwrap();
    let mut new = speech(1, "SM", "", 1);
    new.unclear = true;
    log.append(new).saved.unwrap();
    for extension in ["txt", "csv", "srt"] {
        let text = fs::read_to_string(home.file(&log, extension)).unwrap();
        assert!(text.contains("(speech, not understood)"), "{text}");
        assert!(!text.contains("[unclear]"), "{text}");
    }
}

fn on_disk(home: &Home, log: &SessionLog) -> Vec<MessageId> {
    let content = read_session(&home.file(log, "jsonl"), &log.current().id).unwrap();
    ids(&content.messages)
}

#[test]
fn a_folder_that_is_moved_or_deleted_while_open_is_made_again_with_everything() {
    for deleted in [true, false] {
        let home = home();
        let formats = [LogFormat::Jsonl, LogFormat::Txt, LogFormat::Srt];
        let mut log = SessionLog::open(&home.paths, options(&formats), at(0)).unwrap();
        for (seconds, text) in [(1, "one"), (2, "two"), (3, "three")] {
            assert!(!log.append(speech(1, "SM", text, seconds)).recreated);
        }
        log.set_flagged(2, true).unwrap();
        // Older than the memory: it can only come from the file that is still open.
        log.recent.pop_front();
        let before = fs::read_to_string(home.file(&log, "txt")).unwrap();
        if deleted {
            fs::remove_dir_all(&home.paths.sessions).unwrap();
        } else {
            let away = home.paths.config_dir.join("away");
            fs::rename(&home.paths.sessions, away).unwrap();
        }

        let appended = log.append(speech(1, "SM", "four", 4));
        appended.saved.unwrap();
        assert!(appended.recreated);
        assert_eq!(on_disk(&home, &log), [1, 2, 3, 4]);
        let txt = fs::read_to_string(home.file(&log, "txt")).unwrap();
        assert!(
            txt.starts_with(&before) && txt.ends_with("SM: four\n"),
            "{txt}"
        );
        let srt = fs::read_to_string(home.file(&log, "srt")).unwrap();
        assert!(srt.contains("\n4\n") && srt.starts_with("1\n"), "{srt}");
        // Reported once.
        let appended = log.append(speech(1, "SM", "five", 5));
        assert!(!appended.recreated && appended.saved.is_ok());
        assert_eq!(log.trouble(), None);

        let log = home.open(6);
        assert_eq!(log.current().message_count, 5);
        assert!(log.recent()[1].flagged);
    }
}

#[test]
fn a_file_that_was_replaced_or_emptied_gets_what_it_lacks() {
    let home = home();
    let mut log = home.open(0);
    for seconds in 1..=3 {
        add(&mut log, "x", seconds);
    }
    let path = home.file(&log, "jsonl");

    // An editor or a sync program writes a new file with the same content.
    let copy = home.paths.sessions.join("copy");
    fs::copy(&path, &copy).unwrap();
    fs::rename(&copy, &path).unwrap();
    assert!(!log.append(speech(1, "SM", "x", 4)).recreated);
    assert_eq!(on_disk(&home, &log), [1, 2, 3, 4]);

    // An old copy comes back, without the last messages.
    let text = fs::read_to_string(&path).unwrap();
    let old: Vec<&str> = text.lines().take(3).collect();
    fs::write(&copy, old.join("\n")).unwrap();
    fs::rename(&copy, &path).unwrap();
    assert!(log.append(speech(1, "SM", "x", 5)).recreated);
    assert_eq!(on_disk(&home, &log), [1, 2, 3, 4, 5]);

    // Emptied in place: it is still the same file.
    fs::write(&path, "").unwrap();
    assert!(log.append(speech(1, "SM", "x", 6)).recreated);
    assert_eq!(on_disk(&home, &log), [1, 2, 3, 4, 5, 6]);
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .starts_with(r#"{"type":"session""#)
    );
}

#[test]
fn a_file_that_vanished_while_it_was_closed_comes_back_from_memory() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    add(&mut log, "two", 2);
    drop(log);
    // Resumed, and not opened yet.
    let mut log = home.open(3);
    fs::remove_dir_all(&home.paths.sessions).unwrap();
    let appended = log.append(speech(1, "SM", "three", 4));
    assert!(appended.recreated);
    assert_eq!(on_disk(&home, &log), [1, 2, 3]);

    // The folder goes away and cannot be made again for a while.
    fs::remove_dir_all(&home.paths.sessions).unwrap();
    fs::write(&home.paths.sessions, "").unwrap();
    let appended = log.append(speech(1, "SM", "four", 5));
    let four = appended.message.id;
    assert!(appended.saved.is_err() && !appended.recreated);
    assert_eq!(log.trouble().unwrap().unsaved, 1);
    fs::remove_file(&home.paths.sessions).unwrap();
    log.retry().unwrap();
    assert_eq!(on_disk(&home, &log), [1, 2, 3, four]);
    // The end of the trouble tells it already.
    assert!(!log.append(speech(1, "SM", "five", 6)).recreated);
}

#[test]
fn a_new_session_starts_also_after_the_folder_was_deleted() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    let first = log.current().id.clone();
    fs::remove_dir_all(&home.paths.sessions).unwrap();
    log.start_session(None, at(60)).unwrap();
    let sessions = log.sessions().unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!((&sessions[1].id, sessions[1].message_count), (&first, 1));
    assert_eq!(sessions[1].ended_at, Some(at(60)));
}

/// The time zone belongs to the process, so this test starts itself again in New York.
#[test]
fn the_hour_that_comes_twice_can_be_told_apart() {
    const NAME: &str = "session::tests::the_hour_that_comes_twice_can_be_told_apart";
    const ZONE: &str = "EST5EDT,M3.2.0,M11.1.0";
    if std::env::var("TZ").as_deref() != Ok(ZONE) {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture"])
            .env("TZ", ZONE)
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&run.stdout);
        assert!(
            run.status.success() && output.contains("1 passed"),
            "{output}"
        );
        return;
    }
    let time = |text: &str| text.parse::<DateTime<Utc>>().unwrap();
    let home = home();
    let start = time("2026-11-01T04:00:00Z");
    let both = [LogFormat::Txt, LogFormat::Csv];
    let mut log = SessionLog::open(&home.paths, options(&both), start).unwrap();
    for (at, text) in [
        ("2026-11-01T05:30:00Z", "before"),
        ("2026-11-01T06:30:00Z", "after"),
        ("2026-11-01T06:31:00Z", "later"),
    ] {
        let mut message = speech(1, "SM", text, 0);
        message.time = time(at);
        log.append(message).saved.unwrap();
    }
    let read = |extension| fs::read_to_string(home.file(&log, extension)).unwrap();
    let title = &log.current().title;
    let txt = format!(
        "{title}\n2026-11-01 00:00:00 (UTC-04:00)\n\n\
         2026-11-01 01:30:00  SM: before\n\
         --- from here on the times are UTC-05:00 ---\n\
         2026-11-01 01:30:00  SM: after\n\
         2026-11-01 01:31:00  SM: later\n"
    );
    assert_eq!(read("txt"), txt);
    assert_eq!(export(&log, ExportFormat::Txt), txt);
    let csv = read("csv");
    assert!(
        csv.starts_with("\u{feff}id,time,utc_offset,channel,"),
        "{csv}"
    );
    assert!(
        csv.contains("\n1,2026-11-01 01:30:00,UTC-04:00,1,"),
        "{csv}"
    );
    assert!(
        csv.contains("\n2,2026-11-01 01:30:00,UTC-05:00,1,"),
        "{csv}"
    );
    assert_eq!(export(&log, ExportFormat::Csv), csv);
}

#[test]
fn an_old_file_is_kept_open_until_its_messages_are_safe() {
    let home = home();
    let mut log = home.open(0);
    for seconds in 1..=3 {
        add(&mut log, "x", seconds);
    }
    log.recent.pop_front(); // older than the memory
    fs::remove_dir_all(&home.paths.sessions).unwrap();
    fs::write(&home.paths.sessions, "").unwrap();
    let appended = log.append(speech(1, "SM", "x", 4));
    let four = appended.message.id;
    assert!(appended.saved.is_err());
    assert!(log.append(speech(1, "SM", "x", 5)).saved.is_err());
    fs::remove_file(&home.paths.sessions).unwrap();
    let appended = log.append(speech(1, "SM", "x", 6));
    assert!(appended.recreated && appended.saved.is_ok());
    assert_eq!(appended.not_restored, 0);
    assert_eq!(on_disk(&home, &log), [1, 2, 3, four, four + 1, four + 2]);

    // Without the old file, only the memory is left, and the reply says how much is missing.
    log.recent.pop_front();
    log.recent.pop_front();
    log.file = None;
    fs::remove_dir_all(&home.paths.sessions).unwrap();
    let appended = log.append(speech(1, "SM", "x", 7));
    assert!(appended.recreated);
    assert_eq!(appended.not_restored, 3);
    assert_eq!(on_disk(&home, &log), [four, four + 1, four + 2, four + 3]);
}

/// Ids that somebody has seen are never given again, also when they never reached the disk.
#[test]
fn ids_of_messages_that_were_lost_are_never_given_again() {
    let clock = || MessageId::try_from(Utc::now().timestamp()).unwrap();
    // The folder can be read, but nothing can be written.
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "saved", 1);
    drop(log);
    let error = SessionLogError::NoMessage(0);
    let log = SessionLog::open_in_memory(&home.paths, options(&[]), Utc::now(), &error);
    assert!(log.last_id() + 5 > clock(), "{}", log.last_id());

    // The disk fills up while the app runs. Nothing is written after that.
    let mut log = home.open(2);
    let path = home.file(&log, "jsonl");
    let aside = home.paths.config_dir.join("aside");
    fs::rename(&path, &aside).unwrap();
    fs::create_dir(&path).unwrap();
    let before = clock();
    let first = log.append(speech(1, "SM", "lost", 3));
    assert!(first.saved.is_err() && first.message.id >= before);
    let second = log.append(speech(1, "SM", "lost too", 4));
    assert_eq!(second.message.id, first.message.id + 1);
    assert_eq!(log.last_id(), second.message.id);
    assert_eq!(ids(&query(&log, Default::default()).messages).len(), 3);
    drop(log);

    // The next run knows nothing of them, and tells it to a client that does.
    fs::remove_dir(&path).unwrap();
    fs::rename(&aside, &path).unwrap();
    let mut log = home.open(5);
    assert_eq!(add(&mut log, "next run", 6).id, 2);
    let since = TranscriptQuery {
        since_id: Some(second.message.id),
        ..Default::default()
    };
    assert!(query(&log, since).ids_restarted);

    // A session file that cannot be read may hold any id.
    let circle = home.paths.sessions.join("20270115-090000.jsonl");
    std::os::unix::fs::symlink(&circle, &circle).unwrap();
    let log = SessionLog::open(&home.paths, options(&[]), Utc::now()).unwrap();
    assert!(log.last_id() + 5 > clock(), "{}", log.last_id());
}

/// Moved to an archive by somebody, for example.
#[test]
fn a_folder_that_was_moved_away_does_not_hide_the_session() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    add(&mut log, "two", 2);
    let away = home.paths.config_dir.join("away");
    fs::rename(&home.paths.sessions, &away).unwrap();
    let sessions = log.sessions().unwrap();
    assert_eq!(sessions, [log.current().clone()]);
    assert!(export(&log, ExportFormat::Txt).contains("SM: one\n"));

    // It cannot be made again either.
    fs::remove_dir_all(&home.paths.sessions).unwrap();
    fs::write(&home.paths.sessions, "").unwrap();
    assert_eq!(log.sessions().unwrap(), [log.current().clone()]);
}

#[test]
fn a_text_file_with_a_gap_is_written_anew() {
    let home = home();
    let all = [LogFormat::Txt, LogFormat::Csv, LogFormat::Srt];
    let mut log = SessionLog::open(&home.paths, options(&all), at(0)).unwrap();
    add(&mut log, "one", 1);
    let (txt, aside) = (home.file(&log, "txt"), home.paths.config_dir.join("aside"));
    for extension in ["txt", "csv", "srt"] {
        let path = home.file(&log, extension);
        fs::rename(&path, aside.with_extension(extension)).unwrap();
        fs::create_dir(&path).unwrap();
    }
    for (text, seconds) in [("two", 2), ("three", 3)] {
        let _ = log.append(speech(1, "SM", text, seconds));
    }
    for extension in ["txt", "csv", "srt"] {
        let path = home.file(&log, extension);
        fs::remove_dir(&path).unwrap();
        fs::rename(aside.with_extension(extension), &path).unwrap();
    }
    let _ = log.append(speech(1, "SM", "four", 4));
    let expected = export(&log, ExportFormat::Txt);
    for text in ["one", "two", "three", "four"] {
        assert!(expected.contains(text));
    }
    assert_eq!(fs::read_to_string(txt).unwrap(), expected);
    for (format, extension) in [(ExportFormat::Csv, "csv"), (ExportFormat::Srt, "srt")] {
        let live = fs::read_to_string(home.file(&log, extension)).unwrap();
        assert_eq!(live, export(&log, format));
    }
}

/// The gap was not closed before the crash, and nobody knows of it after the restart.
#[test]
fn a_gap_in_a_text_file_is_closed_after_a_crash() {
    let home = home();
    let all = [LogFormat::Txt, LogFormat::Csv, LogFormat::Srt];
    let open = |seconds| SessionLog::open(&home.paths, options(&all), at(seconds)).unwrap();
    let mut log = open(0);
    add(&mut log, "one", 1);
    let files = ["txt", "csv", "srt"].map(|extension| home.file(&log, extension));
    let gap = files
        .clone()
        .map(|path| (path.clone(), fs::read(path).unwrap()));
    add(&mut log, "two", 2);
    add(&mut log, "three", 3);
    drop(log);
    for (path, bytes) in &gap {
        fs::write(path, bytes).unwrap();
    }
    let complete = |log: &SessionLog| {
        for (path, format) in
            files
                .iter()
                .zip([ExportFormat::Txt, ExportFormat::Csv, ExportFormat::Srt])
        {
            assert_eq!(fs::read_to_string(path).unwrap(), export(log, format));
        }
    };
    // At once, and the next messages go on from there.
    let mut log = open(4);
    assert!(log.text_trouble().is_none());
    complete(&log);
    add(&mut log, "four", 5);
    complete(&log);

    // The trouble is still there after the restart: it is told, and solved with a later message.
    drop(log);
    fs::remove_file(&files[0]).unwrap();
    fs::create_dir(&files[0]).unwrap();
    let mut log = open(6);
    assert!(log.text_trouble().is_some());
    fs::remove_dir(&files[0]).unwrap();
    add(&mut log, "five", 7);
    assert!(log.text_trouble().is_none());
    complete(&log);

    // A session that was closed has no gap, so what somebody wrote into its file stays.
    log.close(at(8)).unwrap();
    drop(log);
    append_raw(&files[0], b"a note\n");
    let mut log = open(9);
    add(&mut log, "six", 10);
    let text = fs::read_to_string(&files[0]).unwrap();
    assert!(text.contains("a note") && text.contains("six"), "{text}");
}

#[test]
fn a_session_that_was_not_closed_tells_since_when_the_app_was_not_running() {
    let home = home();
    let mut log = home.open(0);
    assert_eq!(log.interrupted_since(), None);
    add(&mut log, "one", 60);
    drop(log);
    let mut log = home.open(100);
    assert_eq!(log.interrupted_since(), Some(at(60)));
    // Nobody spoke for a while, but the app was running.
    add(&mut log, "two", 101);
    log.still_running(at(400));
    drop(log);
    assert_eq!(home.open(500).interrupted_since(), Some(at(400)));
    // A clock that was set back must not give a time in the future.
    let mut log = home.open(300);
    assert_eq!(log.interrupted_since(), Some(at(101)));
    log.close(at(301)).unwrap();
    drop(log);
    assert_eq!(home.open(302).interrupted_since(), None);
    // Too old to be continued: a new session, and nothing was interrupted.
    let mut log = home.open(303);
    add(&mut log, "three", 304);
    drop(log);
    assert_eq!(home.open(304 + 3 * 60 * 60).interrupted_since(), None);
}

fn since(id: MessageId) -> TranscriptQuery {
    TranscriptQuery {
        since_id: Some(id),
        ..Default::default()
    }
}

/// A client that has the id of a message that was never saved must not wait in silence, and must not
/// take a new message for one that it has seen.
#[test]
fn an_id_that_the_log_jumped_over_was_never_given_out() {
    const LOST: MessageId = 1_800_000_050;
    let home = home();
    write_session(&home, "20270113-080000", 1..=3);
    // Written by a run without a folder for a while, after the messages up to LOST were lost.
    write_session(&home, "20270114-080000", LOST + 100..=LOST + 102);
    let mut log = home.open(0);
    assert_eq!(add(&mut log, "new", 1).id, LOST + 103);
    for (id, restarted) in [
        (0, false),
        (3, false),
        (4, true),
        (LOST, true),
        (LOST + 98, true),
        // `last_id` of the run that wrote the file, before its first message.
        (LOST + 99, false),
        (LOST + 100, false),
        (LOST + 103, false),
        (LOST + 104, true),
    ] {
        let reply = query(&log, since(id));
        assert_eq!(reply.ids_restarted, restarted, "{id}");
        assert_eq!(reply.messages.is_empty(), restarted || id == LOST + 103);
        if restarted {
            assert_eq!(reply.next_since_id, log.last_id());
        }
    }

    // The same session goes on, and its ids are known again.
    drop(log);
    let log = home.open(2);
    assert_eq!(log.last_id(), LOST + 103);
    assert!(log.never_given_out(LOST) && !log.never_given_out(3));
}

#[test]
fn ids_in_a_jump_of_this_run_were_never_given_out() {
    // The log is opened in memory, and its own last id is what a client goes on from.
    let home = home();
    write_session(&home, "20270113-080000", 1..=3);
    let error = SessionLogError::NoMessage(0);
    let log = SessionLog::open_in_memory(&home.paths, options(&[]), at(0), &error);
    let last = log.last_id();
    assert_eq!(last, id_from_time(at(0)));
    assert!(!log.never_given_out(last) && !log.never_given_out(3));
    assert!(log.never_given_out(4) && log.never_given_out(last - 1));

    // The disk fills up while the app runs.
    let mut log = home.open(0);
    let path = home.file(&log, "jsonl");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let lost = log.append(speech(1, "SM", "lost", 3)).message.id;
    assert!(log.never_given_out(4) && log.never_given_out(lost - 2));
    assert!(!log.never_given_out(3) && !log.never_given_out(lost));

    // Counting goes on after a damaged line and a deleted session: those ids were given out.
    let home = self::home();
    write_session(&home, "20270113-080000", 1..=3);
    write_session(&home, "20270114-080000", 40..=43);
    let log = home.open(0);
    assert!(!log.never_given_out(20));
    assert_eq!(ids(&query(&log, since(20)).messages), [40, 41, 42, 43]);
}

/// Switched on in the middle of a show, or emptied by a crash or a person.
#[test]
fn a_new_text_file_holds_the_whole_session() {
    let home = home();
    let mut log = home.open(0);
    add(&mut log, "one", 1);
    add(&mut log, "two", 2);
    let formats = [LogFormat::Jsonl, LogFormat::Txt, LogFormat::Srt];
    log.set_formats(formats.to_vec());
    add(&mut log, "three", 3);
    let matches = |log: &SessionLog, format, extension| {
        let live = fs::read_to_string(home.file(log, extension)).unwrap();
        assert_eq!(live, export(log, format));
    };
    matches(&log, ExportFormat::Txt, "txt");
    matches(&log, ExportFormat::Srt, "srt");

    // Switched off for a message.
    log.set_formats(vec![LogFormat::Jsonl]);
    add(&mut log, "four", 4);
    log.set_formats(formats.to_vec());
    add(&mut log, "five", 5);
    matches(&log, ExportFormat::Txt, "txt");
    drop(log);

    for (content, now) in [("", 6), ("header", 8)] {
        let mut log = SessionLog::open(&home.paths, options(&formats), at(now)).unwrap();
        let header = TextFormat::Txt.header(log.current());
        let content = if content.is_empty() { "" } else { &header };
        fs::write(home.file(&log, "txt"), content).unwrap();
        fs::remove_file(home.file(&log, "srt")).unwrap();
        add(&mut log, "after a crash", now);
        add(&mut log, "and on", now + 1);
        matches(&log, ExportFormat::Txt, "txt");
        matches(&log, ExportFormat::Srt, "srt");
    }
}

#[test]
fn the_newest_messages_of_a_session_come_in_one_answer() {
    let home = home();
    write_session(&home, "20270113-080000", 1..=3);
    let more = RECENT_MESSAGES as u64 + 10;
    write_session(&home, "20270115-080000", 4..=3 + more);
    let mut log = home.open(more as i64);
    let new = add(&mut log, "new", more as i64);
    assert_eq!(new.id, more + 4);

    // From memory.
    assert!(!log.reader().needs_disk(Some(100)));
    let reply = log.reader().newest(Some(100)).unwrap();
    assert_eq!(
        ids(&reply.messages),
        (more - 95..=more + 4).collect::<Vec<_>>()
    );
    // All of this session and nothing of the one before, also what is not saved yet.
    let path = home.file(&log, "jsonl");
    let aside = home.paths.config_dir.join("aside");
    fs::rename(&path, &aside).unwrap();
    fs::create_dir(&path).unwrap();
    let unsaved = log.append(speech(1, "SM", "unsaved", 1)).message.id;
    fs::remove_dir(&path).unwrap();
    fs::rename(&aside, &path).unwrap();
    let reader = log.reader();
    assert!(reader.needs_disk(None));
    let reply = reader.newest(None).unwrap();
    assert_eq!(
        ids(&reply.messages),
        (4..=more + 4).chain([unsaved]).collect::<Vec<_>>()
    );
    assert_eq!((reply.next_since_id, reply.has_more), (unsaved, false));
    assert_eq!(reply.session_id, log.current().id);
}

#[test]
fn the_last_messages_with_a_keyword_come_from_old_sessions_too() {
    let home = home();
    let mut log = home.open(0);
    let mut mention = |text: &str, sender: &str, keyword: bool, seconds| {
        let mut new = speech(1, sender, text, seconds);
        if keyword {
            let keyword = "audio".to_owned();
            new.keywords = vec![KeywordHit {
                keyword,
                start: 0,
                end: 5,
            }];
        }
        let id = log.append(new).message.id;
        if seconds % 10 == 0 {
            log.start_session(None, at(seconds)).unwrap();
        }
        id
    };
    let first = mention("audio one", "SM", true, 1);
    mention("nothing", "SM", false, 10);
    let second = mention("audio two", "Light \"FOH\"", true, 11);
    let third = mention("audio three", "SM", true, 20);
    drop(log);
    write_session(&home, "20270116-080000", 5..=RECENT_MESSAGES as u64 + 20);
    let mut log = home.open(90_000);
    let keywords = |limit| TranscriptQuery {
        keywords_only: true,
        limit: Some(limit),
        ..Default::default()
    };
    assert_eq!(ids(&query(&log, keywords(2)).messages), [second, third]);
    assert_eq!(
        ids(&query(&log, keywords(9)).messages),
        [first, second, third]
    );
    let mut new = speech(1, "SM", "audio four", 90_001);
    new.keywords = vec![KeywordHit {
        keyword: "audio".into(),
        start: 0,
        end: 5,
    }];
    let fourth = log.append(new).message.id;
    assert!(!log.prepare_query(&keywords(1), |_| None).needs_disk());
    assert_eq!(
        ids(&query(&log, keywords(3)).messages),
        [second, third, fourth]
    );
    let from_start = TranscriptQuery {
        since_id: Some(first),
        ..keywords(1)
    };
    let reply = query(&log, from_start);
    assert_eq!((ids(&reply.messages), reply.has_more), (vec![second], true));

    // A name that nobody has or had is told, and one from an old session is no mistake.
    let named = |name: &str| TranscriptQuery {
        channels: vec![ChannelSelector::Name(name.into())],
        ..keywords(9)
    };
    let reply = query(&log, named("light \"foh\""));
    assert_eq!(
        (ids(&reply.messages), reply.warnings),
        (vec![second], vec![])
    );
    let reply = query(&log, named("Lihgt"));
    assert!(reply.messages.is_empty());
    assert_eq!(reply.warnings.len(), 1);
    assert!(
        reply.warnings[0].contains("\"Lihgt\""),
        "{:?}",
        reply.warnings
    );
    // The app itself never says a keyword.
    let app = |keywords_only, others: &[&str]| {
        let mut names = vec!["OpenComm"];
        names.extend(others);
        let channels = names
            .iter()
            .map(|name| ChannelSelector::Name((*name).into()));
        let query = TranscriptQuery {
            channels: channels.collect(),
            keywords_only,
            ..Default::default()
        };
        super::tests::query(&log, query).warnings
    };
    assert_eq!(app(false, &[]), [""; 0]);
    assert_eq!(app(true, &["light \"foh\""]), [""; 0]);
    assert_eq!(app(true, &[]).len(), 1);
    assert!(app(true, &[])[0].contains("keywords_only"));
    // A channel in the configuration that said nothing yet.
    let reply = log.query(&named("Video"), |_| Some(channel(7)));
    assert!(reply.warnings.is_empty());
}

/// Files of older versions do not say it, and the limits may change.
#[test]
fn late_messages_are_late_when_they_are_read_again() {
    let home = home();
    let mut log = home.open(0);
    let mut new = speech(1, "SM", "late", 1);
    new.latency_ms = Some(9000);
    assert!(log.append(new).message.late);
    add(&mut log, "in time", 2);
    let path = home.file(&log, "jsonl");
    drop(log);
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches(",\"late\":true").count(), 1);
    fs::write(&path, text.replace(",\"late\":true", "")).unwrap();
    let mut log = home.open(3);
    let late: Vec<bool> = query(&log, since(0))
        .messages
        .iter()
        .map(|m| m.late)
        .collect();
    assert_eq!(late, [true, false]);
    assert!(log.set_flagged(1, true).unwrap().late);
    assert!(export(&log, ExportFormat::Json).contains("\"late\": true"));
}
