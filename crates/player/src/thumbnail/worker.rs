use super::{FrameLease, Precision, ThumbnailRequest};
use anyhow::{Result, ensure};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use wgpu_video_native::Interrupt;

/// Called on the worker thread after publication. Enqueue a redraw and return.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Monotonic within a worker. Superseded IDs need not produce a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(u64);

#[derive(Debug)]
pub struct ThumbnailResult<T = FrameLease> {
    pub id: RequestId,
    pub request: ThumbnailRequest,
    pub result: Result<T>,
}

#[derive(Debug)]
pub(super) struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("thumbnail request cancelled")
    }
}
impl std::error::Error for Cancelled {}

/// Cooperative cancellation for the duration of a provider call.
#[derive(Default)]
pub struct Cancellation {
    cancelled: AtomicBool,
    interrupt: Mutex<Option<Interrupt>>,
}
impl Cancellation {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(!self.is_cancelled(), Cancelled);
        Ok(())
    }

    pub(super) fn register(&self, interrupt: Interrupt) {
        let mut slot = self.interrupt.lock().unwrap();
        interrupt.set(self.is_cancelled());
        *slot = Some(interrupt);
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(interrupt) = self.interrupt.lock().unwrap().as_ref() {
            interrupt.set(true);
        }
    }
}

type Job = (RequestId, ThumbnailRequest);

struct Mailbox<T> {
    pending: Option<Job>,
    active: Option<Job>,
    ready: Option<ThumbnailResult<T>>,
    closed: bool,
}
struct Shared<T> {
    mailbox: Mutex<Mailbox<T>>,
    available: Condvar,
    cancel: Cancellation,
}

/// A single background provider with one pending request and one unread result.
/// Fast work runs to completion so continuous pointer motion cannot starve
/// previews. New positions replace pending work and cancel accurate work.
/// Dropping the handle requests shutdown without joining the provider thread.
pub struct ThumbnailWorker<T = FrameLease> {
    shared: Arc<Shared<T>>,
    thread: std::thread::JoinHandle<()>,
    sequence: u64,
}

impl<T: Send + 'static> ThumbnailWorker<T> {
    /// Run a caller-defined source, e.g. an atlas lookup or image service.
    /// Check cancellation between expensive operations. An uncooperative
    /// provider can delay subsequent requests and outlive the worker handle.
    pub fn with_provider(
        wake: Wake,
        mut provider: impl FnMut(ThumbnailRequest, &Cancellation) -> Result<T> + Send + 'static,
    ) -> Result<Self> {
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
        let state = shared.clone();
        let thread = std::thread::Builder::new()
            .name("video-thumbnails".into())
            .spawn(move || {
                loop {
                    let (id, request) = {
                        let mut mailbox = state.mailbox.lock().unwrap();
                        while mailbox.pending.is_none() && !mailbox.closed {
                            mailbox = state.available.wait(mailbox).unwrap();
                        }
                        if mailbox.closed {
                            return;
                        }
                        let job = mailbox.pending.take().unwrap();
                        mailbox.active = Some(job);
                        state.cancel.cancelled.store(false, Ordering::Release);
                        job
                    };
                    let result = provider(request, &state.cancel);
                    let mut mailbox = state.mailbox.lock().unwrap();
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
            })?;
        Ok(Self {
            shared,
            thread,
            sequence: 0,
        })
    }

    /// Submit without waiting for I/O or decoding. Returning to the active
    /// position also removes a now-obsolete pending position.
    pub fn request(&mut self, request: ThumbnailRequest) -> Result<RequestId> {
        request.size.validate()?;
        ensure!(!self.thread.is_finished(), "thumbnail worker stopped");
        let mut mailbox = self.shared.mailbox.lock().unwrap();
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
    pub fn poll(&mut self) -> Option<ThumbnailResult<T>> {
        self.shared.mailbox.lock().unwrap().ready.take()
    }

    /// Discard pending and unread work and suppress any active completion.
    pub fn cancel(&mut self) {
        let mut mailbox = self.shared.mailbox.lock().unwrap();
        mailbox.pending = None;
        if mailbox.active.is_some() {
            self.shared.cancel.cancel();
        }
        let old = mailbox.ready.take();
        drop(mailbox);
        drop(old);
    }
}
impl<T> Drop for ThumbnailWorker<T> {
    fn drop(&mut self) {
        let mut mailbox = self.shared.mailbox.lock().unwrap();
        mailbox.closed = true;
        self.shared.cancel.cancel();
        self.shared.available.notify_one();
    }
}
