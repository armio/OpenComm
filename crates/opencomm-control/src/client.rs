//! Client of the Unix socket, for the command line, the MCP bridge and a second app start.

use crate::{
    choice,
    protocol::{self, Call, MAX_ANSWER_BYTES, Origin},
    replies,
};
use opencomm_core::{
    api::{ApiError, ApiResult, ConfigSchemaReply, ErrorCode, Request, Response, UpdateConfig},
    config::{self, ConfigStore},
    paths::AppPaths,
    traits::AudioDevices,
};
use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// Shorter than [`protocol::FIRST_REQUEST_TIMEOUT`], after which the app closes the connection.
const FRESH: Duration = Duration::from_secs(5);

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

pub(crate) fn connect_error(error: &io::Error) -> ApiError {
    match error.kind() {
        // Nobody listens on the socket of an app that crashed.
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            not_running("OpenComm is not running")
        }
        _ => ApiError::new(ErrorCode::Io, format!("control socket: {error}")),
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
        let stream = UnixStream::connect(&socket).map_err(|e| connect_error(&e))?;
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
            None => UnixStream::connect(&self.socket).map_err(|e| connect_error(&e))?,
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
        Request::ListAudioDevices => Ok(Response::Devices(devices.list()?)),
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
}
