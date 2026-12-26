//! Model files and downloads.

use crate::{
    disk,
    engine::is_gguf,
    memory,
    registry::{self, HUB, REGISTRY, RegistryEntry},
};
use opencomm_core::{
    APP_VERSION, DEFAULT_MODEL_ID,
    api::ModelInfo,
    events::{EventSink, ModelEvent},
    status::ModelState,
    traits::{ModelCatalog, ModelError},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant, UNIX_EPOCH},
};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
const DEFAULT_RETRY_AFTER_S: u64 = 60;
/// Stays free on the disk. The session log is on the same one, and the show goes on.
const DISK_RESERVE: u64 = 500_000_000;

/// Files in the models folder.
///
/// A download goes to `<file>.part`, is continued with a Range request, and gets its final name
/// only after the hash matched. A file that the user copied into the folder, for example at a venue
/// without internet, is hashed once in the background: until then the model is `Downloading` and
/// `ready_path` gives `None`, and then `ModelEvent::Downloaded` arrives as after a download. The
/// result is kept in `<file>.checked`, so the next start does not read the whole file again.
///
/// Other GGUF files in the folder are listed after the registry, with the file name as id.
///
/// A lost connection is retried a few times, quietly at first. A rate limit and a longer failure are
/// reported as `ModelEvent::Failed`, and then tried again after a pause, a limited number of times.
/// So `Progress` can follow `Failed`.
pub struct ModelStore {
    inner: Arc<Inner>,
}

/// More detail than `ModelState`: what the files of one model are doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    Missing {
        partial_bytes: u64,
    },
    Downloading {
        done_bytes: u64,
    },
    /// The hash of a partial or a copied file is being computed.
    Verifying,
    Ready,
    Failed {
        error: ModelError,
        partial_bytes: u64,
        /// The store tries again by itself after this time.
        retry_in: Option<Duration>,
    },
}

impl ModelStore {
    /// `dir` is `AppPaths::models`.
    pub fn new(dir: PathBuf, events: EventSink<ModelEvent>) -> Self {
        Self::with(
            dir,
            events,
            HUB.to_owned(),
            REGISTRY,
            RetryPolicy::default(),
            disk::free,
        )
    }

    fn with(
        dir: PathBuf,
        events: EventSink<ModelEvent>,
        hub: String,
        registry: &'static [RegistryEntry],
        retry: RetryPolicy,
        free_space: fn(&Path) -> Option<u64>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                events,
                hub,
                registry,
                retry,
                free_space,
                state: Mutex::default(),
                changed: Condvar::new(),
            }),
        }
    }

    pub fn file_state(&self, id: &str) -> Result<FileState, ModelError> {
        match self.inner.locate(id)? {
            Located::Registry(entry) => Ok(self.inner.file_state(entry)),
            Located::Custom(_) => Ok(FileState::Ready),
        }
    }
}

impl Drop for ModelStore {
    /// Lets the threads end. Partial files stay.
    fn drop(&mut self) {
        self.inner.lock().closing = true;
        self.inner.changed.notify_all();
    }
}

impl ModelCatalog for ModelStore {
    fn list(&self) -> Vec<ModelInfo> {
        let registry = self.inner.registry.iter().map(|e| self.inner.info(e));
        let custom = self
            .inner
            .custom_models()
            .into_iter()
            .map(CustomModel::info);
        registry.chain(custom).collect()
    }

    fn start_download(&self, id: &str) -> Result<(), ModelError> {
        match self.inner.locate(id)? {
            Located::Registry(entry) => self.inner.start(entry),
            Located::Custom(_) => {
                (self.inner.events)(ModelEvent::Downloaded { id: id.to_owned() });
                Ok(())
            }
        }
    }

    fn cancel_download(&self, id: &str) -> Result<(), ModelError> {
        if let Located::Registry(entry) = self.inner.locate(id)?
            && let Some(job) = self.inner.lock().jobs.get_mut(entry.id)
        {
            job.cancel = true;
            self.inner.changed.notify_all();
        }
        Ok(())
    }

