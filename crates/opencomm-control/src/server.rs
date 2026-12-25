//! The agent-control thread: Unix socket and MCP over HTTP.

use crate::{
    ControllerHandle,
    controller::{Input, Source},
    limits,
    mcp::{Backend, McpServer},
    protocol::{self, Answer, FIRST_REQUEST_TIMEOUT, IDLE_TIMEOUT, MAX_REQUEST_BYTES},
    token,
};
use axum::{
    Extension,
    body::HttpBody,
    extract::Request as HttpRequest,
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response as HttpResponse},
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use opencomm_core::{
    api::{ApiError, ErrorCode, Request},
    config::McpConfig,
    paths::AppPaths,
    status::{McpHttpState, McpHttpStatus},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use std::{
    future::Future,
    io::{self, Write},
    os::{fd::AsFd, unix::net::UnixListener},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    task::{Context, Poll, ready},
    time::Duration,
};
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader, ReadBuf,
    },
    net::{TcpListener, TcpStream, UnixStream},
    sync::Semaphore,
    task::JoinSet,
    time::{Instant, Sleep},
};
use tokio_util::sync::CancellationToken;

const RETRY: Duration = Duration::from_secs(5);
/// For answers that are being sent when the server moves or stops.
const DRAIN: Duration = Duration::from_secs(1);
const MAX_CONNECTIONS: usize = 128;
/// A client that does not read its answer is cut off, on the socket and over HTTP.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Each long poll over HTTP holds one. Together with the refusals and the socket this stays below 256
/// open files, the limit of a Mac app that could not raise it.
const MAX_HTTP_CONNECTIONS: usize = 64;
/// Clients above that limit, at the same time, that get the time to read the answer that says so.
const MAX_REFUSALS: usize = 16;
/// For that answer and for the rest of the request, which nobody reads.
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(1);
/// For the complete headers of a request, also of the next one on the same connection. Usual HTTP
/// clients drop an idle connection earlier themselves, so they do not run into it.
const HTTP_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// For one request with its body, longer than the longest long poll and the wait for the app.
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(75);
const MAX_HTTP_BODY_BYTES: usize = 1 << 20;

/// Dropping it stops the thread.
pub struct AgentServer {
    stop: CancellationToken,
    finished: mpsc::Receiver<()>,
}

impl AgentServer {
    /// `listener` comes from `opencomm_platform::single_instance`. `None` when the socket path is too
    /// long: HTTP still works then. A busy port is not an error; it is reported in the status and
    /// tried again every 5 s. `socket_error` is the reason when there is no listener.
    pub fn spawn(
        handle: ControllerHandle,
        paths: &AppPaths,
        listener: Option<UnixListener>,
        socket_error: Option<String>,
    ) -> io::Result<Self> {
        limits::raise_open_files();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let stop = CancellationToken::new();
        let (done, finished) = mpsc::sync_channel(1);
        let (stopped, paths) = (stop.clone(), paths.clone());
        std::thread::Builder::new()
            .name("agent-control".into())
            .spawn(move || {
                runtime.block_on(async {
                    tokio::join!(
                        serve_socket(&handle, &paths, listener, socket_error, &stopped),
                        supervise_http(&handle, &paths, &stopped),
                    )
                });
                runtime.shutdown_background();
                let _ = done.send(());
            })?;
        Ok(Self { stop, finished })
    }

    pub fn shutdown(self, timeout: Duration) {
        self.stop.cancel();
        if self.finished.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
            tracing::warn!("the agent server did not stop within {timeout:?}");
        }
    }
}

impl Drop for AgentServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

// ---------- Unix socket ----------

