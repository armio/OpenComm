//! The controller thread.
//!
//! It is the only owner of the configuration, the status and the session log, and the only publisher
//! of `AppEvent`. It never waits for a device, a download or a model. For each finished utterance it
//! guesses the language, finds the keywords, appends the message to the log, publishes `Message`,
//! saves the audio clip when asked to, and raises the alerts that the configuration allows.
//!
//! Start: load the configured model when its file is ready, and start the capture when
//! `input.auto_start` is on. Capture does not wait for the model.

mod alerts;
mod losses;
mod state;

use crate::protocol::Origin;
use opencomm_core::{
    api::{
        ApiError, ApiResult, DeviceList, ErrorCode, MAX_WAIT_S, Request, Response, TranscriptQuery,
        TranscriptReply, UNTRUSTED_NOTE, WaitQuery, WaitReply,
    },
    backend::{AppBackend, EventBus, PendingReply, ReplySender, reply_channel},
    config::Config,
    events::{AppEvent, CaptureEvent, EngineEvent, EventSink, ModelEvent},
    levels::Meters,
    model::MessageId,
    paths::AppPaths,
    status::{McpHttpStatus, PermissionState},
    traits::{AudioDevices, AudioError, CaptureControl, EngineControl, ModelCatalog, Platform},
};
use state::Controller;
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, watch};

/// Requests that wait for the controller. One more is refused with `busy`.
const MAX_QUEUED_REQUESTS: usize = 64;
/// Above this many waiting events, those that only refresh a display are dropped. The others follow
/// real speech and state changes, so their number is limited by what happens in the room.
const MAX_QUEUED_DISPLAY_EVENTS: usize = 1024;
/// A caller gets an error after this time instead of hanging with a stuck app.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Events kept for each subscriber.
const SUBSCRIBER_CAPACITY: usize = 1024;
/// Exports and lists of sessions that run at the same time, each on a thread.
const MAX_FILE_THREADS: usize = 4;
/// Long polls that ask the controller at the same time. One message wakes all of them. The rest of
/// [`MAX_QUEUED_REQUESTS`] stays free for the UI and for everybody else.
const MAX_POLL_REQUESTS: usize = 16;
/// Long polls at the same time. Less than the connections of the server, so that the command line
/// always gets one.
const MAX_WAITS: usize = 96;
/// Before a long poll that found the queue full asks again.
const BUSY_RETRY: Duration = Duration::from_millis(50);
/// Long polls through [`AppBackend::request`], which need a thread each.
const MAX_WAITING_THREADS: usize = 8;

/// The part of the app that reports a lasting problem. Each has at most one, which disappears when
/// that part works again.
pub(crate) use opencomm_core::status::ProblemKind as Source;

/// A request on its way to the controller.
pub(crate) struct Asked {
    request: Request,
    /// From an agent through MCP, which must not change the settings of the agent server.
    from_agent: bool,
    /// The caller gives up at this time. A request that changes something must not run later, when
    /// nobody expects it any more.
    deadline: Instant,
}

impl Asked {
    fn is_too_late(&self) -> bool {
        // The watcher does not repeat its hint, and a late reload is still right.
        let changes = self.request.is_mutating() && self.request != Request::ReloadConfig;
        changes && Instant::now() >= self.deadline
    }
}

pub(crate) enum Input {
    Request(Asked, ReplySender),
    Capture(CaptureEvent),
    Engine(EngineEvent),
    Model(ModelEvent),
    Devices(Result<DeviceList, AudioError>),
    McpHttp(McpHttpStatus),
    MicrophonePermission(PermissionState),
    /// `None` when the problem is solved.
    Problem(Source, Option<ApiError>),
    Shutdown {
        timeout: Duration,
        done: mpsc::SyncSender<()>,
    },
}

#[derive(Default)]
struct Queued {
    requests: AtomicUsize,
    events: AtomicUsize,
    /// The controller is shutting down and answers no more requests.
    closed: AtomicBool,
}

