//! Cross-platform GPU slot reuse policy, output format selection, and extent validation.
//!
//! All three native backends (Vulkan/libplacebo on Linux, D3D11/D3D12/libplacebo
//! on Windows, and Metal/CoreImage on macOS) render into pooled GPU texture slots
//! keyed by `(width, height, OutputFormat)`. Owning the reuse, eviction, and
//! capacity decisions here keeps native rendering headers focused on graphics
//! API calls while making the lifecycle deterministically testable without a GPU.

use anyhow::{Result, ensure};
use std::sync::Mutex;

/// Maximum width or height accepted by explicit resize requests.
pub const MAX_OUTPUT_DIMENSION: u32 = 16_384;

/// Maximum number of idle GPU texture slots retained per decoder.
pub const MAX_POOLED_SLOTS: usize = 8;

/// GPU output target format negotiated between the decoder and host renderer.
///
/// Maps directly to:
/// - Vulkan / libplacebo: `"rgba8"` (sRGB) vs `"rgba16f"` (HDR10 PQ)
/// - D3D12 / D3D11: `DXGI_FORMAT_R8G8B8A8_UNORM` vs `DXGI_FORMAT_R16G16B16A16_FLOAT`
/// - Metal / CoreImage: `MTLPixelFormatRGBA8Unorm` vs `MTLPixelFormatRGBA16Float`
/// - `wgpu`: `TextureFormat::Rgba8Unorm` vs `TextureFormat::Rgba16Float`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    SdrRgba8,
    HdrRgba16f,
}

impl OutputFormat {
    pub(crate) const fn from_hdr(hdr: bool) -> Self {
        if hdr {
            Self::HdrRgba16f
        } else {
            Self::SdrRgba8
        }
    }

    pub(crate) const fn is_hdr(self) -> bool {
        matches!(self, Self::HdrRgba16f)
    }
}

/// Resource specification for a reusable GPU output slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlotSpec {
    pub width: u32,
    pub height: u32,
    pub format: OutputFormat,
}

impl SlotSpec {
    pub(crate) const fn new(width: u32, height: u32, hdr: bool) -> Self {
        Self {
            width,
            height,
            format: OutputFormat::from_hdr(hdr),
        }
    }
}

struct PoolState<T> {
    active_spec: Option<SlotSpec>,
    slots: Vec<T>,
}

/// Spec-aware, bounded LIFO pool for retired GPU output slots.
///
/// Guarantees:
/// - Only slots whose [`SlotSpec`] exactly matches the active render target are
///   reused.
/// - Steady-state `acquire` pops in O(1) with zero heap allocations.
/// - Incompatible slots (after a resize or SDR/HDR toggle) and excess slots
///   beyond `max_slots` are dropped *outside* the mutex so native destruction
///   (e.g. Vulkan semaphore waits or COM/CF releases) never blocks pool peers.
/// - Recovers from mutex poisoning so `Drop` paths never double-panic.
pub(crate) struct SlotPool<T> {
    max_slots: usize,
    state: Mutex<PoolState<T>>,
}

impl<T> Default for SlotPool<T> {
    fn default() -> Self {
        Self::new(MAX_POOLED_SLOTS)
    }
}

impl<T> SlotPool<T> {
    pub(crate) fn new(max_slots: usize) -> Self {
        Self {
            max_slots,
            state: Mutex::new(PoolState {
                active_spec: None,
                slots: Vec::new(),
            }),
        }
    }

    /// Acquires the most recently retired slot matching `target`, evicting any
    /// incompatible slots outside the lock.
    pub(crate) fn acquire(&self, target: SlotSpec) -> Option<T> {
        let evicted = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.active_spec == Some(target) {
                return state.slots.pop();
            }
            state.active_spec = Some(target);
            std::mem::take(&mut state.slots)
        };
        // Drop evicted native slots after releasing the mutex.
        drop(evicted);
        None
    }

    /// Returns a retired slot to the pool if it still matches the active target
    /// specification and the pool has spare capacity; otherwise drops it outside
    /// the mutex.
    pub(crate) fn release(&self, spec: SlotSpec, item: T) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.slots.len() < self.max_slots && *state.active_spec.get_or_insert(spec) == spec {
            state.slots.push(item);
        }
        // Release the lock before the destructor of a rejected item can run.
        drop(state);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slots
            .len()
    }

    #[cfg(test)]
    fn active_spec(&self) -> Option<SlotSpec> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_spec
    }
}

