//! Client of the Unix socket, for the command line, the MCP bridge and a second app start.

use crate::{
    choice,
    protocol::{self, Call, MAX_ANSWER_BYTES, Origin},
    replies,
};
use opencomm_core::{
    api::{
        ApiError, ApiResult, ConfigSchemaReply, DeviceList, ErrorCode, Request, Response,
        UpdateConfig,
    },
    config::{self, ConfigStore},
    paths::AppPaths,
    traits::AudioDevices,
};
use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// Shorter than [`protocol::FIRST_REQUEST_TIMEOUT`], after which the app closes the connection.
const FRESH: Duration = Duration::from_secs(5);

/// How long a refused connection is tried again. See [`queue_is_full`].
const QUEUE_PATIENCE: Duration = Duration::from_millis(500);
const QUEUE_RETRY: Duration = Duration::from_millis(25);

pub struct Client {
    socket: PathBuf,
    /// `None` after a failed call: a late answer must not be taken for the next one.
    stream: Option<UnixStream>,
    last_call: Instant,
    origin: Origin,
}

fn not_running(message: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::AppNotRunning, message)
        .hint("call launch_app, or on the command line: opencomm launch")
}

pub(crate) fn socket_path(paths: &AppPaths) -> Result<PathBuf, ApiError> {
    paths.socket_file().map_err(|e| {
        ApiError::new(
            ErrorCode::AppNotRunning,
            format!("the app cannot be reached: {e}"),
        )
        .hint("use a home folder with a shorter path, or MCP over HTTP")
    })
}

fn connect_error(error: &io::Error) -> ApiError {
    match error.kind() {
        // Nobody listens on the socket of an app that crashed.
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            not_running("OpenComm is not running")
        }
        _ => ApiError::new(ErrorCode::Io, format!("control socket: {error}")),
    }
}

/// True while a connection that failed after `waited` is worth another try. When many clients arrive
/// at the same moment, the queue in front of the app is full. macOS then refuses a connection as if
/// nobody listened, and Linux refuses one that does not block. The app empties the queue quickly.
fn queue_is_full(error: &io::Error, waited: Duration) -> bool {
    use io::ErrorKind::{ConnectionRefused, WouldBlock};
    matches!(error.kind(), ConnectionRefused | WouldBlock) && waited < QUEUE_PATIENCE
}

fn connect(socket: &Path) -> Result<UnixStream, ApiError> {
    let start = Instant::now();
    loop {
        match UnixStream::connect(socket) {
            Err(e) if queue_is_full(&e, start.elapsed()) => std::thread::sleep(QUEUE_RETRY),
            result => return result.map_err(|e| connect_error(&e)),
        }
    }
}

/// Like [`connect`], without blocking the thread.
pub(crate) async fn connect_async(socket: &Path) -> Result<tokio::net::UnixStream, ApiError> {
    let start = Instant::now();
    loop {
        match tokio::net::UnixStream::connect(socket).await {
            Err(e) if queue_is_full(&e, start.elapsed()) => tokio::time::sleep(QUEUE_RETRY).await,
            result => return result.map_err(|e| connect_error(&e)),
        }
    }
}

pub(crate) fn lost(error: &io::Error) -> ApiError {
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
            ApiError::new(ErrorCode::Timeout, "the app did not answer in time")
        }
        _ => ApiError::new(
            ErrorCode::Io,
            format!("the connection to the app was lost: {error}"),
        ),
    }
}

impl Client {
    /// `app_not_running` when nothing listens on the socket.
    pub fn connect(paths: &AppPaths) -> Result<Self, ApiError> {
        Self::connect_as(paths, Origin::Cli)
    }

    fn connect_as(paths: &AppPaths, origin: Origin) -> Result<Self, ApiError> {
        let socket = socket_path(paths)?;
        let stream = connect(&socket)?;
        Ok(Self {
            socket,
            stream: Some(stream),
            last_call: Instant::now(),
            origin,
        })
    }