    fn ready_path(&self, id: &str) -> Result<Option<PathBuf>, ModelError> {
        Ok(match self.inner.locate(id)? {
            Located::Registry(entry) => {
                (self.inner.installed(entry) == Installed::Valid).then(|| self.inner.path(entry))
            }
            Located::Custom(model) => Some(model.path),
        })
    }
}

#[derive(Clone, Debug)]
struct RetryPolicy {
    /// Pauses after a lost connection.
    pauses: Vec<Duration>,
    /// So many of them are not reported.
    quiet: usize,
    /// Longer limits are left to the user.
    max_rate_limit_s: u64,
    /// Length of one "second" of a rate limit. Shorter in tests.
    second: Duration,
    /// After this much new data the count starts again.
    progress_bytes: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            pauses: [2, 10, 30, 60, 120].map(Duration::from_secs).to_vec(),
            quiet: 2,
            max_rate_limit_s: 3600,
            second: Duration::from_secs(1),
            progress_bytes: 8 << 20,
        }
    }
}

impl RetryPolicy {
    /// The pause before the next attempt, and whether to report the failure.
    fn next(&self, attempt: usize, failure: &Failure) -> Option<(Duration, bool)> {
        let pause = *self.pauses.get(attempt)?;
        match failure.error {
            ModelError::RateLimited { retry_after_s } => {
                (retry_after_s <= self.max_rate_limit_s).then(|| (self.limit(retry_after_s), true))
            }
            _ => failure.transient.then_some((pause, attempt >= self.quiet)),
        }
    }

    fn limit(&self, seconds: u64) -> Duration {
        self.second
            .saturating_mul(u32::try_from(seconds.max(1)).unwrap_or(u32::MAX))
    }
}

struct Inner {
    dir: PathBuf,
    events: EventSink<ModelEvent>,
    hub: String,
    registry: &'static [RegistryEntry],
    retry: RetryPolicy,
    /// [`disk::free`], or a number in tests.
    free_space: fn(&Path) -> Option<u64>,
    /// Never held while an event is sent or a file is read.
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    jobs: HashMap<&'static str, Job>,
    failures: HashMap<&'static str, ModelError>,
    checks: HashMap<&'static str, Check>,
    /// The limit counts for the address of the computer, so it stops all downloads.
    limited_until: Option<Instant>,
    closing: bool,
}

struct Job {
    done: u64,
    phase: Phase,
    cancel: bool,
    retry_now: bool,
}

enum Phase {
    Downloading,
    Verifying,
    /// `reported` is `None` while a short interruption is not worth a message.
    Waiting {
        until: Instant,
        reported: Option<ModelError>,
    },
}

/// Result for one exact version of a file. `None` while the hash is being computed.
struct Check {
    stamp: Stamp,
    result: Option<Result<(), ModelError>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    bytes: u64,
    modified_ns: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Installed {
    No,
    Checking,
    Valid,
    Invalid(ModelError),
}

enum Located {
    Registry(&'static RegistryEntry),
    Custom(CustomModel),
}

#[derive(Debug)]
struct Failure {
    error: ModelError,
    transient: bool,
}

enum Stop {
    /// Cancelled by the user, or the store is closing.
    Cancelled,
    Failed(Failure),
}

impl Stop {
    fn permanent(error: ModelError) -> Self {
        Self::Failed(Failure {
            error,
            transient: false,
        })
    }

