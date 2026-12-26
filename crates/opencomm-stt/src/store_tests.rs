use super::*;
use opencomm_core::api::{ApiError, ErrorCode};
use std::{
    io::{BufRead, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc::{Receiver, channel},
};

const WAIT: Duration = Duration::from_secs(20);

fn body() -> Vec<u8> {
    let mut body = b"GGUF".to_vec();
    body.extend((0..700_000u32).map(|i| (i % 251) as u8));
    body
}

/// What the server does with one connection.
#[derive(Clone, Copy)]
enum Reply {
    Full,
    /// Closes the connection after this many bytes.
    Cut(usize),
    /// Sends the file in small blocks, in about 7 s.
    Slow,
    Status(&'static str),
    /// Answers 200 and the whole file, also to a Range request.
    NoRange,
    Page,
    /// 200 without a length, as from a filtering proxy.
    EndlessPage,
    Wrong,
}

/// Handles one connection after the other and gives the `Range` start of each request.
fn serve(replies: Vec<Reply>) -> (String, Receiver<Option<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (seen, requests) = channel();
    std::thread::spawn(move || {
        for reply in replies {
            let (stream, _) = listener.accept().unwrap();
            let from = range(&stream);
            seen.send(from).ok();
            // The client may close at any time.
            respond(stream, reply, from).ok();
        }
    });
    (url, requests)
}

fn range(stream: &TcpStream) -> Option<usize> {
    let lines = BufReader::new(stream).lines().map_while(Result::ok);
    let head: Vec<_> = lines
        .take_while(|l| !l.is_empty())
        .map(|l| l.to_lowercase())
        .collect();
    let range = head.iter().find_map(|l| l.strip_prefix("range: bytes="))?;
    range.trim_end_matches('-').parse().ok()
}

fn respond(mut stream: TcpStream, reply: Reply, from: Option<usize>) -> io::Result<()> {
    let mut body = body();
    let from = match reply {
        Reply::NoRange => None,
        Reply::Wrong => {
            body.iter_mut().skip(4).for_each(|b| *b ^= 1);
            from
        }
        _ => from,
    };
    match reply {
        Reply::Status(status) => {
            return write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        Reply::Page => {
            return write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nlogin"
            );
        }
        Reply::EndlessPage => {
            return write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n<html>blocked</html>"
            );
        }
        _ => {}
    }
    match from {
        Some(from) => write!(
            stream,
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{}/{}\r\n",
            body.len() - 1,
            body.len()
        )?,
        None => write!(stream, "HTTP/1.1 200 OK\r\n")?,
    }
    let part = &body[from.unwrap_or(0)..];
    write!(
        stream,
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        part.len()
    )?;
    let limit = match reply {
        Reply::Cut(n) => n.min(part.len()),
        _ => part.len(),
    };
    if let Reply::Slow = reply {
        for block in part.chunks(10_000) {
            stream.write_all(block)?;
            std::thread::sleep(Duration::from_millis(100));
        }
        return Ok(());
    }
    stream.write_all(&part[..limit])?;
    Ok(())
}

fn registry() -> &'static [RegistryEntry] {
    let body = body();
    let sha256 = hex(&Sha256::digest(&body)).leak();
    vec![RegistryEntry {
        id: "test",
        file: "test-model.gguf",
        size_bytes: body.len() as u64,
        sha256,
        ..REGISTRY[0]
    }]
    .leak()
}

struct Fixture {
    store: ModelStore,
    events: Receiver<ModelEvent>,
    requests: Receiver<Option<usize>>,
    dir: tempfile::TempDir,
}

fn quick() -> RetryPolicy {
    RetryPolicy {
        pauses: vec![Duration::from_millis(5); 3],
        quiet: 1,
        second: Duration::from_millis(5),
        ..RetryPolicy::default()
    }
}

fn never() -> RetryPolicy {
    RetryPolicy {
        pauses: Vec::new(),
        ..RetryPolicy::default()
    }
}

fn store_in(dir: &Path, hub: &str, retry: RetryPolicy) -> (ModelStore, Receiver<ModelEvent>) {
    store_with_space(dir, hub, retry, |_| None)
}