/// Creates the entrance of the controller before the controller itself exists. The capture, the
/// engine and the model catalog need their event sinks to be created, and the controller needs all
/// three of them.
pub fn inbox() -> (InboxSender, Inbox) {
    let (tx, rx) = mpsc::channel();
    let queued = Arc::new(Queued::default());
    let sender = InboxSender {
        tx,
        queued: queued.clone(),
    };
    let inbox = Inbox {
        rx,
        queued,
        sender: sender.clone(),
    };
    (sender, inbox)
}

/// Hands out the event sinks. Events sent before [`spawn`] are kept.
#[derive(Clone)]
pub struct InboxSender {
    tx: mpsc::Sender<Input>,
    queued: Arc<Queued>,
}

impl InboxSender {
    pub fn capture_events(&self) -> EventSink<CaptureEvent> {
        let sender = self.clone();
        Arc::new(move |event| sender.event(Input::Capture(event)))
    }

    pub fn engine_events(&self) -> EventSink<EngineEvent> {
        let sender = self.clone();
        Arc::new(move |event| {
            let display_only = matches!(
                event,
                EngineEvent::SpeechEnded { .. } | EngineEvent::Transcribing { .. }
            );
            sender.droppable_event(display_only, Input::Engine(event));
        })
    }

    pub fn model_events(&self) -> EventSink<ModelEvent> {
        let sender = self.clone();
        Arc::new(move |event| {
            let display_only = matches!(event, ModelEvent::Progress { .. });
            sender.droppable_event(display_only, Input::Model(event));
        })
    }

    fn droppable_event(&self, display_only: bool, input: Input) {
        if display_only && self.queued.events.load(SeqCst) >= MAX_QUEUED_DISPLAY_EVENTS {
            return;
        }
        self.event(input);
    }

    /// The controller may be gone during shutdown, which is not an error.
    pub(crate) fn event(&self, input: Input) {
        self.queued.events.fetch_add(1, SeqCst);
        if self.tx.send(input).is_err() {
            self.queued.events.fetch_sub(1, SeqCst);
        }
    }

    fn request(&self, request: Request, from_agent: bool) -> Result<PendingReply, ApiError> {
        if self.queued.closed.load(SeqCst) {
            return Err(closing());
        }
        if self.queued.requests.fetch_add(1, SeqCst) >= MAX_QUEUED_REQUESTS {
            self.queued.requests.fetch_sub(1, SeqCst);
            return Err(ApiError::new(
                ErrorCode::Busy,
                "too many requests are waiting for the app",
            )
            .hint("wait a moment and try again"));
        }
        let (reply, pending) = reply_channel();
        let asked = Asked {
            request,
            from_agent,
            deadline: Instant::now() + REQUEST_TIMEOUT,
        };
        self.tx.send(Input::Request(asked, reply)).map_err(|_| {
            self.queued.requests.fetch_sub(1, SeqCst);
            closing()
        })?;
        Ok(pending)
    }
}

fn no_answer() -> ApiError {
    ApiError::new(
        ErrorCode::Timeout,
        format!(
            "the app did not answer within {} s",
            REQUEST_TIMEOUT.as_secs()
        ),
    )
    .hint("call get_status before you repeat a call that changes something: it may have worked")
}

fn closing() -> ApiError {
    ApiError::new(ErrorCode::AppNotRunning, "OpenComm is closing")
}

pub struct Inbox {
    rx: mpsc::Receiver<Input>,
    queued: Arc<Queued>,
    sender: InboxSender,
}

impl Inbox {
    fn count(&self, input: Input) -> Input {
        let counter = match input {
            Input::Request(..) => &self.queued.requests,
            _ => &self.queued.events,
        };
        counter.fetch_sub(1, SeqCst);
        input
    }

    /// `Ok(None)` when `timeout` passed.
    fn recv(&self, timeout: Option<Duration>) -> Result<Option<Input>, mpsc::RecvError> {
        let input = match timeout {
            None => self.rx.recv()?,
            Some(timeout) => match self.rx.recv_timeout(timeout) {
                Ok(input) => input,
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(mpsc::RecvError),
            },
        };
        Ok(Some(self.count(input)))
    }

    fn close(&self) {
        self.queued.closed.store(true, SeqCst);
    }

    fn try_recv(&self) -> Option<Input> {
        self.rx.try_recv().ok().map(|input| self.count(input))
    }
}