async fn serve_socket(
    handle: &ControllerHandle,
    paths: &AppPaths,
    listener: Option<UnixListener>,
    socket_error: Option<String>,
    stop: &CancellationToken,
) {
    let listener = match listener.map(|l| private(l, paths)) {
        Some(Ok(listener)) => listener,
        failed => {
            let reason = match (failed, socket_error, paths.socket_file()) {
                (Some(Err(e)), ..) => e.to_string(),
                (_, Some(reason), _) => reason,
                (.., Err(e)) => e.to_string(),
                _ => "the socket could not be created".into(),
            };
            let error = ApiError::new(
                ErrorCode::Io,
                format!("the command line and the MCP bridge cannot reach the app: {reason}"),
            )
            .hint("use MCP over HTTP, or a home folder with a shorter path");
            handle.send(Input::Problem(Source::Socket, Some(error)));
            return;
        }
    };
    let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let accepted = async {
            // The semaphore is never closed.
            let permit = limit.clone().acquire_owned().await.ok();
            (permit, listener.accept().await)
        };
        let (permit, accepted) = tokio::select! {
            accepted = accepted => accepted,
            () = stop.cancelled() => return,
        };
        match accepted {
            Ok((stream, _)) => {
                let (handle, stop) = (handle.clone(), stop.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(e) = connection(stream, &handle, &stop).await {
                        tracing::debug!("control socket client: {e}");
                    }
                });
            }
            Err(e) => {
                tracing::warn!("control socket: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

fn private(listener: UnixListener, paths: &AppPaths) -> io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(path) = paths.socket_file() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    listener.set_nonblocking(true)?;
    tokio::net::UnixListener::from_std(listener)
}

async fn connection(
    stream: UnixStream,
    handle: &ControllerHandle,
    stop: &CancellationToken,
) -> io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut patience = FIRST_REQUEST_TIMEOUT;
    loop {
        let mut line = Vec::new();
        let mut limited = (&mut reader).take(MAX_REQUEST_BYTES);
        tokio::time::timeout(patience, limited.read_until(b'\n', &mut line)).await??;
        if line.is_empty() {
            return Ok(());
        }
        patience = IDLE_TIMEOUT;
        let complete = line.ends_with(b"\n");
        let answer = match protocol::decode_call(&line) {
            Ok(call) => {
                // A client that gave up must not change anything any more.
                if call.request.is_mutating() && is_closed(&mut reader).await {
                    return Ok(());
                }
                let waits = matches!(call.request, Request::WaitForMessages(_));
                let answer = async {
                    let config = handle.watch_config().borrow().clone();
                    protocol::read_only(call.client, &call.request, &config)?;
                    handle
                        .call(call.request, call.client, stop.cancelled())
                        .await
                };
                tokio::select! {
                    answer = answer => answer,
                    // Nobody reads the answer of this long poll any more.
                    () = closed(&mut reader), if waits => return Ok(()),
                }
            }
            Err(error) => Err(error),
        };
        let answer = protocol::encode(&Answer::from(answer)).map_err(io::Error::other)?;
        tokio::time::timeout(WRITE_TIMEOUT, write.write_all(&answer)).await??;
        // The rest of a line that is too long cannot be read as a request.
        if !complete {
            return Ok(());
        }
    }
}

/// Completes when the client is gone. A next request that is already there is not touched.
async fn closed(reader: &mut (impl AsyncBufRead + Unpin)) {
    if reader.fill_buf().await.is_ok_and(|data| !data.is_empty()) {
        std::future::pending().await
    }
}

async fn is_closed(reader: &mut (impl AsyncBufRead + Unpin)) -> bool {
    // Lets the runtime see what happened on the socket.
    tokio::task::yield_now().await;
    tokio::select! {
        biased;
        () = closed(reader) => true,
        () = std::future::ready(()) => false,
    }
}

// ---------- HTTP ----------

/// What makes a new server necessary. `access` is read for each request instead.
fn endpoint(config: &McpConfig) -> (bool, u16, bool) {
    (config.enabled, config.port, config.require_token)
}

async fn supervise_http(handle: &ControllerHandle, paths: &AppPaths, stop: &CancellationToken) {
    let report = |state, url: Option<&str>, detail: Option<String>| {
        handle.send(Input::McpHttp(McpHttpStatus {
            state,
            url: url.map(ToOwned::to_owned),
            detail,
        }));
    };
    let mut configs = handle.watch_config();
    while !stop.is_cancelled() {
        let current = endpoint(&configs.borrow_and_update().mcp);
        let (enabled, port, require_token) = current;
        let changed = async {
            // An error means that the controller is gone: wait for `stop` then.
            if configs
                .wait_for(|c| endpoint(&c.mcp) != current)
                .await
                .is_err()
            {
                stop.cancelled().await;
            }
        };
        tokio::pin!(changed);
        if !enabled {
            report(McpHttpState::Disabled, None, None);
            tokio::select! { () = &mut changed => {}, () = stop.cancelled() => {} }
            continue;
        }
        let url = format!("http://127.0.0.1:{port}/mcp");
        // Before "listening" is reported, so that a client finds the token file.
        let guard = if require_token {
            token::load_or_create(paths).map(|token| {
                let paths = paths.clone();
                Some(Arc::new(TokenGuard { token, paths }))
            })
        } else {
            Ok(None)
        };
        let bound = match guard {
            Ok(guard) => TcpListener::bind(("127.0.0.1", port))
                .await
                .map(|listener| (listener, guard)),
            Err(e) => Err(io::Error::other(format!("token file: {e}"))),
        };
        let failure = match bound {
            Ok((listener, guard)) => {
                report(McpHttpState::Listening, Some(&url), None);
                // `closing` stops new connections and ends the long polls; the answers still go out,
                // also the one to the update_config that caused all this. `kill` cuts what is left.
                let (closing, kill) = (CancellationToken::new(), CancellationToken::new());
                let server = serve_http(
                    listener,
                    handle.clone(),
                    guard,
                    closing.clone(),
                    kill.clone(),
                );
                tokio::pin!(server);
                tokio::select! {
                    result = &mut server => result.err().map(|e| e.to_string()),
                    () = async { tokio::select! {
                        () = &mut changed => {}
                        () = stop.cancelled() => {}
                    } } => {
                        closing.cancel();
                        if tokio::time::timeout(DRAIN, &mut server).await.is_err() {
                            kill.cancel();
                            let _ = tokio::time::timeout(DRAIN, &mut server).await;
                        }
                        continue;
                    }
                }
            }
            // Never another port: clients are registered with this address.
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                let detail = format!(
                    "another program uses port {port}; trying again every {} s. The MCP bridge and the command line still work. Set mcp.port to use another port",
                    RETRY.as_secs()
                );
                report(McpHttpState::PortBusy, None, Some(detail));
                None
            }
            Err(e) => Some(format!("127.0.0.1:{port}: {e}")),
        };
        if let Some(reason) = failure {
            tracing::error!("MCP over HTTP: {reason}");
            report(McpHttpState::Error, None, Some(reason));
        }
        tokio::select! {
            () = &mut changed => {}
            () = stop.cancelled() => {}
            () = tokio::time::sleep(RETRY) => {}
        }
    }
    report(McpHttpState::Disabled, None, None);
}