fn store_with_space(
    dir: &Path,
    hub: &str,
    retry: RetryPolicy,
    free_space: fn(&Path) -> Option<u64>,
) -> (ModelStore, Receiver<ModelEvent>) {
    let (sender, events) = channel();
    let sender = Mutex::new(sender);
    let sink: EventSink<ModelEvent> = Arc::new(move |event| {
        sender.lock().unwrap().send(event).ok();
    });
    let store = ModelStore::with(
        dir.join("models"),
        sink,
        hub.into(),
        registry(),
        retry,
        free_space,
    );
    (store, events)
}

fn fixture(replies: Vec<Reply>, retry: RetryPolicy) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let (url, requests) = serve(replies);
    let (store, events) = store_in(dir.path(), &url, retry);
    Fixture {
        store,
        events,
        requests,
        dir,
    }
}

impl Fixture {
    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("models").join(name)
    }
    fn next(&self) -> ModelEvent {
        next(&self.events)
    }
    fn failure(&self) -> ApiError {
        match self.next() {
            ModelEvent::Failed { error, .. } => error,
            other => panic!("expected Failed, got {other:?}"),
        }
    }
    fn assert_downloaded(&self) {
        assert_eq!(self.next(), ModelEvent::Downloaded { id: "test".into() });
        let path = self.store.ready_path("test").unwrap().expect("ready");
        assert_eq!(path, self.file("test-model.gguf"));
        assert_eq!(fs::read(path).unwrap(), body());
        assert!(!self.file("test-model.gguf.part").exists());
        assert_eq!(self.store.list()[0].state, ModelState::Downloaded);
    }
}

/// The next event that is not `Progress`.
fn next(events: &Receiver<ModelEvent>) -> ModelEvent {
    loop {
        match events.recv_timeout(WAIT).expect("an event") {
            ModelEvent::Progress {
                done_bytes,
                total_bytes,
                ..
            } => assert!(done_bytes <= total_bytes),
            event => return event,
        }
    }
}

#[test]
fn downloads_and_lists() {
    let f = fixture(vec![Reply::Full], never());
    let info = &f.store.list()[0];
    assert_eq!(
        (info.state, info.progress),
        (ModelState::NotDownloaded, None)
    );
    assert_eq!(f.store.ready_path("test").unwrap(), None);
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
    // A complete model is reported again without a request.
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
    assert_eq!(f.requests.try_iter().count(), 1);
}

#[test]
fn unknown_ids_are_refused() {
    let f = fixture(vec![], never());
    for id in ["nope", "", "../test", "/etc/passwd"] {
        let unknown = ModelError::Unknown(id.into());
        assert_eq!(f.store.start_download(id), Err(unknown.clone()));
        assert_eq!(f.store.cancel_download(id), Err(unknown.clone()));
        assert_eq!(f.store.ready_path(id), Err(unknown));
    }
    assert_eq!(f.store.cancel_download("test"), Ok(()));
}

#[test]
fn a_cut_connection_resumes_by_itself() {
    let f = fixture(vec![Reply::Cut(300_000), Reply::Full], quick());
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
    assert_eq!(f.requests.recv().unwrap(), None);
    assert_eq!(f.requests.recv().unwrap(), Some(300_000));
}

#[test]
fn a_new_start_of_the_app_resumes() {
    let f = fixture(vec![Reply::Cut(300_000)], never());
    f.store.start_download("test").unwrap();
    assert_eq!(f.failure().code, ErrorCode::DownloadFailed);
    let info = &f.store.list()[0];
    assert_eq!(info.state, ModelState::Failed);
    assert!(info.error.is_some() && info.progress.is_some_and(|p| (0.4..0.5).contains(&p)));

    let (url, requests) = serve(vec![Reply::Full]);
    let (store, events) = store_in(f.dir.path(), &url, never());
    let info = &store.list()[0];
    assert_eq!(info.state, ModelState::NotDownloaded);
    assert!(info.progress.is_some());
    store.start_download("test").unwrap();
    assert_eq!(next(&events), ModelEvent::Downloaded { id: "test".into() });
    assert_eq!(requests.recv().unwrap(), Some(300_000));
    assert_eq!(fs::read(f.file("test-model.gguf")).unwrap(), body());
}

