//! Starts the real program without a window and checks how it ends.
#![cfg(unix)]

use opencomm_core::paths::AppPaths;
use std::{
    fs,
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

struct App(Option<Child>);

impl App {
    fn start(home: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_opencomm"))
            .args(["run", "--headless"])
            .env("OPENCOMM_HOME", home)
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self(Some(child))
    }

    /// Waits for the end, which must come by itself.
    fn end(mut self) -> Output {
        let end = Instant::now() + Duration::from_secs(20);
        let child = self.0.as_mut().unwrap();
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "it still runs");
            std::thread::sleep(Duration::from_millis(50));
        }
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn a_start_that_fails_says_why_and_writes_it_down() {
    let home = tempfile::tempdir().unwrap();
    // A file where a folder has to be. It also stops a user who may write everywhere.
    let models = home.path().join("models");
    fs::write(&models, "").unwrap();
    let output = App::start(home.path()).end();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log = fs::read_to_string(home.path().join("logs/opencomm.log")).unwrap();
    for text in [&*stderr, &*log] {
        assert!(text.contains(&*models.to_string_lossy()), "{text}");
    }
}

#[test]
fn a_home_that_cannot_exist_still_gives_a_message() {
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join("file");
    fs::write(&home, "").unwrap();
    let output = App::start(&home).end();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&*home.to_string_lossy()), "{stderr}");
}

/// The terminal closes: the session has to end like with every other way to quit.
#[test]
fn a_closed_terminal_ends_the_app_in_order() {
    let home = tempfile::tempdir().unwrap();
    let app = App::start(home.path());
    let socket = AppPaths::under(home.path()).socket_file().unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while !socket.exists() {
        assert!(Instant::now() < end, "it did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The signals are handled before the core starts, but the socket is older than both.
    std::thread::sleep(Duration::from_millis(1000));
    let id = app.0.as_ref().unwrap().id();
    let sent = Command::new("kill")
        .args(["-HUP", &id.to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let output = app.end();
    assert!(output.status.success(), "{output:?}");
}
