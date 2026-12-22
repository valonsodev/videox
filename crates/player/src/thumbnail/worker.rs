use super::{Precision, ThumbnailRequest};
use crate::Error;
use std::{
    fmt,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};
use videox_native::{Frame, Interrupt};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No provider or host code runs under these locks, so the data is intact.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Monotonic within a worker. Superseded IDs need not produce a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(u64);

/// A completed request, successful or not.
#[derive(Debug)]
#[non_exhaustive]
pub struct ThumbnailResult<T = Frame, E = Error> {
    /// The ID returned by [`ThumbnailWorker::request`].
    pub id: RequestId,
    /// The request as submitted.
    pub request: ThumbnailRequest,
    /// The provider's output.
    pub result: Result<T, E>,
}

/// Cooperative cancellation for the duration of a provider call.
#[derive(Default)]
pub struct Cancellation {
    cancelled: AtomicBool,
    interrupt: Mutex<Option<Interrupt>>,
}
impl fmt::Debug for Cancellation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cancellation")
            .field("cancelled", &self.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl Cancellation {
    /// Whether the current request was superseded or cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Fail with [`Error::Cancelled`] once cancelled. Call between expensive steps.
    pub fn check(&self) -> Result<(), Error> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(super) fn register(&self, interrupt: Interrupt) {
        let mut slot = lock(&self.interrupt);
        interrupt.set(self.is_cancelled());
        *slot = Some(interrupt);
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(interrupt) = lock(&self.interrupt).as_ref() {
            interrupt.set(true);
        }
    }

    fn reset(&self) {
        let mut slot = lock(&self.interrupt);
        self.cancelled.store(false, Ordering::Release);
        *slot = None;
    }
}

type Job = (RequestId, ThumbnailRequest);

struct Mailbox<T, E> {
    pending: Option<Job>,
    active: Option<Job>,
    ready: Option<ThumbnailResult<T, E>>,
    closed: bool,
}
struct Shared<T, E> {
    mailbox: Mutex<Mailbox<T, E>>,
    available: Condvar,
    cancel: Cancellation,
}

/// A single background provider with one pending request and one unread result.
/// Fast work runs to completion so continuous pointer motion cannot starve
/// previews. New positions replace pending work and cancel accurate work.
/// Dropping the handle requests shutdown without joining the provider thread.
pub struct ThumbnailWorker<T = Frame, E = Error> {
    shared: Arc<Shared<T, E>>,
    thread: std::thread::JoinHandle<()>,
    sequence: u64,
}

impl<T, E> fmt::Debug for ThumbnailWorker<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailWorker")
            .field("sequence", &self.sequence)
            .field("stopped", &self.thread.is_finished())
            .finish_non_exhaustive()
    }
}

impl<T: Send + 'static, E: Send + 'static> ThumbnailWorker<T, E> {
    /// Run a caller-defined source such as an atlas lookup or image service.
    /// Check cancellation between expensive operations. An uncooperative
    /// provider can delay subsequent requests and outlive the worker handle.
    /// `wake` runs on the worker thread after each result. Request a redraw and
    /// return.
    pub fn spawn(
        wake: impl Fn() + Send + 'static,
        mut provider: impl FnMut(ThumbnailRequest, &Cancellation) -> Result<T, E> + Send + 'static,
    ) -> Result<Self, Error> {
        let shared = Arc::new(Shared {
            mailbox: Mutex::new(Mailbox {
                pending: None,
                active: None,
                ready: None,
                closed: false,
            }),
            available: Condvar::new(),
            cancel: Cancellation::default(),
        });
        struct ExitGuard<T, E>(Arc<Shared<T, E>>);
        impl<T, E> Drop for ExitGuard<T, E> {
            fn drop(&mut self) {
                let mut mailbox = lock(&self.0.mailbox);
                mailbox.closed = true;
                mailbox.active = None;
                mailbox.pending = None;
            }
        }
        let state = shared.clone();
        let thread = std::thread::Builder::new()
            .name("video-thumbnails".into())
            .spawn(move || {
                let _guard = ExitGuard(state.clone());
                loop {
                    let (id, request) = {
                        let mut mailbox = lock(&state.mailbox);
                        let job = loop {
                            if mailbox.closed {
                                return;
                            }
                            if let Some(job) = mailbox.pending.take() {
                                break job;
                            }
                            mailbox = state
                                .available
                                .wait(mailbox)
                                .unwrap_or_else(PoisonError::into_inner);
                        };
                        mailbox.active = Some(job);
                        state.cancel.reset();
                        job
                    };
                    let result = provider(request, &state.cancel);
                    let mut mailbox = lock(&state.mailbox);
                    mailbox.active = None;
                    if state.cancel.is_cancelled() || mailbox.closed {
                        drop(mailbox);
                        continue;
                    }
                    let old = mailbox.ready.replace(ThumbnailResult {
                        id,
                        request,
                        result,
                    });
                    drop(mailbox);
                    // User data destructors and callbacks must never run under the lock.
                    drop(old);
                    wake();
                }
            })
            .map_err(Error::Spawn)?;
        Ok(Self {
            shared,
            thread,
            sequence: 0,
        })
    }

    /// Submit without waiting for I/O or decoding. Returning to the active
    /// position also removes a now-obsolete pending position.
    pub fn request(&mut self, request: ThumbnailRequest) -> Result<RequestId, Error> {
        request.size.validate()?;
        let mut mailbox = lock(&self.shared.mailbox);
        if mailbox.closed || self.thread.is_finished() {
            return Err(Error::WorkerStopped);
        }
        if let Some((id, pending)) = mailbox.pending
            && pending == request
        {
            return Ok(id);
        }
        if let Some((id, active)) = mailbox.active
            && !self.shared.cancel.is_cancelled()
        {
            if active == request {
                mailbox.pending = None;
                return Ok(id);
            }
            if active.precision == Precision::Accurate {
                self.shared.cancel.cancel();
            }
        }
        self.sequence += 1;
        let id = RequestId(self.sequence);
        mailbox.pending = Some((id, request));
        self.shared.available.notify_one();
        Ok(id)
    }

    /// Take the newest completion, including errors, without waiting.
    pub fn poll(&mut self) -> Option<ThumbnailResult<T, E>> {
        lock(&self.shared.mailbox).ready.take()
    }

    /// Discard pending and unread work and suppress any active completion.
    pub fn cancel(&mut self) {
        let mut mailbox = lock(&self.shared.mailbox);
        mailbox.pending = None;
        if mailbox.active.is_some() {
            self.shared.cancel.cancel();
        }
        let old = mailbox.ready.take();
        drop(mailbox);
        drop(old);
    }
}
impl<T, E> Drop for ThumbnailWorker<T, E> {
    fn drop(&mut self) {
        let mut mailbox = lock(&self.shared.mailbox);
        mailbox.closed = true;
        mailbox.pending = None;
        let old = mailbox.ready.take();
        self.shared.cancel.cancel();
        self.shared.available.notify_one();
        drop(mailbox);
        // Drop unread results outside the lock without waiting for an
        // uncooperative provider thread to finish.
        drop(old);
    }
}