#[test]
fn a_server_without_ranges_starts_again() {
    let f = fixture(vec![Reply::Cut(300_000), Reply::NoRange], quick());
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
}

#[test]
fn a_page_without_a_length_does_not_cost_the_partial_file() {
    let f = fixture(
        vec![Reply::Cut(600_000), Reply::EndlessPage, Reply::Full],
        quick(),
    );
    f.store.start_download("test").unwrap();
    assert!(f.failure().message.contains("something else"));
    f.assert_downloaded();
    let requests: Vec<_> = f.requests.try_iter().collect();
    assert_eq!(requests, [None, Some(600_000), Some(600_000)]);
}

#[test]
fn a_download_that_does_not_fit_is_refused_before_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    let (url, requests) = serve(vec![Reply::Full]);
    // The file has 700,004 bytes.
    let (store, events) =
        store_with_space(dir.path(), &url, quick(), |_| Some(DISK_RESERVE + 700_003));
    store.start_download("test").unwrap();
    let ModelEvent::Failed { error, .. } = next(&events) else {
        panic!("not refused");
    };
    assert!(error.message.contains("not enough space"), "{error:?}");
    assert!(events.recv_timeout(Duration::from_millis(100)).is_err());
    assert_eq!(requests.try_iter().count(), 0);
}

#[test]
fn a_disk_that_fills_up_during_the_download_gets_space_back() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let dir = tempfile::tempdir().unwrap();
    let (url, _requests) = serve(vec![Reply::Slow]);
    let (store, events) = store_with_space(dir.path(), &url, quick(), |_| {
        Some(if ASKED.fetch_add(1, Relaxed) < 3 {
            2 * DISK_RESERVE
        } else {
            1_000_000
        })
    });
    store.start_download("test").unwrap();
    let ModelEvent::Failed { error, .. } = next(&events) else {
        panic!("not stopped");
    };
    assert!(error.message.contains("not enough space"), "{error:?}");
    let part = dir.path().join("models/test-model.gguf.part");
    assert_eq!(fs::metadata(part).unwrap().len(), 0);
}

