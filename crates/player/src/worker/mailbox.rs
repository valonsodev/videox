//! A queue of one that keeps only the latest item, so scrubbing never builds a
//! backlog of outdated pipelines.

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use std::sync::{Arc, Mutex, PoisonError};

/// Sends items, replacing one that was not picked up yet. Dropping it shuts
/// the receiver down.
pub(crate) struct LatestSender<T> {
    pending: Arc<Mutex<Option<T>>>,
    ready: Sender<()>,
}

pub(super) struct LatestReceiver<T> {
    pending: Arc<Mutex<Option<T>>>,
    ready: Receiver<()>,
}

pub(super) fn latest<T>() -> (LatestSender<T>, LatestReceiver<T>) {
    // A single buffered notification covers any number of replacements.
    let (tx, rx) = bounded(1);
    let pending = Arc::new(Mutex::new(None));
    (
        LatestSender {
            pending: pending.clone(),
            ready: tx,
        },
        LatestReceiver { pending, ready: rx },
    )
}

impl<T> LatestSender<T> {
    /// Returns the item when the receiver is gone.
    pub fn send(&self, item: T) -> Result<(), T> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(TrySendError::Disconnected(())) = self.ready.try_send(()) {
            return Err(item);
        }
        let old = pending.replace(item);
        drop(pending);
        // A superseded item may own a device. Release it outside the lock.
        drop(old);
        Ok(())
    }
}

impl<T> LatestReceiver<T> {
    /// Wait for the latest item, or `None` once the sender is gone.
    pub fn recv(&self) -> Option<T> {
        while self.ready.recv().is_ok() {
            // A replacement may have notified us again before we took the lock.
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(item) = pending.take() {
                return Some(item);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivers_the_last_item_before_disconnect() {
        let (tx, rx) = latest::<u32>();
        let worker = std::thread::spawn(move || {
            let mut last = None;
            while let Some(value) = rx.recv() {
                assert!(last.is_none_or(|previous| previous < value));
                last = Some(value);
            }
            last
        });
        for i in 0..1000 {
            tx.send(i).unwrap();
        }
        drop(tx);
        assert_eq!(worker.join().unwrap(), Some(999));
    }

    #[test]
    fn is_bounded_and_detects_receiver_exit() {
        let (tx, rx) = latest::<u32>();
        for i in 0..1_000 {
            assert_eq!(tx.send(i), Ok(()));
        }
        assert_eq!(rx.recv(), Some(999));
        drop(rx);
        assert_eq!(tx.send(1), Err(1));
    }
}