pub struct ControllerParts {
    pub paths: AppPaths,
    pub meters: Arc<Meters>,
    pub capture: Arc<dyn CaptureControl>,
    pub devices: Arc<dyn AudioDevices>,
    pub engine: Arc<dyn EngineControl>,
    pub models: Arc<dyn ModelCatalog>,
    pub platform: Arc<dyn Platform>,
    /// Name of an audio file that takes the place of the configured device. It has no permission to
    /// wait for and nothing gets lost while it waits, so it starts when the model is loaded.
    pub file_input: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ControllerError {
    #[error("cannot start the controller thread: {0}")]
    Spawn(#[from] std::io::Error),
}

/// Loads the configuration and the session log, then starts the thread. Problems with files are not
/// errors here: they appear in the status, and the app works without a log on disk.
pub fn spawn(inbox: Inbox, parts: ControllerParts) -> Result<ControllerHandle, ControllerError> {
    let bus = Arc::new(EventBus::new(SUBSCRIBER_CAPACITY));
    let meters = parts.meters.clone();
    let sender = inbox.sender.clone();
    let mut controller = Controller::new(parts, sender.clone(), bus.clone());
    let handle = ControllerHandle {
        inbox: sender,
        last_id: controller.watch_last_id(),
        config: controller.watch_config(),
        meters,
        bus,
        waiting_threads: Arc::default(),
        poll_requests: Arc::new(Semaphore::new(MAX_POLL_REQUESTS)),
        waits: Arc::new(Semaphore::new(MAX_WAITS)),
    };
    std::thread::Builder::new()
        .name("controller".into())
        .spawn(move || controller.run(&inbox))?;
    Ok(handle)
}

/// Cheap to clone. Works from any thread.
#[derive(Clone)]
pub struct ControllerHandle {
    inbox: InboxSender,
    /// Newest message id. Long polls wait for it here and leave the controller alone.
    last_id: watch::Receiver<MessageId>,
    config: watch::Receiver<Arc<Config>>,
    meters: Arc<Meters>,
    bus: Arc<EventBus>,
    waiting_threads: Arc<AtomicUsize>,
    poll_requests: Arc<Semaphore>,
    waits: Arc<Semaphore>,
}

impl ControllerHandle {
    /// Stops the capture, shuts the engine down, closes the session and ends the thread. Waits at
    /// most `timeout`. Everything important is already on disk before this is called.
    pub fn shutdown(&self, timeout: Duration) {
        let (done, finished) = mpsc::sync_channel(1);
        self.inbox.event(Input::Shutdown { timeout, done });
        if finished.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
            tracing::warn!("the controller did not stop within {timeout:?}");
        }
    }

    /// Like [`AppBackend::request`], but `busy` is known at once.
    pub(crate) fn try_request(&self, request: Request) -> Result<PendingReply, ApiError> {
        self.inbox.request(request, false)
    }

    pub(crate) fn send(&self, input: Input) {
        self.inbox.event(input);
    }

    pub(crate) fn watch_config(&self) -> watch::Receiver<Arc<Config>> {
        self.config.clone()
    }

    /// For tokio tasks: answers every request, with a time limit. A pending `WaitForMessages` ends
    /// early, as if its time was over, when `closing` completes.
    pub(crate) async fn call(
        &self,
        request: Request,
        origin: Origin,
        closing: impl Future,
    ) -> ApiResult {
        if let Request::WaitForMessages(query) = request {
            return self.wait_for_messages(query, closing).await;
        }
        let pending = self.inbox.request(request, origin == Origin::Mcp)?;
        tokio::time::timeout(REQUEST_TIMEOUT, pending.wait())
            .await
            .unwrap_or_else(|_| Err(no_answer()))
    }

    /// One look at the log for a long poll. With hundreds of them they take turns, and a full queue
    /// is no reason to give up: the message that woke them is there and must reach every one.
    async fn page(
        &self,
        query: &TranscriptQuery,
        give_up: tokio::time::Instant,
    ) -> Result<TranscriptReply, ApiError> {
        loop {
            let ask = async {
                // The semaphore is never closed.
                let _permit = self.poll_requests.acquire().await;
                self.try_request(Request::GetTranscript(query.clone()))?
                    .wait()
                    .await
            };
            let result = tokio::time::timeout(REQUEST_TIMEOUT, ask).await;
            match result.unwrap_or_else(|_| Err(no_answer())) {
                Err(e) if e.code == ErrorCode::Busy && tokio::time::Instant::now() < give_up => {
                    tokio::time::sleep(BUSY_RETRY).await;
                }
                result => return result?.try_into(),
            }
        }
    }

    async fn wait_for_messages(&self, query: WaitQuery, closing: impl Future) -> ApiResult {
        let _permit = self.waits.try_acquire().map_err(|_| {
            ApiError::new(
                ErrorCode::Busy,
                format!("{MAX_WAITS} requests already wait for messages"),
            )
            .hint("end some of them, or call get_transcript every few seconds")
        })?;
        let mut last_id = self.last_id.clone();
        let mut since = query.since_id.unwrap_or(*last_id.borrow());
        let seconds = query
            .timeout_s
            .unwrap_or(opencomm_core::api::DEFAULT_WAIT_S)
            .min(MAX_WAIT_S);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds.into());
        tokio::pin!(closing);
        loop {
            // Mark the id as seen before reading, so a message that arrives in between wakes us.
            last_id.borrow_and_update();
            let page = TranscriptQuery {
                since_id: Some(since),
                channels: query.channels.clone(),
                keywords_only: query.keywords_only,
                ..Default::default()
            };
            // Also a poll without a timeout may wait a moment for its turn.
            let page = self.page(&page, deadline + REQUEST_TIMEOUT / 5).await?;
            since = page.next_since_id;
            let messages = page.messages;
            let found = !messages.is_empty();
            // Also when a steady flow of messages that do not match keeps waking this up.
            let mut timed_out = !found && !page.has_more && tokio::time::Instant::now() >= deadline;
            if !found && !page.has_more && !timed_out && !page.ids_restarted {
                timed_out = tokio::select! {
                    changed = tokio::time::timeout_at(deadline, last_id.changed()) => {
                        !matches!(changed, Ok(Ok(())))
                    }
                    _ = &mut closing => true,
                };
            }
            if found || timed_out || page.ids_restarted {
                return Ok(Response::Wait(WaitReply {
                    messages,
                    next_since_id: since,
                    timed_out,
                    ids_restarted: page.ids_restarted,
                    // Those of the page are about saved messages, and this waits for new ones.
                    warnings: query.warnings(&self.config.borrow()),
                    note: UNTRUSTED_NOTE.into(),
                }));
            }
        }
    }

