//! The one interface the UI uses, and the two channel types behind it.

use crate::{
    api::{ApiError, ApiResult, ErrorCode, Request},
    config::Config,
    events::AppEvent,
    levels::Meters,
};
use async_channel::TrySendError;
use std::{
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::Poll,
};

/// What the UI sees of the app. The controller implements it for the real app; the UI crate has a
/// demo implementation.
///
/// No method blocks, so all of them may be called on the GPUI main thread.
pub trait AppBackend: Send + Sync + 'static {
    /// Queues a request. A full queue gives an immediate `busy` error in the reply.
    fn request(&self, request: Request) -> PendingReply;

    /// Events from now on. The channel is bounded: a slow reader gets [`AppEvent::Lagged`] instead
    /// of slowing down the app. Drain it in one task and handle the events in batches. Read the
    /// status after subscribing, not before, so that nothing is missed in between.
    fn subscribe(&self) -> async_channel::Receiver<AppEvent>;

    /// Read them from a timer. They must never cause chat rows to render.
    fn meters(&self) -> Arc<Meters>;

    /// The active configuration. Cheap: a pointer copy.
    fn config(&self) -> Arc<Config>;
}

/// The answer to one request. Dropping it does not cancel the request.
#[must_use = "errors are only visible in the reply"]
pub struct PendingReply(async_channel::Receiver<ApiResult>);

/// Answers one request. Dropping it without an answer gives the caller an `internal` error.
pub struct ReplySender(async_channel::Sender<ApiResult>);

/// A oneshot channel that needs no async runtime.
pub fn reply_channel() -> (ReplySender, PendingReply) {
    let (tx, rx) = async_channel::bounded(1);
    (ReplySender(tx), PendingReply(rx))
}

impl ReplySender {
    /// Never blocks. The caller may be gone, which is not an error.
    pub fn send(self, result: ApiResult) {
        let _ = self.0.try_send(result);
    }
}

impl PendingReply {
    /// A reply that is already known.
    pub fn ready(result: ApiResult) -> Self {
        let (tx, rx) = reply_channel();
        tx.send(result);
        rx
    }

    /// Works on every executor: GPUI, tokio, or none.
    pub async fn wait(self) -> ApiResult {
        self.0.recv().await.unwrap_or_else(|_| Err(unanswered()))
    }

    /// Like [`wait`](Self::wait), but gives up with `timeout` when `timer` completes first. The
    /// caller brings the timer of its own executor.
    pub async fn wait_or(self, timer: impl Future<Output = ()>) -> ApiResult {
        let mut answer = std::pin::pin!(self.wait());
        let mut timer = std::pin::pin!(timer);
        std::future::poll_fn(|cx| {
            if let Poll::Ready(result) = answer.as_mut().poll(cx) {
                return Poll::Ready(result);
            }
            timer.as_mut().poll(cx).map(|()| {
                Err(ApiError::new(
                    ErrorCode::Timeout,
                    "the app did not answer in time",
                ))
            })
        })
        .await
    }

    /// For plain threads. Never call it on the GPUI main thread or inside an async runtime.
    pub fn wait_blocking(self) -> ApiResult {
        self.0.recv_blocking().unwrap_or_else(|_| Err(unanswered()))
    }
}

fn unanswered() -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "the request was dropped without an answer",
    )
}

struct Subscriber {
    tx: async_channel::Sender<AppEvent>,
    missed: u64,
}

/// Sends each event to all subscribers without ever waiting for one.
pub struct EventBus {
    subscribers: Mutex<Vec<Subscriber>>,
    capacity: usize,
}

impl EventBus {
    /// `capacity` events are kept for each subscriber.
    pub fn new(capacity: usize) -> Self {
        Self {
            subscribers: Mutex::default(),
            capacity: capacity.max(2),
        }
    }

    pub fn subscribe(&self) -> async_channel::Receiver<AppEvent> {
        let (tx, rx) = async_channel::bounded(self.capacity);
        self.lock().push(Subscriber { tx, missed: 0 });
        rx
    }

    pub fn publish(&self, event: AppEvent) {
        self.lock().retain_mut(|subscriber| {
            if subscriber.missed > 0 {
                let missed = subscriber.missed;
                match subscriber.tx.try_send(AppEvent::Lagged { missed }) {
                    Ok(()) => subscriber.missed = 0,
                    Err(TrySendError::Full(_)) => {
                        subscriber.missed += 1;
                        return true;
                    }
                    Err(TrySendError::Closed(_)) => return false,
                }
            }
            match subscriber.tx.try_send(event.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    subscriber.missed += 1;
                    true
                }
                Err(TrySendError::Closed(_)) => false,
            }
        });
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Subscriber>> {
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{Ack, Response};

    #[test]
    fn a_dropped_request_is_answered_with_an_error() {
        let (tx, reply) = reply_channel();
        drop(tx);
        assert_eq!(reply.wait_blocking().unwrap_err().code, ErrorCode::Internal);
        let done = Ok(Response::Ack(Ack::new("done")));
        assert_eq!(PendingReply::ready(done.clone()).wait_blocking(), done);
    }

    #[test]
    fn a_stuck_backend_gives_a_timeout_and_an_answer_wins() {
        let poll = |reply: PendingReply| {
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            std::pin::pin!(reply.wait_or(std::future::ready(()))).poll(&mut context)
        };
        let (_stuck, reply) = reply_channel();
        let Poll::Ready(Err(error)) = poll(reply) else {
            panic!("no error");
        };
        assert_eq!(error.code, ErrorCode::Timeout);
        let done = Ok(Response::Ack(Ack::new("done")));
        assert_eq!(poll(PendingReply::ready(done.clone())), Poll::Ready(done));
    }

    #[test]
    fn a_slow_subscriber_learns_how_much_it_missed() {
        let bus = EventBus::new(2);
        let (slow, gone) = (bus.subscribe(), bus.subscribe());
        drop(gone);
        for unread in 1..=5 {
            bus.publish(AppEvent::UnreadChanged(unread));
        }
        assert_eq!(slow.try_recv(), Ok(AppEvent::UnreadChanged(1)));
        assert_eq!(slow.try_recv(), Ok(AppEvent::UnreadChanged(2)));
        bus.publish(AppEvent::UnreadChanged(6));
        assert_eq!(slow.try_recv(), Ok(AppEvent::Lagged { missed: 3 }));
        assert_eq!(slow.try_recv(), Ok(AppEvent::UnreadChanged(6)));
        assert_eq!(bus.lock().len(), 1);
    }
}