    fn connection(message: impl ToString) -> Self {
        Self::Failed(Failure {
            error: ModelError::Http(message.to_string()),
            transient: true,
        })
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn path(&self, entry: &RegistryEntry) -> PathBuf {
        self.dir.join(entry.file)
    }

    fn part(&self, entry: &RegistryEntry) -> PathBuf {
        self.dir.join(format!("{}.part", entry.file))
    }

    fn record(&self, entry: &RegistryEntry) -> PathBuf {
        self.dir.join(format!("{}.checked", entry.file))
    }

    fn partial_bytes(&self, entry: &RegistryEntry) -> u64 {
        fs::metadata(self.part(entry)).map_or(0, |m| m.len())
    }

    fn locate(&self, id: &str) -> Result<Located, ModelError> {
        if let Some(entry) = self.registry.iter().find(|e| e.id == id) {
            return Ok(Located::Registry(entry));
        }
        // Only names found in the folder match, so an id cannot point to another place.
        self.custom_models()
            .into_iter()
            .find(|m| m.id == id)
            .map(Located::Custom)
            .ok_or_else(|| ModelError::Unknown(id.to_owned()))
    }

    fn custom_models(&self) -> Vec<CustomModel> {
        let Ok(files) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut models: Vec<_> = files
            .flatten()
            .filter_map(|file| CustomModel::read(&file.path()))
            .filter(|m| {
                let known = |e: &RegistryEntry| e.id == m.id || m.path.ends_with(e.file);
                !self.registry.iter().any(known)
            })
            .collect();
        models.sort_by(|a, b| a.id.cmp(&b.id));
        models
    }

    fn info(self: &Arc<Self>, entry: &'static RegistryEntry) -> ModelInfo {
        let part = |bytes: u64| (bytes as f64 / entry.size_bytes.max(1) as f64).min(1.0) as f32;
        let some_part = |bytes: u64| (bytes > 0).then(|| part(bytes));
        let (state, progress, error) = match self.file_state(entry) {
            FileState::Missing { partial_bytes } => {
                (ModelState::NotDownloaded, some_part(partial_bytes), None)
            }
            FileState::Downloading { done_bytes } => {
                (ModelState::Downloading, Some(part(done_bytes)), None)
            }
            FileState::Verifying => (ModelState::Downloading, Some(1.0), None),
            FileState::Ready => (ModelState::Downloaded, None, None),
            FileState::Failed {
                error,
                partial_bytes,
                ..
            } => (
                ModelState::Failed,
                some_part(partial_bytes),
                Some(error.to_string()),
            ),
        };
        ModelInfo {
            id: entry.id.into(),
            name: entry.name.into(),
            size_bytes: entry.size_bytes,
            memory_mb: entry.memory_mb,
            license: entry.license.into(),
            attribution: entry.attribution.into(),
            notes: entry.notes.into(),
            state,
            progress,
            error,
            active: false,
            is_default: entry.id == DEFAULT_MODEL_ID,
            recommended: entry.id == registry::recommended(memory::total()),
            uses_vocabulary: entry.uses_vocabulary,
        }
    }

    fn file_state(self: &Arc<Self>, entry: &'static RegistryEntry) -> FileState {
        let partial_bytes = self.partial_bytes(entry);
        if let Some(job) = self.lock().jobs.get(entry.id) {
            return match &job.phase {
                Phase::Verifying => FileState::Verifying,
                Phase::Waiting {
                    until,
                    reported: Some(error),
                } => {
                    let left = until.saturating_duration_since(Instant::now());
                    FileState::Failed {
                        error: match error {
                            ModelError::RateLimited { .. } => limited(left),
                            other => other.clone(),
                        },
                        partial_bytes,
                        retry_in: Some(left),
                    }
                }
                _ => FileState::Downloading {
                    done_bytes: job.done,
                },
            };
        }
        let error = match self.installed(entry) {
            Installed::Valid => return FileState::Ready,
            Installed::Checking => return FileState::Verifying,
            Installed::Invalid(error) => Some(error),
            Installed::No => None,
        };
        match self.lock().failures.get(entry.id).cloned().or(error) {
            Some(error) => FileState::Failed {
                error,
                partial_bytes,
                retry_in: None,
            },
            None => FileState::Missing { partial_bytes },
        }
    }

    // ---------- files that are already there ----------

    /// Returns at once. Starts the check of a file that is not known yet.
    fn installed(self: &Arc<Self>, entry: &'static RegistryEntry) -> Installed {
        let Some(stamp) = stamp(&self.path(entry)).filter(|s| s.bytes == entry.size_bytes) else {
            return Installed::No;
        };
        let known = |state: &State| {
            let check = state.checks.get(entry.id).filter(|c| c.stamp == stamp)?;
            Some(match &check.result {
                None => Installed::Checking,
                Some(Ok(())) => Installed::Valid,
                Some(Err(error)) => Installed::Invalid(error.clone()),
            })
        };
        if let Some(installed) = known(&self.lock()) {
            return installed;
        }
        let recorded = fs::read_to_string(self.record(entry)).ok();
        let recorded = recorded.and_then(|text| hash_in_record(&text, stamp).map(str::to_owned));
        let result = recorded.map(|hash| judge(entry, &hash));

        let mut state = self.lock();
        if let Some(installed) = known(&state) {
            return installed;
        }
        let running = state
            .checks
            .get(entry.id)
            .is_some_and(|c| c.result.is_none());
        let start = result.is_none() && !running;
        state.checks.insert(entry.id, Check { stamp, result });
        if let Some(installed) = known(&state).filter(|i| *i != Installed::Checking) {
            return installed;
        }
        drop(state);
        if start {
            let inner = Arc::clone(self);
            let thread = std::thread::Builder::new()
                .name("model-check".into())
                .spawn(move || inner.check(entry));
            if let Err(error) = thread {
                tracing::error!(%error, "cannot start the check of a model file");
                self.lock().checks.remove(entry.id);
            }
        }
        Installed::Checking
    }

    fn check(&self, entry: &'static RegistryEntry) {
        let path = self.path(entry);
        let result = loop {
            let Some(before) = stamp(&path).filter(|s| s.bytes == entry.size_bytes) else {
                self.lock().checks.remove(entry.id);
                return;
            };
            let hash = match hash_file(&path, || self.lock().closing) {
                Ok(Some((_, hasher))) => hex(&hasher.finalize()),
                Ok(None) => return,
                Err(error) => {
                    let result = Err(ModelError::Io(format!(
                        "cannot read {}: {error}",
                        entry.file
                    )));
                    self.lock().checks.insert(
                        entry.id,
                        Check {
                            stamp: before,
                            result: Some(result.clone()),
                        },
                    );
                    break result;
                }
            };
            // Otherwise the file was still being copied.
            if stamp(&path) == Some(before) {
                break self.remember(entry, before, &hash);
            }
        };
        let id = entry.id.to_owned();
        (self.events)(match result {
            Ok(()) => ModelEvent::Downloaded { id },
            Err(error) => {
                tracing::warn!(model = entry.id, %error, "model file not usable");
                ModelEvent::Failed {
                    id,
                    error: error.into(),
                }
            }
        });
    }

    fn remember(
        &self,
        entry: &'static RegistryEntry,
        stamp: Stamp,
        hash: &str,
    ) -> Result<(), ModelError> {
        let record = format!("{} {} {hash}\n", stamp.bytes, stamp.modified_ns);
        if let Err(error) = fs::write(self.record(entry), record) {
            tracing::debug!(%error, "the model file will be checked again at the next start");
        }
        let result = judge(entry, hash);
        let mut state = self.lock();
        if result.is_ok() {
            state.failures.remove(entry.id);
        }
        state.checks.insert(
            entry.id,
            Check {
                stamp,
                result: Some(result.clone()),
            },
        );
        result
    }

    // ---------- downloads ----------

    fn start(self: &Arc<Self>, entry: &'static RegistryEntry) -> Result<(), ModelError> {
        if !self.lock().jobs.contains_key(entry.id) {
            match self.installed(entry) {
                Installed::Valid => {
                    (self.events)(ModelEvent::Downloaded {
                        id: entry.id.to_owned(),
                    });
                    return Ok(());
                }
                // The event comes when the check is finished.
                Installed::Checking => return Ok(()),
                Installed::No | Installed::Invalid(_) => {}
            }
        }
        let done = self.partial_bytes(entry);
        {
            let mut state = self.lock();
            if let Some(result) = self.join_running(&mut state, entry) {
                return result;
            }
            state.failures.remove(entry.id);
            state.jobs.insert(
                entry.id,
                Job {
                    done,
                    phase: Phase::Downloading,
                    cancel: false,
                    retry_now: false,
                },
            );
        }
        let inner = Arc::clone(self);
        std::thread::Builder::new()
            .name("model-download".into())
            .spawn(move || inner.run(entry))
            .map(drop)
            .map_err(|error| {
                self.lock().jobs.remove(entry.id);
                ModelError::Io(format!("cannot start the download: {error}"))
            })
    }

    /// `None` when a new thread is needed.
    fn join_running(
        &self,
        state: &mut State,
        entry: &RegistryEntry,
    ) -> Option<Result<(), ModelError>> {
        let limit = state
            .limited_until
            .map(|until| until.saturating_duration_since(Instant::now()))
            .filter(|left| !left.is_zero());
        let Some(job) = state.jobs.get_mut(entry.id) else {
            return limit.map(|left| Err(limited(left)));
        };
        // Started again before the thread noticed the cancellation: it just goes on.
        job.cancel = false;
        if let Phase::Waiting { .. } = job.phase {
            if let Some(left) = limit {
                return Some(Err(limited(left)));
            }
            job.retry_now = true;
            self.changed.notify_all();
        }
        Some(Ok(()))
    }

    fn run(&self, entry: &'static RegistryEntry) {
        let id = || entry.id.to_owned();
        let mut attempt = 0;
        let mut restarted = false;
        loop {
            let before = self.partial_bytes(entry);
            let failure = match self.fetch(entry) {
                Ok(()) => {
                    self.lock().jobs.remove(entry.id);
                    tracing::info!(model = entry.id, "model downloaded");
                    (self.events)(ModelEvent::Downloaded { id: id() });
                    return;
                }
                Err(Stop::Cancelled) => {
                    if self.end_if_cancelled(entry) {
                        return;
                    }
                    continue;
                }
                Err(Stop::Failed(failure)) => failure,
            };
            // The damage may be in the part from an earlier run, so one clean download is fair.
            if failure.error == ModelError::Checksum && before > 0 && !restarted {
                restarted = true;
                continue;
            }
            let received = self.partial_bytes(entry).saturating_sub(before);
            if received >= self.retry.progress_bytes {
                attempt = 0;
            }
            let next = self.retry.next(attempt, &failure);
            attempt += 1;
            tracing::warn!(model = entry.id, error = %failure.error, retry = ?next, "model download failed");

            let report = next.is_none_or(|(_, report)| report);
            {
                let mut state = self.lock();
                if let ModelError::RateLimited { retry_after_s } = failure.error {
                    state.limited_until =
                        Instant::now().checked_add(self.retry.limit(retry_after_s));
                }
                match (next, state.jobs.get_mut(entry.id)) {
                    (Some((pause, _)), Some(job)) => {
                        job.phase = Phase::Waiting {
                            until: Instant::now() + pause,
                            reported: report.then(|| failure.error.clone()),
                        };
                    }
                    _ => {
                        state.jobs.remove(entry.id);
                        state.failures.insert(entry.id, failure.error.clone());
                    }
                }
            }
            if report {
                (self.events)(ModelEvent::Failed {
                    id: id(),
                    error: failure.error.into(),
                });
            }
            let Some((pause, _)) = next else { return };
            self.pause(entry, pause);
            if self.stopped(entry) && self.end_if_cancelled(entry) {
                return;
            }
        }
    }

    fn pause(&self, entry: &RegistryEntry, pause: Duration) {
        let waiting = |state: &mut State| {
            let job = state.jobs.get(entry.id);
            !state.closing && job.is_some_and(|j| !j.cancel && !j.retry_now)
        };
        let guard = self.changed.wait_timeout_while(self.lock(), pause, waiting);
        let (mut state, _) = guard.unwrap_or_else(|e| e.into_inner());
        if let Some(job) = state.jobs.get_mut(entry.id) {
            job.retry_now = false;
        }
    }

    fn stopped(&self, entry: &RegistryEntry) -> bool {
        let state = self.lock();
        state.closing || state.jobs.get(entry.id).is_none_or(|j| j.cancel)
    }

    /// `false` when the user started the download again in the meantime.
    fn end_if_cancelled(&self, entry: &RegistryEntry) -> bool {
        let mut state = self.lock();
        if state.closing {
            return true;
        }
        if state.jobs.get(entry.id).is_some_and(|j| !j.cancel) {
            return false;
        }
        state.jobs.remove(entry.id);
        drop(state);
        (self.events)(ModelEvent::Cancelled {
            id: entry.id.to_owned(),
        });
        true
    }

    fn set_phase(&self, entry: &RegistryEntry, phase: Phase, done: u64) {
        if let Some(job) = self.lock().jobs.get_mut(entry.id) {
            job.phase = phase;
            job.done = done;
        }
    }

    /// One attempt: continues the partial file, checks the hash, gives the file its final name.
    fn fetch(&self, entry: &'static RegistryEntry) -> Result<(), Stop> {
        let part = self.part(entry);
        let file_error = |what: &str, error: io::Error| {
            Stop::permanent(ModelError::Io(format!(
                "cannot {what} {}: {error}",
                part.display()
            )))
        };
        fs::create_dir_all(&self.dir).map_err(|e| file_error("create the folder of", e))?;

        let mut done = self.partial_bytes(entry);
        let mut hasher = Sha256::new();
        if done > entry.size_bytes {
            remove(&part).map_err(|e| file_error("delete", e))?;
            done = 0;
        }
        if done > 0 {
            self.set_phase(entry, Phase::Verifying, done);
            (done, hasher) = hash_file(&part, || self.stopped(entry))
                .map_err(|e| file_error("read", e))?
                .ok_or(Stop::Cancelled)?;
        }
        self.set_phase(entry, Phase::Downloading, done);
        if self.stopped(entry) {
            return Err(Stop::Cancelled);
        }

        if done < entry.size_bytes {
            self.check_space(entry.size_bytes - done)?;
            let mut response = self.request(entry, done)?;
            let resumes = response.status().as_u16() == 206;
            let mut body = response.body_mut().as_reader();
            let mut start = Vec::new();
            if !resumes {
                // A page of a proxy must not replace what is already there.
                let read = (&mut body).take(4).read_to_end(&mut start);
                read.map_err(Stop::connection)?;
                if !is_gguf(&start) {
                    return Err(Stop::connection(
                        "the server sent something else than the model",
                    ));
                }
            }
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&part)
                .map_err(|e| file_error("open", e))?;
            if !resumes && done > 0 {
                tracing::info!(model = entry.id, "the server cannot resume; starting again");
                file.set_len(0).map_err(|e| file_error("shorten", e))?;
                (done, hasher) = (0, Sha256::new());
            }
            let mut body = start.as_slice().chain(body);
            let mut buffer = vec![0; 256 * 1024];
            let mut last_event: Option<Instant> = None;
            let mut lost = None;
            loop {
                if self.stopped(entry) {
                    return Err(Stop::Cancelled);
                }
                if last_event.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL) {
                    last_event = Some(Instant::now());
                    self.progress(entry, done);
                    // Something else can fill the disk during the download.
                    if (self.free_space)(&self.dir).is_some_and(|free| free < DISK_RESERVE / 2) {
                        self.shorten(&mut file, done);
                        return Err(self.disk_full(entry.size_bytes - done));
                    }
                }
                let read = match body.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        lost = Some(error);
                        break;
                    }
                };
                if let Err(error) = file.write_all(&buffer[..read]) {
                    if error.kind() == io::ErrorKind::StorageFull {
                        self.shorten(&mut file, done);
                    }
                    return Err(file_error("write", error));
                }
                hasher.update(&buffer[..read]);
                done += read as u64;
                if done > entry.size_bytes {
                    break;
                }
            }
            file.sync_all().map_err(|e| file_error("write", e))?;
            if done < entry.size_bytes {
                return Err(Stop::connection(lost.map_or_else(
                    || "the connection was closed early".to_owned(),
                    |e| e.to_string(),
                )));
            }
        }

