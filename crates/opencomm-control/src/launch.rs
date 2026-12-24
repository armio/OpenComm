//! Starts the app from the command line or from the MCP bridge.

use crate::client::{Client, socket_path};
use opencomm_core::{
    api::{ApiError, ErrorCode},
    paths::{AppPaths, HOME_ENV},
};
use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const START_TIMEOUT: Duration = Duration::from_secs(15);

/// `true` when this call started it. Blocks until the app answers.
pub fn launch(paths: &AppPaths) -> Result<bool, ApiError> {
    socket_path(paths)?;
    if Client::connect(paths).is_ok() {
        return Ok(false);
    }
    let failed = |reason: String| {
        ApiError::new(
            ErrorCode::Io,
            format!("the app cannot be started: {reason}"),
        )
        .hint("ask the user to open OpenComm")
    };
    let executable = std::env::current_exe().map_err(|e| failed(e.to_string()))?;
    // Standard output can belong to the MCP protocol, so the app must not inherit it.
    let mut child = command(&executable)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| failed(e.to_string()))?;
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        if Client::connect(paths).is_ok() {
            // The bridge can outlive the app, which must not stay behind as a zombie process.
            let _ = std::thread::Builder::new().spawn(move || child.wait());
            return Ok(true);
        }
        // On a Mac `open` ends at once with success.
        if let Ok(Some(status)) = child.try_wait()
            && !status.success()
        {
            return Err(failed(status.to_string()));
        }
    }
    Err(ApiError::new(
        ErrorCode::Timeout,
        format!(
            "the app did not answer within {} s",
            START_TIMEOUT.as_secs()
        ),
    ))
}

/// Through Launch Services, so that macOS asks for the microphone permission for OpenComm and not
/// for the terminal or the agent. `-g` leaves the focus with the mixing software.
#[cfg(target_os = "macos")]
fn command(executable: &Path) -> Command {
    let mut command = Command::new("/usr/bin/open");
    command.arg("-g");
    if let Some(home) = std::env::var_os(HOME_ENV) {
        let mut variable = std::ffi::OsString::from(HOME_ENV);
        variable.push("=");
        variable.push(std::path::absolute(&home).unwrap_or_else(|_| home.into()));
        command.arg("--env").arg(variable);
    }
    let bundle = executable
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"));
    match bundle {
        Some(bundle) => command.arg(bundle),
        None => command.args(["-b", opencomm_core::BUNDLE_ID]),
    };
    command
}

#[cfg(not(target_os = "macos"))]
fn command(executable: &Path) -> Command {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(executable);
    command.arg("run");
    let has_display = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()));
    if !has_display {
        command.arg("--headless");
    }
    // HOME_ENV is inherited. The new group keeps Ctrl-C in the terminal away from the app.
    let _ = HOME_ENV;
    command.process_group(0);
    command
}