/// Validates an explicit caller-requested render target size.
pub fn validate_size(w: u32, h: u32) -> Result<()> {
    ensure!(
        (1..=MAX_OUTPUT_DIMENSION).contains(&w) && (1..=MAX_OUTPUT_DIMENSION).contains(&h),
        "output dimensions must be in 1..={MAX_OUTPUT_DIMENSION}"
    );
    Ok(())
}

/// Validates decoded `Output` dimensions (rejecting negative/zero values and
/// enforcing `1..=MAX_OUTPUT_DIMENSION`) before constructing a [`SlotSpec`] or
/// RGBA buffer.
pub(crate) fn validate_output_extent(width: i32, height: i32) -> Result<(u32, u32)> {
    let w = u32::try_from(width).map_err(|_| anyhow::anyhow!("invalid decoded frame width"))?;
    let h = u32::try_from(height).map_err(|_| anyhow::anyhow!("invalid decoded frame height"))?;
    validate_size(w, h)?;
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Debug)]
    struct MockSlot {
        id: usize,
        drops: Arc<AtomicUsize>,
    }

    impl MockSlot {
        fn new(id: usize, drops: &Arc<AtomicUsize>) -> Self {
            Self {
                id,
                drops: Arc::clone(drops),
            }
        }
    }

    impl Drop for MockSlot {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn output_format_roundtrips_hdr_flag() {
        assert_eq!(OutputFormat::from_hdr(false), OutputFormat::SdrRgba8);
        assert_eq!(OutputFormat::from_hdr(true), OutputFormat::HdrRgba16f);
        assert!(!OutputFormat::SdrRgba8.is_hdr());
        assert!(OutputFormat::HdrRgba16f.is_hdr());
    }

    #[test]
    fn pool_reuses_matching_slots_in_lifo_order() {
        let drops = Arc::new(AtomicUsize::new(0));
        let pool = SlotPool::default();
        let hd = SlotSpec::new(1920, 1080, false);

        assert!(pool.acquire(hd).is_none());
        pool.release(hd, MockSlot::new(1, &drops));
        pool.release(hd, MockSlot::new(2, &drops));
        assert_eq!(pool.len(), 2);

        let a = pool.acquire(hd).expect("expected LIFO reuse");
        assert_eq!(a.id, 2);
        let b = pool.acquire(hd).expect("expected second pooled slot");
        assert_eq!(b.id, 1);
        assert!(pool.acquire(hd).is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        drop(a);
        drop(b);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn pool_evicts_stale_slots_on_resize_and_hdr_toggle() {
        let drops = Arc::new(AtomicUsize::new(0));
        let pool = SlotPool::default();
        let sdr_1080 = SlotSpec::new(1920, 1080, false);
        let hdr_1080 = SlotSpec::new(1920, 1080, true);
        let hdr_720 = SlotSpec::new(1280, 720, true);

        pool.acquire(sdr_1080);
        pool.release(sdr_1080, MockSlot::new(1, &drops));
        pool.release(sdr_1080, MockSlot::new(2, &drops));
        assert_eq!(pool.len(), 2);

        // Switching SDR -> HDR evicts all SDR slots immediately.
        assert!(pool.acquire(hdr_1080).is_none());
        assert_eq!(pool.len(), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert_eq!(pool.active_spec(), Some(hdr_1080));

        // An in-flight SDR frame retiring after the switch is dropped, not pooled.
        pool.release(sdr_1080, MockSlot::new(3, &drops));
        assert_eq!(pool.len(), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 3);

        // Matching HDR slot pools normally, then gets evicted on resize.
        pool.release(hdr_1080, MockSlot::new(4, &drops));
        assert_eq!(pool.len(), 1);
        assert!(pool.acquire(hdr_720).is_none());
        assert_eq!(pool.len(), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn pool_enforces_capacity_limit() {
        let drops = Arc::new(AtomicUsize::new(0));
        let pool = SlotPool::default();
        let spec = SlotSpec::new(640, 360, false);

        pool.acquire(spec);
        for id in 0..(MAX_POOLED_SLOTS + 3) {
            pool.release(spec, MockSlot::new(id, &drops));
        }
        assert_eq!(pool.len(), MAX_POOLED_SLOTS);
        assert_eq!(drops.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn disabled_reuse_and_dropped_pool_free_slots_without_panicking() {
        let drops = Arc::new(AtomicUsize::new(0));
        let spec = SlotSpec::new(800, 600, false);

        // Simulate `GpuFrame::disable_reuse()` using a detached `Weak::new()`.
        let detached: Weak<SlotPool<MockSlot>> = Weak::new();
        {
            let slot = MockSlot::new(1, &drops);
            if let Some(pool) = detached.upgrade() {
                pool.release(spec, slot);
            }
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        // Simulate a frame outliving its decoder's `Arc<SlotPool>`.
        let weak = {
            let pool = Arc::new(SlotPool::<MockSlot>::default());
            Arc::downgrade(&pool)
        };
        {
            let slot = MockSlot::new(2, &drops);
            if let Some(pool) = weak.upgrade() {
                pool.release(spec, slot);
            }
        }
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn pool_recovers_from_poisoned_mutex() {
        let drops = Arc::new(AtomicUsize::new(0));
        let pool = Arc::new(SlotPool::<MockSlot>::default());
        let spec = SlotSpec::new(320, 240, false);

        let poison_pool = Arc::clone(&pool);
        let _ = std::thread::spawn(move || {
            let _guard = poison_pool.state.lock().unwrap();
            panic!("simulated thread panic while holding pool mutex");
        })
        .join();
        assert!(pool.state.is_poisoned());

        pool.release(spec, MockSlot::new(7, &drops));
        let reused = pool
            .acquire(spec)
            .expect("should recover slot after poison");
        assert_eq!(reused.id, 7);
        drop(reused);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn size_and_extent_validation_reject_invalid_dimensions() {
        assert!(validate_size(1, 1).is_ok());
        assert!(validate_size(16_384, 16_384).is_ok());
        assert!(validate_size(0, 1080).is_err());
        assert!(validate_size(1920, 0).is_err());
        assert!(validate_size(16_385, 1080).is_err());
        assert!(validate_size(1920, 16_385).is_err());

        assert_eq!(validate_output_extent(1920, 1080).unwrap(), (1920, 1080));
        assert!(validate_output_extent(0, 1080).is_err());
        assert!(validate_output_extent(-16, 1080).is_err());
        assert!(validate_output_extent(1920, -1).is_err());
        assert!(validate_output_extent(16_385, 1080).is_err());
    }

    #[test]
    fn pool_drops_evicted_stale_and_overflow_slots_outside_mutex() {
        struct LockCheckSlot {
            pool: Weak<SlotPool<LockCheckSlot>>,
            drops: Arc<AtomicUsize>,
            unlocked_drops: Arc<AtomicUsize>,
        }
        impl Drop for LockCheckSlot {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
                if let Some(pool) = self.pool.upgrade() {
                    // Attempting to acquire the pool mutex from `Drop` succeeds
                    // if and only if `SlotPool` dropped us outside its lock.
                    if pool.state.try_lock().is_ok() {
                        self.unlocked_drops.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let unlocked = Arc::new(AtomicUsize::new(0));
        let pool = Arc::new(SlotPool::<LockCheckSlot>::new(2));
        let make = || LockCheckSlot {
            pool: Arc::downgrade(&pool),
            drops: Arc::clone(&drops),
            unlocked_drops: Arc::clone(&unlocked),
        };

        let sdr_1080 = SlotSpec::new(1920, 1080, false);
        let hdr_1080 = SlotSpec::new(1920, 1080, true);
        let hdr_720 = SlotSpec::new(1280, 720, true);

        pool.acquire(sdr_1080);
        pool.release(sdr_1080, make());
        pool.release(sdr_1080, make());
        // Capacity overflow drop happens outside the mutex.
        pool.release(sdr_1080, make());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(unlocked.load(Ordering::SeqCst), 1);

        // HDR toggle eviction drops both pooled slots outside the mutex.
        assert!(pool.acquire(hdr_1080).is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 3);
        assert_eq!(unlocked.load(Ordering::SeqCst), 3);

        // Stale late return after HDR toggle drops outside the mutex.
        pool.release(sdr_1080, make());
        assert_eq!(drops.load(Ordering::SeqCst), 4);
        assert_eq!(unlocked.load(Ordering::SeqCst), 4);

        // Resize eviction drops outside the mutex.
        pool.release(hdr_1080, make());
        assert!(pool.acquire(hdr_720).is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 5);
        assert_eq!(unlocked.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn zero_capacity_pool_never_retains_slots() {
        let drops = Arc::new(AtomicUsize::new(0));
        let pool = SlotPool::new(0);
        let spec = SlotSpec::new(1920, 1080, false);

        pool.release(spec, MockSlot::new(1, &drops));
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.active_spec(), None);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        assert!(pool.acquire(spec).is_none());
        pool.release(spec, MockSlot::new(2, &drops));
        assert_eq!(pool.len(), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }
}
