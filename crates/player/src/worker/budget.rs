//! Read-ahead limits for compressed packets.

use crossbeam_channel::Sender;
use std::{
    ops::Deref,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    time::Duration,
};
use videox_native::Packet;

/// Bytes and media time queued for one decoder.
pub(super) struct Budget {
    bytes: AtomicU64,
    micros: AtomicU64,
    released: Sender<()>,
}

/// A queued packet. It returns its share of the budget when dropped, even when
/// a seek discards an entire channel.
pub(super) struct Queued {
    packet: Packet,
    budget: Arc<Budget>,
}

impl Deref for Queued {
    type Target = Packet;
    fn deref(&self) -> &Packet {
        &self.packet
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.budget.release(self.packet.size, self.packet.duration);
    }
}

impl Budget {
    /// `released` gets a message when space frees up. Give it a capacity of one.
    pub fn new(released: Sender<()>) -> Self {
        Self {
            bytes: 0.into(),
            micros: 0.into(),
            released,
        }
    }
    fn release(&self, size: usize, duration: i64) {
        self.bytes.fetch_sub(size as u64, SeqCst);
        self.micros.fetch_sub(duration.max(0) as u64, SeqCst);
        // One pending wake covers all releases. Never block a decoder.
        let _ = self.released.try_send(());
    }
    pub fn queue(self: &Arc<Self>, packet: Packet) -> Queued {
        self.bytes.fetch_add(packet.size as u64, SeqCst);
        self.micros.fetch_add(packet.duration.max(0) as u64, SeqCst);
        Queued {
            packet,
            budget: self.clone(),
        }
    }
    /// Media time waiting to be decoded.
    pub fn buffered(&self) -> Duration {
        Duration::from_micros(self.micros.load(SeqCst))
    }
    pub fn full(&self, other: Option<&Budget>, live: bool) -> bool {
        // Allow limited read-ahead through runs of poorly interleaved
        // packets. The byte and channel capacity limits always apply.
        let starved = other.is_some_and(|b| b.micros.load(SeqCst) < 250_000);
        let limit = match (live, starved) {
            (true, false) => 1_500_000,
            (false, true) => 8_000_000,
            _ => 3_000_000,
        };
        self.bytes.load(SeqCst) >= 32 * 1024 * 1024 || self.micros.load(SeqCst) >= limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::bounded;

    #[test]
    fn read_ahead_is_bounded_when_one_track_is_starved() {
        let (released, space) = bounded(1);
        let a = Budget::new(released.clone());
        let v = Budget::new(released);
        a.micros.store(3_000_000, SeqCst);
        assert!(a.full(None, false));
        assert!(!a.full(Some(&v), false));
        v.micros.store(300_000, SeqCst);
        assert!(a.full(Some(&v), false));
        v.release(0, 100_000);
        v.release(0, 200_000);
        assert_eq!(space.try_recv(), Ok(()));
        assert!(space.is_empty());
        assert!(!a.full(Some(&v), false));
        a.micros.store(8_000_000, SeqCst);
        assert!(a.full(Some(&v), false));
        a.micros.store(0, SeqCst);
        a.bytes.store(32 * 1024 * 1024, SeqCst);
        assert!(a.full(Some(&v), false));
        a.release(1, 0);
        assert_eq!(space.try_recv(), Ok(()));
        assert!(!a.full(Some(&v), false));
    }
}
