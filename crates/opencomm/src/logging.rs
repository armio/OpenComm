//! The diagnostic log: `logs/opencomm.log` and standard error. It never contains what people said.

use opencomm_core::paths::AppPaths;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Write},
    path::PathBuf,
    sync::Mutex,
};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt as _, util::SubscriberInitExt as _};

/// At this size the file becomes `opencomm.old.log` and a new one begins, so an app that runs for
/// weeks cannot fill the disk.
const MAX_BYTES: u64 = 5_000_000;

fn filter() -> EnvFilter {
    // Third-party crates write hundreds of lines at the info level.
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,opencomm=info"))
}

pub fn to_stderr() {
    let _ = fmt()
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .with_env_filter(filter())
        .try_init();
}

/// The file has the time in UTC, like the session files.
pub fn to_file(paths: &AppPaths) {
    // The folder is missing when the start failed at an earlier one.
    let file = fs::create_dir_all(&paths.logs)
        .and_then(|()| LogFile::open(paths.logs.join("opencomm.log")));
    let file = match file {
        Ok(file) => file,
        Err(error) => {
            to_stderr();
            tracing::error!("no log file: {error}");
            return;
        }
    };
    let _ = tracing_subscriber::registry()
        .with(filter())
        .with(
            fmt::layer()
                .with_writer(io::stderr)
                .with_ansi(io::stderr().is_terminal()),
        )
        .with(fmt::layer().with_ansi(false).with_writer(Mutex::new(file)))
        .try_init();
}

/// Writes the place of a panic to the log, then does what happened before.
pub fn log_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let thread = std::thread::current();
        let place = panic.location().map(ToString::to_string);
        tracing::error!(
            "panic in the thread {} at {}: {}",
            thread.name().unwrap_or("without a name"),
            place.as_deref().unwrap_or("an unknown place"),
            without_quotes(panic.payload_as_str().unwrap_or("no text")),
        );
        before(panic);
    }));
}

/// The text of a panic up to the first quotation. The quoted part could be what somebody said, which
/// must never reach this log.
fn without_quotes(text: &str) -> &str {
    text.split(['`', '"']).next().unwrap_or_default().trim_end()
}

struct LogFile {
    path: PathBuf,
    file: File,
    bytes: u64,
}

impl LogFile {
    fn open(path: PathBuf) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes = file.metadata()?.len();
        Ok(Self { path, file, bytes })
    }
}

impl Write for LogFile {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        if self.bytes >= MAX_BYTES {
            fs::rename(&self.path, self.path.with_extension("old.log"))?;
            *self = Self::open(self.path.clone())?;
        }
        let written = self.file.write(line)?;
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_never_quotes_what_was_said() {
        let text = "start byte index 2 is not a char boundary; it is inside 'ñ' of `Señal`";
        assert!(!without_quotes(text).contains("Señal"));
        let text = r#"called `Result::unwrap()` on an `Err` value: "Sonido""#;
        assert!(!without_quotes(text).contains("Sonido"));
        assert_eq!(without_quotes("no channels"), "no channels");
    }

    #[test]
    fn a_full_log_file_moves_aside() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("opencomm.log");
        fs::write(&path, "old\n").unwrap();
        let mut log = LogFile::open(path.clone()).unwrap();
        log.write_all(b"more\n").unwrap();
        log.bytes = MAX_BYTES;
        log.write_all(b"new\n").unwrap();
        let old = fs::read_to_string(folder.path().join("opencomm.old.log")).unwrap();
        assert_eq!(old, "old\nmore\n");
        assert_eq!(fs::read_to_string(path).unwrap(), "new\n");
    }
}
