//! The thread that calls into the audio driver. A driver can block for ever, so the supervisor
//! never calls it itself: it asks this thread, waits as long as it likes, and can walk away.

use crate::{capture::OpenerFactory, stream::Opener};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc::{Sender, channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Job = Box<dyn FnOnce(&mut dyn Opener) + Send>;

/// Runs its calls one after the other. Dropping it lets the thread end after the last call, without
/// waiting for it.
pub struct Driver {
    jobs: Sender<Job>,
    unfinished: Arc<AtomicUsize>,
    /// `None` when the thread could not be started. Then every call counts as crashed.
    thread: Option<JoinHandle<()>>,
    pub ignores_device: bool,
    pub uses_devices: bool,
    /// Ids and names of the device that the calls are about.
    pub device: Vec<String>,
}

impl Driver {
    pub fn new(factory: &OpenerFactory) -> Self {
        let mut opener = factory();
        let (ignores_device, uses_devices) = (opener.ignores_device(), opener.uses_devices());
        let (jobs, queue) = channel::<Job>();
        let thread = thread::Builder::new()
            .name("audio-driver".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(move || {
                    for job in queue {
                        job(&mut *opener);
                    }
                }));
                if result.is_err() {
                    tracing::error!("a call into the audio driver crashed");
                }
            })
            .inspect_err(|error| tracing::error!(%error, "cannot start a thread"))
            .ok();
        Self {
            jobs,
            unfinished: Arc::default(),
            thread,
            ignores_device,
            uses_devices,
            device: vec![],
        }
    }

    pub fn ask<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut dyn Opener) -> T + Send + 'static,
    ) -> Call<T> {
        let slot = Arc::new(Mutex::new(Slot::Waiting));
        let (answer, unfinished) = (slot.clone(), Unfinished::new(&self.unfinished));
        // An error means that the thread crashed. The slot is then dropped, which `poll` sees.
        let _ = self.jobs.send(Box::new(move |opener| {
            let _unfinished = unfinished;
            let value = work(opener);
            let mut slot = answer.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(*slot, Slot::Abandoned) {
                // Nobody waits any more. A stream that opened too late is closed here.
                drop(slot);
                drop(value);
            } else {
                *slot = Slot::Done(value);
            }
        }));
        Call {
            slot,
            jobs: self.jobs.clone(),
        }
    }

    /// A call has not returned yet.
    pub fn is_busy(&self) -> bool {
        self.is_alive() && self.unfinished.load(SeqCst) > 0
    }

    pub fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

/// Counts one call until it returned, also when it panics.
struct Unfinished(Arc<AtomicUsize>);

impl Unfinished {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, SeqCst);
        Self(count.clone())
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

enum Slot<T> {
    Waiting,
    Done(T),
    Abandoned,
}

pub enum Poll<T> {
    Waiting,
    Done(T),
    /// The call panicked, or its thread is gone.
    Crashed,
}

/// A call that may still run. When it is dropped, its result is thrown away on the driver thread,
/// because closing a stream can block too.
pub struct Call<T: Send + 'static> {
    slot: Arc<Mutex<Slot<T>>>,
    jobs: Sender<Job>,
}

impl<T: Send + 'static> Call<T> {
    pub fn poll(&self) -> Poll<T> {
        // Before the look at the slot: the thread fills it first and lets go of it afterwards.
        let alone = Arc::strong_count(&self.slot) == 1;
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*slot, Slot::Waiting) {
            return if alone { Poll::Crashed } else { Poll::Waiting };
        }
        match std::mem::replace(&mut *slot, Slot::Abandoned) {
            Slot::Done(value) => Poll::Done(value),
            Slot::Waiting | Slot::Abandoned => Poll::Crashed,
        }
    }

    /// False when the call did not return in time.
    pub fn wait(&self, limit: Duration) -> bool {
        let start = Instant::now();
        while matches!(self.poll(), Poll::Waiting) {
            if start.elapsed() >= limit {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
        true
    }
}

impl<T: Send + 'static> Drop for Call<T> {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let old = std::mem::replace(&mut *slot, Slot::Abandoned);
        drop(slot);
        if let Slot::Done(value) = old {
            let _ = self.jobs.send(Box::new(move |_| drop(value)));
        }
    }
}