#[test]
fn failures_are_reported_and_retried_a_limited_number_of_times() {
    let f = fixture(vec![Reply::Status("502 Bad Gateway"); 9], quick());
    f.store.start_download("test").unwrap();
    // One quiet retry, two reported ones, then the end.
    for _ in 0..3 {
        let error = f.failure();
        assert!(error.message.contains("502"), "{error:?}");
    }
    assert!(f.events.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(f.requests.try_iter().count(), 4);
    let state = f.store.file_state("test").unwrap();
    assert!(matches!(state, FileState::Failed { retry_in: None, .. }));
}

#[test]
fn a_wrong_answer_is_not_retried() {
    for reply in [Reply::Status("404 Not Found"), Reply::Page] {
        let f = fixture(vec![reply; 3], quick());
        f.store.start_download("test").unwrap();
        assert_eq!(f.failure().code, ErrorCode::DownloadFailed);
        assert!(f.events.recv_timeout(Duration::from_millis(100)).is_err());
        assert_eq!(f.requests.try_iter().count(), 1);
        assert!(!f.file("test-model.gguf.part").exists());
    }
}

#[test]
fn a_wrong_hash_deletes_the_file() {
    let f = fixture(vec![Reply::Wrong; 3], quick());
    f.store.start_download("test").unwrap();
    assert!(f.failure().message.contains("damaged"));
    assert!(!f.file("test-model.gguf").exists() && !f.file("test-model.gguf.part").exists());
    assert_eq!(f.store.ready_path("test").unwrap(), None);
    assert_eq!(f.requests.try_iter().count(), 1);
}

#[test]
fn a_damaged_partial_file_costs_one_restart() {
    let f = fixture(vec![Reply::Full, Reply::Full], quick());
    fs::create_dir_all(f.dir.path().join("models")).unwrap();
    fs::write(f.file("test-model.gguf.part"), [9; 1000]).unwrap();
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
    let requests: Vec<_> = f.requests.try_iter().collect();
    assert_eq!(requests, [Some(1000), None]);
}

#[test]
fn a_rate_limit_is_reported_and_waited_for() {
    const LIMIT: &str = "429 Too Many Requests\r\nRetry-After: 40";
    let f = fixture(vec![Reply::Status(LIMIT), Reply::Full], quick());
    f.store.start_download("test").unwrap();
    assert_eq!(f.failure().code, ErrorCode::RateLimited);
    // 40 test seconds are 200 ms: a click in between must not reach the server.
    assert!(matches!(
        f.store.start_download("test"),
        Err(ModelError::RateLimited { .. })
    ));
    assert_eq!(f.store.list()[0].state, ModelState::Failed);
    assert_eq!(f.requests.try_iter().count(), 1);
    f.assert_downloaded();
}

#[test]
fn a_long_rate_limit_is_left_to_the_user() {
    const LIMIT: &str = "429 Too Many Requests\r\nRetry-After: 9999";
    let f = fixture(vec![Reply::Status(LIMIT); 2], RetryPolicy::default());
    f.store.start_download("test").unwrap();
    let error = f.failure();
    assert!(error.message.contains("9999"), "{error:?}");
    assert!(matches!(
        f.store.start_download("test"),
        Err(ModelError::RateLimited { retry_after_s }) if retry_after_s > 9000
    ));
    assert_eq!(f.requests.try_iter().count(), 1);
}

#[test]
fn cancel_keeps_the_partial_file() {
    let f = fixture(vec![Reply::Cut(300_000), Reply::Full], {
        RetryPolicy {
            pauses: vec![WAIT * 10],
            quiet: 0,
            ..RetryPolicy::default()
        }
    });
    f.store.start_download("test").unwrap();
    f.failure();
    f.store.cancel_download("test").unwrap();
    assert_eq!(f.next(), ModelEvent::Cancelled { id: "test".into() });
    let state = f.store.file_state("test").unwrap();
    let partial_bytes = 300_000;
    assert_eq!(state, FileState::Missing { partial_bytes });
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
}

#[test]
fn cancel_stops_a_running_transfer() {
    let f = fixture(vec![Reply::Slow, Reply::Full], never());
    f.store.start_download("test").unwrap();
    wait_for_data(&f);
    f.store.cancel_download("test").unwrap();
    assert_eq!(f.next(), ModelEvent::Cancelled { id: "test".into() });
    assert!(fs::metadata(f.file("test-model.gguf.part")).unwrap().len() < body().len() as u64);
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
}

#[test]
fn a_start_right_after_cancel_goes_on() {
    let f = fixture(vec![Reply::Slow], never());
    f.store.start_download("test").unwrap();
    wait_for_data(&f);
    f.store.cancel_download("test").unwrap();
    f.store.start_download("test").unwrap();
    // Usually the thread did not notice. If it did, the second start has its own thread.
    let state = f.store.file_state("test").unwrap();
    assert!(matches!(
        state,
        FileState::Downloading { .. } | FileState::Verifying
    ));
}

fn wait_for_data(f: &Fixture) {
    while !matches!(
        f.events.recv_timeout(WAIT).unwrap(),
        ModelEvent::Progress {
            done_bytes: 1..,
            ..
        }
    ) {}
}

#[test]
fn a_start_while_waiting_tries_at_once() {
    let f = fixture(vec![Reply::Cut(300_000), Reply::Full], {
        RetryPolicy {
            pauses: vec![WAIT * 10],
            quiet: 0,
            ..RetryPolicy::default()
        }
    });
    f.store.start_download("test").unwrap();
    f.failure();
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
}

#[test]
fn a_copied_file_is_checked_once() {
    let f = fixture(vec![], never());
    fs::create_dir_all(f.dir.path().join("models")).unwrap();
    fs::write(f.file("test-model.gguf"), body()).unwrap();
    assert_eq!(f.store.ready_path("test").unwrap(), None);
    f.assert_downloaded();

    // The next start knows the file.
    let (store, events) = store_in(f.dir.path(), "http://127.0.0.1:9", never());
    assert!(store.ready_path("test").unwrap().is_some());
    assert!(events.try_recv().is_err());

    // Another file with the same size is checked again.
    let mut other = body();
    other[5000] ^= 1;
    fs::write(f.file("test-model.gguf"), other).unwrap();
    assert_eq!(store.ready_path("test").unwrap(), None);
    assert!(matches!(next(&events), ModelEvent::Failed { .. }));
    let info = &store.list()[0];
    assert_eq!(info.state, ModelState::Failed);
    assert!(info.error.as_ref().unwrap().contains("damaged"));
    assert_eq!(store.ready_path("test").unwrap(), None);
}

#[test]
fn a_damaged_copied_file_is_replaced_by_a_download() {
    let f = fixture(vec![Reply::Full], never());
    fs::create_dir_all(f.dir.path().join("models")).unwrap();
    fs::write(f.file("test-model.gguf"), vec![0; body().len()]).unwrap();
    f.store.start_download("test").unwrap();
    f.failure();
    f.store.start_download("test").unwrap();
    f.assert_downloaded();
}

#[test]
fn a_half_copied_file_is_not_ready() {
    let f = fixture(vec![], never());
    fs::create_dir_all(f.dir.path().join("models")).unwrap();
    fs::write(f.file("test-model.gguf"), &body()[..1000]).unwrap();
    assert_eq!(f.store.ready_path("test").unwrap(), None);
    assert_eq!(f.store.list()[0].state, ModelState::NotDownloaded);
}

#[test]
fn other_gguf_files_are_listed() {
    let f = fixture(vec![], never());
    let dir = f.dir.path().join("models");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("My model.gguf"), b"GGUF and more").unwrap();
    fs::write(dir.join("._My model.gguf"), b"GGUF and more").unwrap();
    fs::write(dir.join("page.gguf"), b"<html>").unwrap();
    fs::write(dir.join("notes.txt"), b"GGUF").unwrap();
    let list = f.store.list();
    let ids: Vec<_> = list.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["test", "My model"]);
    assert_eq!(list[1].state, ModelState::Downloaded);
    let path = f.store.ready_path("My model").unwrap();
    assert_eq!(path, Some(dir.join("My model.gguf")));
    f.store.start_download("My model").unwrap();
    assert!(matches!(f.next(), ModelEvent::Downloaded { id } if id == "My model"));
}

