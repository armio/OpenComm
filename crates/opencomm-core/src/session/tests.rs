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
        .unwrap()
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
    assert_eq!(query(&log, since(9, 3)).next_since_id, 9);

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

    for (id, text) in [(2, "two"), (3, "three")] {
        let appended = log.append(speech(1, "SM", text, id));
        assert_eq!(appended.message.id, id as u64);
        assert!(matches!(appended.saved, Err(SessionLogError::Io { .. })));
    }
    assert_eq!(log.recent().len(), 3);
    assert!(log.set_flagged(2, true).unwrap().flagged);
    let session = log.current().id.clone();
    assert!(log.start_session(None, at(4)).is_err());
    assert_eq!(log.current().id, session);

    fs::remove_dir(&path).unwrap();
    fs::rename(&aside, &path).unwrap();
    add(&mut log, "four", 5);
    let log = home.open(6);
    assert_eq!(
        ids(log.recent().iter().cloned().collect::<Vec<_>>().as_slice()),
        [1, 2, 3, 4]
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
    fs::create_dir(home.file(&log, "txt")).unwrap();
    assert!(log.append(speech(1, "SM", "one", 1)).saved.is_err());
    assert!(log.unsaved.is_empty());
    assert_eq!(home.open(2).recent().len(), 1);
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
            .format("%Y-%m-%d %H:%M:%S")
    };
    assert_eq!(
        export(&log, ExportFormat::Csv),
        format!(
            "\u{feff}id,time,channel,sender,kind,language,text,duration_ms,keywords,flagged,unclear\r\n\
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
    assert!(txt.starts_with(&format!("{}\n{}\n\n", log.current().title, time(0))));
    assert!(
        txt.contains(&format!("{}  * Ana: Señal\n", time(-5))),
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