async fn serve_http(
    listener: TcpListener,
    handle: ControllerHandle,
    guard: Option<Arc<TokenGuard>>,
    closing: CancellationToken,
    kill: CancellationToken,
) -> io::Result<()> {
    // The Host header must be localhost, 127.0.0.1 or ::1 by default, against DNS rebinding.
    let config = StreamableHttpServerConfig::default()
        // Without sessions, clients survive a restart of the app.
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_HTTP_BODY_BYTES)
        // The list of allowed origins is empty: a request from a web page is refused.
        .enforce_origin_validation()
        .with_cancellation_token(kill);
    let backend = Backend::App {
        handle,
        closing: closing.clone(),
    };
    let service = StreamableHttpService::new(
        move || Ok(McpServer::new(backend.clone())),
        LocalSessionManager::default().into(),
        config,
    );
    let router = axum::Router::new()
        .route_service("/mcp", service)
        .layer(middleware::from_fn(
            move |request: HttpRequest, next: Next| {
                let guard = guard.clone();
                async move {
                    match guard {
                        Some(guard) if !guard.allows(&request) => unauthorized(),
                        _ => tokio::time::timeout(HTTP_REQUEST_TIMEOUT, answer(request, next))
                            .await
                            .unwrap_or_else(|_| StatusCode::REQUEST_TIMEOUT.into_response()),
                    }
                }
            },
        ));
    serve_connections(listener, router, &closing).await;
    Ok(())
}

/// Passes on a request that is complete and whose client still waits. One that gave up while the app
/// was busy must not change anything any more.
async fn answer(request: HttpRequest, next: Next) -> HttpResponse {
    let client = request.extensions().get::<HttpClient>().cloned();
    let (parts, body) = request.into_parts();
    if body.size_hint().lower() > MAX_HTTP_BODY_BYTES as u64 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    // The other error is a client that left in the middle, and it reads no answer.
    let Ok(body) = axum::body::to_bytes(body, MAX_HTTP_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    if let Some(client) = client
        && client.is_gone()
    {
        tracing::debug!("MCP over HTTP: a request was dropped, because its client is gone");
        return StatusCode::BAD_REQUEST.into_response();
    }
    next.run(HttpRequest::from_parts(parts, body.into())).await
}

/// The connection of one client, shared by hyper and the handler of its requests. Both run in the
/// same task, so nobody ever waits for the lock.
#[derive(Clone)]
struct HttpClient(Arc<Mutex<TcpStream>>);

impl HttpClient {
    fn stream(&self) -> MutexGuard<'_, TcpStream> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closed or reset by the client. Like hyper, this takes a client that only ends its own
    /// direction for one that is gone.
    fn is_gone(&self) -> bool {
        // Asks the system: tokio knows only what it saw before it began with the waiting requests. The
        // copy of the socket does not block either.
        let Ok(socket) = self.stream().as_fd().try_clone_to_owned() else {
            return false;
        };
        match std::net::TcpStream::from(socket).peek(&mut [0]) {
            Ok(n) => n == 0,
            Err(error) => !matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ),
        }
    }
}

/// What hyper reads and writes. An answer that makes no progress for [`WRITE_TIMEOUT`] ends the
/// connection; hyper has no such limit.
struct HttpStream {
    client: HttpClient,
    /// Only counts while `blocked`.
    give_up: Pin<Box<Sleep>>,
    blocked: bool,
}

