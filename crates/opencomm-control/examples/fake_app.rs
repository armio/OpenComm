//! The command line and the agent interface of OpenComm with invented audio, for the scripts in
//! `tests/scripts` and for trying an MCP client without a sound card, a model or a window.
//!
//! `OPENCOMM_HOME=/tmp/oc fake_app run --headless`, then `fake_app inject 1 "FOH, sube monitores"`.

#[path = "../tests/support/mod.rs"]
mod support;

use opencomm_control::cli::{self, CliAction, CliContext};
use opencomm_core::paths::AppPaths;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    process::ExitCode,
    sync::Arc,
};

fn main() -> anyhow::Result<ExitCode> {
    let paths = AppPaths::discover()?;
    let inject = paths.run.join("inject.sock");
    let args: Vec<_> = std::env::args_os().collect();
    if let [_, command, channel, text] = args.as_slice()
        && command == "inject"
    {
        let mut stream = UnixStream::connect(&inject)?;
        writeln!(
            stream,
            "{} {}",
            channel.to_string_lossy(),
            text.to_string_lossy()
        )?;
        BufReader::new(stream).read_line(&mut String::new())?;
        return Ok(ExitCode::SUCCESS);
    }
    let context = CliContext {
        paths: paths.clone(),
        devices: Arc::new(support::FakeDevices),
    };
    if let CliAction::Exit(code) = cli::run(args, context) {
        return Ok(code);
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter("info,rmcp=warn")
        .init();
    let app = support::App::full(&paths.config_dir)?;
    std::fs::write(
        paths.run.join("fake_app.pid"),
        std::process::id().to_string(),
    )?;
    let _ = std::fs::remove_file(&inject);
    for stream in UnixListener::bind(&inject)?.incoming() {
        let mut stream = stream?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        if let Some((channel, text)) = line.trim_end().split_once(' ') {
            app.engine.say(support::channel(channel.parse()?), text);
        }
        stream.write_all(b"done\n")?;
    }
    Ok(ExitCode::SUCCESS)
}