    /// Blocks for at most `timeout`.
    pub fn call(&mut self, request: &Request, timeout: Duration) -> ApiResult {
        let line = protocol::encode(&Call {
            client: self.origin,
            request: request.clone(),
        })?;
        // The app closes connections that nobody uses.
        if self.last_call.elapsed() >= FRESH {
            self.stream = None;
        }
        let mut stream = match self.stream.take() {
            Some(stream) => stream,
            None => connect(&self.socket)?,
        };
        let answer = exchange(&mut stream, &line, timeout).map_err(|e| lost(&e))?;
        if !answer.is_empty() {
            self.stream = Some(stream);
            self.last_call = Instant::now();
        }
        protocol::decode_answer(&answer)
    }
}

/// macOS refuses options of a socket that the other side has closed. An answer can still wait in it,
/// as after a quit, and without the option nothing blocks: a read gives the rest and then the end.
fn or_closed(option: io::Result<()>) -> io::Result<()> {
    match option {
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
        result => result,
    }
}

fn exchange(stream: &mut UnixStream, line: &[u8], timeout: Duration) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    or_closed(stream.set_write_timeout(Some(timeout.max(Duration::from_millis(1)))))?;
    stream.write_all(line)?;
    let (mut answer, mut chunk) = (Vec::new(), [0; 16 * 1024]);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        or_closed(stream.set_read_timeout(Some(left)))?;
        let n = match stream.read(&mut chunk) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            n => n?,
        };
        answer.extend_from_slice(&chunk[..n]);
        // An empty or half answer means that the app went away.
        if n == 0 {
            answer.clear();
            return Ok(answer);
        }
        if answer.ends_with(b"\n") {
            return Ok(answer);
        }
        if answer.len() as u64 > MAX_ANSWER_BYTES {
            return Err(io::Error::other("the answer is too long"));
        }
    }
}

/// Remembers that two inputs have the name of the configured one. The answer does not depend on it.
fn saw_inputs(store: &mut ConfigStore, list: &DeviceList) {
    if let Err(e) = store.saw_inputs(list) {
        tracing::warn!("the input device cannot be saved: {e}");
    }
}