impl HttpStream {
    fn new(client: HttpClient) -> Self {
        Self {
            client,
            give_up: Box::pin(tokio::time::sleep(WRITE_TIMEOUT)),
            blocked: false,
        }
    }

    fn progress<T>(
        &mut self,
        cx: &mut Context<'_>,
        result: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if result.is_ready() {
            self.blocked = false;
            return result;
        }
        if !std::mem::replace(&mut self.blocked, true) {
            self.give_up.as_mut().reset(Instant::now() + WRITE_TIMEOUT);
        }
        ready!(self.give_up.as_mut().poll(cx));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl AsyncRead for HttpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.client.stream()).poll_read(cx, buf)
    }
}

impl AsyncWrite for HttpStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut *self.client.stream()).poll_write(cx, buf);
        self.progress(cx, result)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut *self.client.stream()).poll_write_vectored(cx, bufs);
        self.progress(cx, result)
    }

    fn is_write_vectored(&self) -> bool {
        self.client.stream().is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.client.stream()).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.client.stream()).poll_shutdown(cx)
    }
}

/// For a client above the limit. Without an answer its request would wait unseen in the queue of the
/// system, and could be carried out long after the client gave up.
fn refusal() -> String {
    let text = format!(
        "{MAX_HTTP_CONNECTIONS} HTTP connections are in use and nothing was done; try again in a moment, or use the bridge: opencomm mcp\n"
    );
    format!(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nRetry-After: 1\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )
}

async fn refuse(mut stream: TcpStream) {
    let refusal = async {
        stream.write_all(refusal().as_bytes()).await?;
        stream.shutdown().await?;
        // Closing while something is unread would reset the connection and take the answer away.
        let mut rest = stream.take(2 * MAX_HTTP_BODY_BYTES as u64);
        tokio::io::copy(&mut rest, &mut tokio::io::sink()).await
    };
    let _ = tokio::time::timeout(REFUSAL_TIMEOUT, refusal).await;
}

/// Like `axum::serve`, which has no limits: any local program could open so many connections, or
/// leave them open without a request, that the app has no files left for its log.
async fn serve_connections(
    listener: TcpListener,
    router: axum::Router,
    closing: &CancellationToken,
) {
    let limit = Arc::new(Semaphore::new(MAX_HTTP_CONNECTIONS));
    let refusals = Arc::new(Semaphore::new(MAX_REFUSALS));
    let mut connections = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = closing.cancelled() => break,
        };
        // Forgets the connections that ended.
        while connections.try_join_next().is_some() {}
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(e) => {
                tracing::warn!("MCP over HTTP: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            // With even more of them at once there is no time to wait until the client has read it.
            if let Ok(permit) = refusals.clone().try_acquire_owned() {
                connections.spawn(async move {
                    let _permit = permit;
                    refuse(stream).await;
                });
            } else if let Ok(mut stream) = stream.into_std() {
                let _ = stream.write(refusal().as_bytes());
            }
            continue;
        };
        let client = HttpClient(Arc::new(Mutex::new(stream)));
        let stream = TokioIo::new(HttpStream::new(client.clone()));
        let router = router.clone().layer(Extension(client));
        let (service, closing) = (TowerToHyperService::new(router), closing.clone());
        connections.spawn(async move {
            let _permit = permit;
            let connection = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HTTP_HEADER_TIMEOUT)
                .serve_connection(stream, service);
            tokio::pin!(connection);
            let result = tokio::select! {
                result = &mut connection => result,
                () = closing.cancelled() => {
                    connection.as_mut().graceful_shutdown();
                    connection.await
                }
            };
            if let Err(e) = result {
                tracing::debug!("MCP over HTTP: {e}");
            }
        });
    }
    // New clients must not wait for the last answers.
    drop(listener);
    while connections.join_next().await.is_some() {}
}

struct TokenGuard {
    /// Used while the file is missing or damaged.
    token: String,
    paths: AppPaths,
}

impl TokenGuard {
    fn allows(&self, request: &HttpRequest) -> bool {
        let given = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim());
        let Some(given) = given else {
            return false;
        };
        // Read each time: a user who replaces the file shuts out the old token at once.
        match token::load(&self.paths) {
            Some(token) => token::matches(given, &token),
            None => token::matches(given, &self.token),
        }
    }
}

/// Ends the connection, so that nobody without the token keeps one of the few there are.
fn unauthorized() -> HttpResponse {
    (
        StatusCode::UNAUTHORIZED,
        [
            (header::WWW_AUTHENTICATE, "Bearer"),
            (header::CONNECTION, "close"),
        ],
        "missing or wrong token; see: opencomm mcp token",
    )
        .into_response()
}