        let hash = hex(&hasher.finalize());
        if done != entry.size_bytes || hash != entry.sha256 {
            remove(&part).map_err(|e| file_error("delete", e))?;
            return Err(Stop::permanent(ModelError::Checksum));
        }
        let path = self.path(entry);
        fs::rename(&part, &path).map_err(|e| file_error("rename", e))?;
        if let Some(stamp) = stamp(&path) {
            self.remember(entry, stamp, &hash)
                .map_err(Stop::permanent)?;
        }
        self.progress(entry, entry.size_bytes);
        Ok(())
    }

    fn disk_full(&self, needed: u64) -> Stop {
        let free = (self.free_space)(&self.dir).unwrap_or(0);
        Stop::permanent(ModelError::Io(format!(
            "not enough space on the disk: the download needs {} MB more and leaves {} MB for the session log, but only {} MB are free. Delete something, then start the download again",
            needed.div_ceil(1_000_000),
            DISK_RESERVE / 1_000_000,
            free / 1_000_000,
        )))
    }

    fn check_space(&self, needed: u64) -> Result<(), Stop> {
        match (self.free_space)(&self.dir) {
            Some(free) if free < needed.saturating_add(DISK_RESERVE) => Err(self.disk_full(needed)),
            _ => Ok(()),
        }
    }

    /// Gives a full disk some space back. The rest of the partial file is still good.
    fn shorten(&self, file: &mut File, done: u64) {
        if let Err(error) = file.set_len(done.saturating_sub(DISK_RESERVE)) {
            tracing::warn!(%error, "cannot shorten the partial download");
        }
    }

    fn progress(&self, entry: &RegistryEntry, done_bytes: u64) {
        self.set_phase(entry, Phase::Downloading, done_bytes);
        (self.events)(ModelEvent::Progress {
            id: entry.id.to_owned(),
            done_bytes,
            total_bytes: entry.size_bytes,
        });
    }

    /// A response whose body belongs into the partial file: from `done` with status 206, else from 0.
    fn request(
        &self,
        entry: &RegistryEntry,
        done: u64,
    ) -> Result<ureq::http::Response<ureq::Body>, Stop> {
        use ureq::tls::{RootCerts, TlsConfig};
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .https_only(self.hub.starts_with("https:"))
            .user_agent(format!("OpenComm/{APP_VERSION}"))
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            // A stalled server is an error, a slow one is not.
            .timeout_per_read(Some(Duration::from_secs(30)))
            .build()
            .into();
        let mut request = agent.get(entry.url_at(&self.hub));
        if done > 0 {
            request = request.header("Range", format!("bytes={done}-"));
        }
        let response = request.call().map_err(Stop::connection)?;
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok());
        let number = |name: &str| header(name).and_then(|v| v.trim().parse::<u64>().ok());
        // Without the partial file the next attempt starts at 0 and cannot fail the same way.
        let restart = |message: &str| match remove(&self.part(entry)) {
            Ok(()) => Stop::connection(message),
            Err(error) => Stop::permanent(ModelError::Io(error.to_string())),
        };
        match response.status().as_u16() {
            206 if header("content-range")
                .is_some_and(|v| v.starts_with(&format!("bytes {done}-"))) =>
            {
                Ok(response)
            }
            206 | 416 => Err(restart("the server sent the wrong part of the file")),
            200 => match number("content-length") {
                Some(bytes) if bytes != entry.size_bytes => {
                    Err(Stop::permanent(ModelError::Http(format!(
                        "the server sent something else than the model ({bytes} bytes). Does this network need a login?"
                    ))))
                }
                _ => Ok(response),
            },
            429 => Err(Stop::permanent(ModelError::RateLimited {
                retry_after_s: number("retry-after").unwrap_or(DEFAULT_RETRY_AFTER_S),
            })),
            status @ (408 | 500..) => Err(Stop::connection(format!("server error {status}"))),
            status => Err(Stop::permanent(ModelError::Http(format!(
                "the server answered with status {status}"
            )))),
        }
    }
}