#[test]
fn exactly_one_model_is_recommended() {
    let dir = tempfile::tempdir().unwrap();
    let store = ModelStore::new(dir.path().join("models"), Arc::new(|_| {}));
    let list = store.list();
    assert_eq!(list.len(), REGISTRY.len());
    assert_eq!(list.iter().filter(|m| m.recommended).count(), 1);
    assert_eq!(list.iter().filter(|m| m.is_default).count(), 1);
}

/// The real server: a continued download of the smallest model. Needs the file in
/// `OPENCOMM_TEST_MODELS` and downloads its last 2 MB.
#[test]
#[ignore = "uses the internet"]
fn hugging_face_continues_a_download() {
    let Some(models) = std::env::var_os("OPENCOMM_TEST_MODELS").map(PathBuf::from) else {
        eprintln!("skipped: OPENCOMM_TEST_MODELS is not set");
        return;
    };
    let entry = registry::find("cohere-nano").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join(format!("{}.part", entry.file));
    let have = entry.size_bytes - (2 << 20);
    let mut source = File::open(models.join(entry.file)).unwrap().take(have);
    io::copy(&mut source, &mut File::create(part).unwrap()).unwrap();

    let (sender, events) = channel();
    let sender = Mutex::new(sender);
    let sink: EventSink<ModelEvent> = Arc::new(move |event| {
        sender.lock().unwrap().send(event).ok();
    });
    let store = ModelStore::new(dir.path().into(), sink);
    store.start_download(entry.id).unwrap();
    loop {
        match events.recv_timeout(WAIT * 6).unwrap() {
            // The first report shows that the partial file was used.
            ModelEvent::Progress { done_bytes, .. } => assert!(done_bytes >= have),
            event => {
                break assert_eq!(
                    event,
                    ModelEvent::Downloaded {
                        id: entry.id.into()
                    }
                );
            }
        }
    }
    assert!(store.ready_path(entry.id).unwrap().is_some());
}
