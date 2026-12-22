//! Render settings the host changes while the decoder thread runs.

use std::sync::{
    Mutex, MutexGuard, PoisonError,
    atomic::{AtomicU64, Ordering},
};
use videox_core::SubtitleDelay;
use videox_native::SubtitleStyle;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RenderSettings {
    pub subtitle_delay: SubtitleDelay,
    /// Physical size of the rendered picture, or `None` for the coded size.
    pub output_size: Option<(u32, u32)>,
    /// Viewer style for text subtitles, or `None` for each track's own.
    pub subtitle_style: Option<SubtitleStyle>,
}

/// The latest settings, with a revision that identifies which ones a frame was
/// rendered with. Checking the revision for every frame costs one atomic load.
#[derive(Default)]
pub(crate) struct SharedSettings {
    revision: AtomicU64,
    current: Mutex<RenderSettings>,
}

impl SharedSettings {
    pub fn new(settings: RenderSettings) -> Self {
        Self {
            revision: AtomicU64::new(0),
            current: Mutex::new(settings),
        }
    }
    fn lock(&self) -> MutexGuard<'_, RenderSettings> {
        // No panic can happen while the lock is held, so the data is intact.
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    /// The current settings and the revision they belong to.
    pub fn snapshot(&self) -> (u64, RenderSettings) {
        let current = self.lock();
        (self.revision(), current.clone())
    }
    pub fn get<T>(&self, field: impl FnOnce(&RenderSettings) -> T) -> T {
        field(&self.lock())
    }
    /// Replace one field. Setting the value it already has is not a change.
    pub fn set<T: PartialEq>(&self, field: impl FnOnce(&mut RenderSettings) -> &mut T, value: T) {
        let mut current = self.lock();
        let slot = field(&mut current);
        if *slot != value {
            *slot = value;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changes_advance_the_revision() {
        let shared = SharedSettings::default();
        let start = shared.revision();
        shared.set(|s| &mut s.output_size, None);
        assert_eq!(shared.revision(), start);
        shared.set(|s| &mut s.output_size, Some((320, 180)));
        let (revision, settings) = shared.snapshot();
        assert!(revision > start);
        assert_eq!(settings.output_size, Some((320, 180)));
        shared.set(|s| &mut s.output_size, Some((320, 180)));
        assert_eq!(shared.revision(), revision);
    }
}
