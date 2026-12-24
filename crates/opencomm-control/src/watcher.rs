//! Hot reload of `config.toml`.

use crate::ControllerHandle;
use notify::{RecursiveMode, Watcher};
use opencomm_core::{api::Request, paths::AppPaths};
use std::{
    path::Path,
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const QUIET: Duration = Duration::from_millis(150);
/// A program that writes all the time must not delay the reload for ever.
const MAX_DELAY: Duration = Duration::from_secs(1);
const CHECK_INTERVAL: Duration = Duration::from_secs(2);

enum Signal {
    Changed,
    Stop,
}

/// Watches the folder, because editors replace the file; waits 150 ms for more changes; and compares
/// the content every 2 s, in case the system reported nothing. Dropping it stops the thread.
pub struct ConfigWatcher {
    signals: Sender<Signal>,
    thread: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    /// When the folder cannot be watched, only the check every 2 s remains.
    pub fn spawn(handle: ControllerHandle, paths: &AppPaths) -> std::io::Result<Self> {
        let (signals, received) = channel();
        let (events, paths) = (signals.clone(), paths.clone());
        let thread = std::thread::Builder::new()
            .name("config-watch".into())
            .spawn(move || {
                let _native = watch(&paths, events)
                    .inspect_err(|e| tracing::warn!("only checking config.toml every 2 s: {e}"));
                run(&handle, &paths.config_file(), &received);
            })?;
        Ok(Self {
            signals,
            thread: Some(thread),
        })
    }
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        let _ = self.signals.send(Signal::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch(paths: &AppPaths, events: Sender<Signal>) -> notify::Result<impl Watcher + use<>> {
    let file = paths.config_file();
    let name = file.file_name().map(ToOwned::to_owned);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // Compares names, not paths: macOS reports the canonical path (/private/var/...).
        let relevant = event.is_ok_and(|e| {
            e.need_rescan()
                || (!e.kind.is_access() && e.paths.iter().any(|p| p.file_name() == name.as_deref()))
        });
        if relevant {
            let _ = events.send(Signal::Changed);
        }
    })?;
    watcher.watch(&paths.config_dir, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

fn run(handle: &ControllerHandle, file: &Path, signals: &Receiver<Signal>) {
    // The controller read the file a moment ago, but it may have changed since. One reload too many
    // does nothing, so the first check always asks for one.
    let mut seen = None;
    let mut first = true;
    loop {
        if !first {
            match signals.recv_timeout(CHECK_INTERVAL) {
                Ok(Signal::Changed) => {
                    let start = Instant::now();
                    while start.elapsed() < MAX_DELAY {
                        match signals.recv_timeout(QUIET) {
                            Ok(Signal::Changed) => {}
                            Ok(Signal::Stop) => return,
                            Err(_) => break,
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        // A few kilobytes. This also covers a link to a file in another folder.
        let now = std::fs::read(file).ok();
        // The app's own writes also come here; the store recognizes them.
        if (first || now != seen) && handle.try_request(Request::ReloadConfig).is_ok() {
            seen = now;
        }
        first = false;
    }
}
