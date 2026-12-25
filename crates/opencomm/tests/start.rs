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
        Self::run(home, &["run", "--headless"], "warn,opencomm=info")
    }

    fn run(home: &Path, args: &[&str], log: &str) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_opencomm"))
            .args(args)
            .env("OPENCOMM_HOME", home)
            .env("RUST_LOG", log)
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

/// The app must transcribe also when nothing can be saved, and save again as soon as it can.
#[test]
fn an_unusable_folder_for_sessions_is_a_problem_and_no_end() {
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join("sessions");
    fs::write(&sessions, "").unwrap();
    let mut app = App::start(home.path());
    let problem = |app: &mut App| {
        if let Some(status) = app.0.as_mut().unwrap().try_wait().unwrap() {
            panic!("the app ended: {status}");
        }
        let status = Command::new(env!("CARGO_BIN_EXE_opencomm"))
            .args(["--json", "status"])
            .env("OPENCOMM_HOME", home.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&status.stdout).into_owned();
        status
            .status
            .success()
            .then(|| text.contains(r#""kind": "log""#) || text.contains(r#""kind":"log""#))
    };
    let mut wait_for = |wanted: bool| {
        let end = Instant::now() + Duration::from_secs(30);
        while problem(&mut app) != Some(wanted) {
            assert!(Instant::now() < end, "the log problem is not {wanted}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    wait_for(true);
    fs::remove_file(&sessions).unwrap();
    wait_for(false);
    assert!(fs::read_dir(&sessions).unwrap().count() > 0);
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

/// The running app hangs. macOS would wait for a tap on the window, so it is not tested there. A user without a terminal must not see an app that does nothing.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_second_start_that_reaches_nobody_tries_to_show_a_window() {
    let home = tempfile::tempdir().unwrap();
    let first = App::start(home.path());
    let socket = AppPaths::under(home.path()).socket_file().unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while !socket.exists() {
        assert!(Instant::now() < end, "it did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let signal = |name: &str| {
        let id = first.0.as_ref().unwrap().id().to_string();
        assert!(
            Command::new("kill")
                .args([name, &id])
                .status()
                .unwrap()
                .success()
        );
    };
    signal("-STOP");
    let second = App::run(
        home.path(),
        &["run"],
        "opencomm=debug,opencomm_platform=debug",
    )
    .end();
    signal("-CONT");
    assert!(!second.status.success());
    // Linux has no such window; the log tells that it was asked for.
    let log = fs::read_to_string(home.path().join("logs/opencomm.log")).unwrap();
    assert!(
        log.contains("no window shows why the app cannot start"),
        "{log}"
    );
}