/// What works while the app is closed: the configuration and the list of devices.
pub(crate) fn offline(
    paths: &AppPaths,
    devices: Arc<dyn AudioDevices>,
    origin: Origin,
    request: &Request,
) -> ApiResult {
    let open = || {
        paths
            .create()
            .map_err(|e| ApiError::new(ErrorCode::Io, e.to_string()))?;
        let store = ConfigStore::open(paths);
        protocol::read_only(origin, request, store.active())?;
        Ok::<_, ApiError>(store)
    };
    match request {
        Request::ListAudioDevices => {
            let list = devices.list()?;
            // Without a file no device is configured, and a look at the devices must not make one.
            if paths.config_file().exists()
                && let Ok(mut store) = open()
            {
                saw_inputs(&mut store, &list);
            }
            Ok(Response::Devices(list))
        }
        Request::GetConfigSchema => Ok(Response::ConfigSchema(ConfigSchemaReply {
            schema: config::json_schema(),
        })),
        Request::GetConfig => Ok(replies::config(&open()?)),
        Request::UpdateConfig(_) | Request::SetInput(_) => {
            let (mut store, mut request) = (open()?, request.clone());
            let list = choice::needs_devices(&request, store.active())
                .then(|| choice::list(devices))
                .flatten();
            let warnings = choice::check(&mut request, store.active(), list.as_ref(), false)?;
            let change = match &request {
                Request::SetInput(input) => store.set_input(input)?,
                Request::UpdateConfig(update) => {
                    let trial = UpdateConfig {
                        dry_run: true,
                        ..update.clone()
                    };
                    protocol::agent_settings(origin, &store.update(&trial)?)?;
                    store.update(update)?
                }
                _ => return Err(ApiError::new(ErrorCode::Internal, "not a change")),
            };
            let mut reply = replies::update(&change);
            reply.warnings.extend(warnings);
            if let Some(list) = &list {
                saw_inputs(&mut store, list);
            }
            Ok(Response::Update(reply))
        }
        Request::SetAlertsMuted(mute) => {
            let change = open()?.update(&replies::mute_patch(mute.muted))?;
            Ok(Response::Update(replies::update(&change)))
        }
        Request::RestoreConfigFile => {
            let change = open()?.restore_file()?;
            Ok(Response::Update(replies::update(&change)))
        }
        _ => Err(not_running(
            "OpenComm is not running, so only the configuration and the list of devices work",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_read_after_the_app_closed_the_connection() {
        let (mut client, mut app) = UnixStream::pair().unwrap();
        // More than one chunk, so that the options are set again after the close.
        let mut answer = vec![b'x'; 40 * 1024];
        answer.push(b'\n');
        let sent = answer.clone();
        let app = std::thread::spawn(move || {
            let mut request = [0; 3];
            app.read_exact(&mut request).unwrap();
            app.write_all(&sent).unwrap();
        });
        let received = exchange(&mut client, b"{}\n", Duration::from_secs(10)).unwrap();
        app.join().unwrap();
        assert_eq!(received, answer);
    }

    #[test]
    fn options_of_a_closed_connection_are_no_error() {
        let (client, app) = UnixStream::pair().unwrap();
        drop(app);
        or_closed(client.set_read_timeout(Some(Duration::from_secs(1)))).unwrap();
        assert_eq!((&client).read(&mut [0; 4]).unwrap(), 0);
    }

    struct Boxes(&'static [&'static str]);

    impl AudioDevices for Boxes {
        fn list(&self) -> Result<DeviceList, opencomm_core::traits::AudioError> {
            let input = |id: &&str| opencomm_core::api::InputDevice {
                id: (*id).into(),
                name: "Stage box".into(),
                channels: 8,
                sample_rate_hz: 48_000,
                is_default: false,
            };
            Ok(DeviceList {
                inputs: self.0.iter().map(input).collect(),
                outputs: vec![],
            })
        }
    }

    #[test]
    fn two_inputs_with_one_name_are_remembered_while_the_app_is_closed() {
        let folder = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(folder.path());
        let ask = |boxes, request: &Request| {
            offline(&paths, Arc::new(Boxes(boxes)), Origin::Mcp, request).unwrap()
        };
        let saved = || {
            let input = ConfigStore::open(&paths).active().input.clone();
            (input.device.unwrap(), input.device_name_shared)
        };
        let choose = |id: &str| {
            Request::SetInput(opencomm_core::api::SetInput {
                device: Some(id.into()),
                ..Default::default()
            })
        };
        ask(&["a", "b"], &Request::ListAudioDevices);
        assert!(!paths.config_file().exists(), "a look changes nothing");
        ask(&["a"], &choose("a"));
        ask(&["a"], &Request::ListAudioDevices);
        assert_eq!(saved(), ("a".into(), false));
        ask(&["a", "b"], &Request::ListAudioDevices);
        assert_eq!(saved(), ("a".into(), true));
        // The same id again while only the other one is there is no choice of the other one.
        ask(&["b"], &choose("a"));
        assert_eq!(saved(), ("a".into(), true));
        ask(&["b"], &choose("b"));
        assert_eq!(saved(), ("b".into(), false));
        ask(&["a", "b"], &choose("a"));
        assert_eq!(saved(), ("a".into(), true));
    }

    /// Fills the queue of a listener that accepts nothing for the first 100 ms.
    async fn full_queue(socket: &Path) -> std::thread::JoinHandle<()> {
        use std::os::fd::AsRawFd;
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        // SAFETY: the descriptor belongs to `listener`, which is open. This only shortens its queue.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
        let mut waiting = Vec::new();
        let error = loop {
            match tokio::net::UnixStream::connect(socket).await {
                Ok(stream) => waiting.push(stream),
                Err(error) => break error,
            }
            assert!(waiting.len() < 64, "the queue is never full");
        };
        assert!(queue_is_full(&error, Duration::ZERO), "{error:?}");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            // One more than those that waited: the client of the test.
            for _ in 0..=waiting.len() {
                listener.accept().unwrap();
            }
        })
    }

    #[test]
    fn a_full_queue_does_not_mean_that_the_app_is_not_running() {
        let folder = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let socket = folder.path().join("blocking");
        let app = runtime.block_on(full_queue(&socket));
        connect(&socket).unwrap();
        app.join().unwrap();
        // The app is gone, and its socket file is still there.
        let start = Instant::now();
        let error = connect(&socket).unwrap_err();
        assert_eq!(error.code, ErrorCode::AppNotRunning);
        assert!(start.elapsed() < Duration::from_secs(5));

        let socket = folder.path().join("async");
        runtime.block_on(async {
            let app = full_queue(&socket).await;
            connect_async(&socket).await.unwrap();
            app.join().unwrap();
        });
    }
}