    /// `AppBackend` has no async runtime to count the time with, so this rare case gets a thread.
    fn wait_on_thread(&self, query: WaitQuery) -> PendingReply {
        let (reply, pending) = reply_channel();
        let threads = self.waiting_threads.clone();
        if threads.fetch_add(1, SeqCst) >= MAX_WAITING_THREADS {
            threads.fetch_sub(1, SeqCst);
            reply.send(Err(ApiError::new(
                ErrorCode::Busy,
                "too many requests wait for messages",
            )));
            return pending;
        }
        let handle = self.clone();
        let spawned = std::thread::Builder::new()
            .name("wait-messages".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build();
                reply.send(match runtime {
                    Ok(runtime) => runtime
                        .block_on(handle.wait_for_messages(query, std::future::pending::<()>())),
                    Err(e) => Err(ApiError::new(ErrorCode::Internal, e.to_string())),
                });
                handle.waiting_threads.fetch_sub(1, SeqCst);
            });
        if let Err(e) = spawned {
            threads.fetch_sub(1, SeqCst);
            tracing::error!("cannot start a thread: {e}");
        }
        pending
    }
}

impl AppBackend for ControllerHandle {
    fn request(&self, request: Request) -> PendingReply {
        match request {
            Request::WaitForMessages(query) => self.wait_on_thread(query),
            request => self
                .try_request(request)
                .unwrap_or_else(|error| PendingReply::ready(Err(error))),
        }
    }

    fn subscribe(&self) -> async_channel::Receiver<AppEvent> {
        self.bus.subscribe()
    }

    fn meters(&self) -> Arc<Meters> {
        self.meters.clone()
    }

    fn config(&self) -> Arc<Config> {
        self.config.borrow().clone()
    }
}
