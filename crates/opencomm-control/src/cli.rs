//! The command line. See `agent-control.md`, section 7, for the commands.

use opencomm_core::{paths::AppPaths, traits::AudioDevices};
use std::{ffi::OsString, path::PathBuf, process::ExitCode, sync::Arc};

/// Used while the app is closed. The command line never opens an audio stream itself, because macOS
/// would give the microphone permission to the terminal.
pub struct CliContext {
    pub paths: AppPaths,
    pub devices: Arc<dyn AudioDevices>,
}

/// What `main` does next.
#[derive(Debug, PartialEq)]
pub enum CliAction {
    /// The command is done.
    Exit(ExitCode),
    /// Run the app: no command was given, or `run`.
    RunApp(RunOptions),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunOptions {
    /// Without a window.
    pub headless: bool,
    /// Use this WAV file as the input device, looped, in real time.
    pub input_file: Option<PathBuf>,
    /// The UI with invented data and without audio, engine and controller.
    pub demo: bool,
}

/// Parses the arguments (the first one is the program name) and runs the command. Prints to stdout,
/// and errors to stderr. Exit codes: 0 done, 1 error, 2 wrong usage, 3 the app is not running,
/// 4 invalid configuration.
pub fn run(_args: Vec<OsString>, _context: CliContext) -> CliAction {
    unimplemented!("opencomm-control, phase 2")
}
