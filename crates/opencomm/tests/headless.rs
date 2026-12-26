//! The real app, without its window, on a recorded session with the default model.
//!
//! Needs `OPENCOMM_TEST_CORPUS` and `OPENCOMM_TEST_MODELS` and takes as long as the recording, 40 s.
//! `scripts/e2e.py` measures all sessions and models.
#[path = "../../opencomm-stt/tests/common/mod.rs"]
mod common;

use opencomm_control::Client;
use opencomm_core::{
    DEFAULT_MODEL_ID,
    api::{Request, Response, TranscriptQuery},
    model::{Message, MessageKind},
    paths::AppPaths,
    status::{CaptureState, Status},
};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);

struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn folder(variable: &str) -> Option<PathBuf> {
    let folder = std::env::var_os(variable).map(PathBuf::from);
    if folder.is_none() {
        println!("skipped: {variable} is not set");
    }
    folder
}

fn wait_for(paths: &AppPaths, what: &str, seconds: u64, done: impl Fn(&Status) -> bool) {
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut last = String::new();
    while Instant::now() < end {
        // The app needs a moment before it listens.
        match Client::connect(paths).and_then(|mut c| c.call(&Request::GetStatus, TIMEOUT)) {
            Ok(Response::Status(status)) if done(&status) => return,
            answer => last = format!("{answer:?}"),
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    panic!("no {what} after {seconds} s: {last}");
}

/// Waits until the last utterance, which leaves the queue before the model is done with it.
fn speech(paths: &AppPaths) -> Vec<Message> {
    let mut before = 0;
    for _ in 0..30 {
        let query = Request::GetTranscript(TranscriptQuery::default());
        let answer = Client::connect(paths).unwrap().call(&query, TIMEOUT);
        let Ok(Response::Transcript(mut reply)) = answer else {
            panic!("no transcript: {answer:?}");
        };
        reply.messages.retain(|m| m.kind == MessageKind::Speech);
        if before > 0 && reply.messages.len() == before {
            return reply.messages;
        }
        before = reply.messages.len();
        std::thread::sleep(Duration::from_secs(5));
    }
    panic!("no messages");
}

#[test]
fn a_recorded_session_becomes_a_transcript() {
    let (Some(corpus), Some(models)) = (
        folder("OPENCOMM_TEST_CORPUS"),
        folder("OPENCOMM_TEST_MODELS"),
    ) else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(home.path());
    paths.create().unwrap();
    let entry = opencomm_stt::registry::find(DEFAULT_MODEL_ID).unwrap();
    let model = models.join(entry.file);
    assert!(
        model.exists(),
        "OPENCOMM_TEST_MODELS is set, but there is no model file {}",
        model.display()
    );
    std::os::unix::fs::symlink(model, paths.models.join(entry.file)).unwrap();
    std::fs::write(
        paths.config_file(),
        "[mcp]\nenabled = false\n\
         [[channels]]\nindex = 1\nname = \"Director\"\n\
         [[channels]]\nindex = 2\nname = \"Silent\"\n",
    )
    .unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_opencomm"))
        .args(["run", "--headless", "--once", "--input-file"])
        .arg(corpus.join("session_2ch_44k1.wav"))
        .env("OPENCOMM_HOME", home.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut app = App(child);
    wait_for(&paths, "capture", 120, |s| {
        s.capture.state == CaptureState::Running
    });
    wait_for(&paths, "end of the recording", 120, |s| {
        s.capture.state == CaptureState::Stopped && s.queue.depth == 0
    });

    let messages = speech(&paths);
    for message in &messages {
        println!("{:?} ms: {}", message.latency_ms, message.text);
        assert_eq!(message.sender, "Director");
    }
    let text: Vec<_> = messages.iter().map(|m| m.text.as_str()).collect();
    let heard = common::canon(&text.join(" "), true);
    let said = "House lights to half. Standby curtain. Sube el monitor del cantante, por favor. \
        Copy, sube el monitor y avísale a FOH. Audio, we have an RF dropout on wireless dos. \
        Sonido, baja un poco la música, que no se entiende al presentador.";
    let said = common::canon(said, true);
    let errors = common::edits(&said, &heard);
    println!("{errors} of {} words are wrong", said.len());
    assert!(errors * 5 <= said.len(), "{heard:?}");
    let alerts = |word: &str| {
        let hits = messages.iter().flat_map(|m| &m.keywords);
        hits.filter(|hit| hit.keyword == word).count()
    };
    assert_eq!((alerts("audio"), alerts("sonido")), (1, 1));

    let process = libc::pid_t::try_from(app.0.id()).unwrap();
    // SAFETY: sends a signal to a child that is not waited for yet, so its id is still valid.
    assert_eq!(unsafe { libc::kill(process, libc::SIGTERM) }, 0);
    let end = Instant::now() + Duration::from_secs(5);
    let exit = loop {
        if let Some(exit) = app.0.try_wait().unwrap() {
            break exit;
        }
        assert!(Instant::now() < end, "the app does not stop");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(exit.success(), "{exit}");
    let logs = std::fs::read_dir(&paths.sessions).unwrap();
    assert_eq!(logs.count(), 2, "one session as JSON lines and as text");
}