/// A GGUF file that is not in the registry.
struct CustomModel {
    id: String,
    path: PathBuf,
    bytes: u64,
}

impl CustomModel {
    fn read(path: &Path) -> Option<Self> {
        let id = path.file_stem()?.to_str()?;
        let gguf = path.extension()?.eq_ignore_ascii_case("gguf");
        // macOS writes "._name" files next to real ones on foreign disks.
        if !gguf || id.starts_with('.') {
            return None;
        }
        let mut file = File::open(path).ok()?;
        let metadata = file.metadata().ok().filter(|m| m.is_file())?;
        let mut magic = [0; 4];
        file.read_exact(&mut magic).ok()?;
        is_gguf(&magic).then(|| Self {
            id: id.to_owned(),
            path: path.to_owned(),
            bytes: metadata.len(),
        })
    }

    fn info(self) -> ModelInfo {
        ModelInfo {
            name: self.id.clone(),
            id: self.id,
            size_bytes: self.bytes,
            // The weights, and about as much as the known models need for computing.
            memory_mb: u32::try_from((self.bytes >> 20) + 400).unwrap_or(u32::MAX),
            license: "unknown".into(),
            attribution: String::new(),
            notes: "Added by hand. OpenComm has not checked this file.".into(),
            state: ModelState::Downloaded,
            progress: None,
            error: None,
            active: false,
            is_default: false,
            recommended: false,
            // Unknown. The engine passes the list to every model that takes one.
            uses_vocabulary: true,
        }
    }
}

fn limited(left: Duration) -> ModelError {
    ModelError::RateLimited {
        retry_after_s: left.as_secs() + u64::from(left.subsec_nanos() > 0),
    }
}

fn judge(entry: &RegistryEntry, hash: &str) -> Result<(), ModelError> {
    if hash == entry.sha256 {
        return Ok(());
    }
    Err(ModelError::Io(format!(
        "{} in the models folder is damaged or another version. Download the model again",
        entry.file
    )))
}

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = fs::metadata(path).ok().filter(|m| m.is_file())?;
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(Stamp {
        bytes: metadata.len(),
        modified_ns: modified.as_nanos(),
    })
}

fn hash_in_record(text: &str, stamp: Stamp) -> Option<&str> {
    let mut fields = text.split_whitespace();
    let matches = fields.next()?.parse() == Ok(stamp.bytes)
        && fields.next()?.parse() == Ok(stamp.modified_ns);
    fields.next().filter(|hash| matches && hash.len() == 64)
}

/// Size and hash so far. `None` when `stop` asked to end.
fn hash_file(path: &Path, stop: impl Fn() -> bool) -> io::Result<Option<(u64, Sha256)>> {
    let mut file = File::open(path)?;
    let (mut hasher, mut bytes) = (Sha256::new(), 0);
    let mut buffer = vec![0; 1 << 20];
    loop {
        if stop() {
            return Ok(None);
        }
        match file.read(&mut buffer) {
            Ok(0) => return Ok(Some((bytes, hasher))),
            Ok(read) => {
                hasher.update(&buffer[..read]);
                bytes += read as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
