//! Host images kept by keyframe.

use super::ThumbnailKey;
use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use videox_native::Frame;

/// Remembers the most recently used host images, such as imported textures, by
/// the keyframe they show. Clones share the same images, so that a worker can
/// look up what the render thread inserted.
///
/// Use one cache per source, video track and device.
pub struct ThumbnailCache<T> {
    // Least recently used first. Hosts keep tens of images, so a scan is
    // faster than hashing.
    entries: Arc<Mutex<VecDeque<(ThumbnailKey, T)>>>,
    capacity: usize,
}

impl<T> Clone for ThumbnailCache<T> {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            capacity: self.capacity,
        }
    }
}

impl<T> fmt::Debug for ThumbnailCache<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailCache")
            .field("len", &self.lock().len())
            .field("capacity", &self.capacity)
            .finish()
    }
}

impl<T> ThumbnailCache<T> {
    /// An empty cache for up to `capacity` images.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: Arc::default(),
            capacity,
        }
    }
    fn lock(&self) -> MutexGuard<'_, VecDeque<(ThumbnailKey, T)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// Remember an image, dropping the least recently used one if necessary.
    pub fn insert(&self, key: ThumbnailKey, image: T) {
        let mut entries = self.lock();
        let replaced = entries
            .iter()
            .position(|(k, _)| *k == key)
            .and_then(|i| entries.remove(i));
        entries.push_back((key, image));
        let evicted = (entries.len() > self.capacity)
            .then(|| entries.pop_front())
            .flatten();
        drop(entries);
        // Image destructors are host code. Run them outside the lock.
        drop((replaced, evicted));
    }
    /// Forget every image.
    pub fn clear(&self) {
        let entries = std::mem::take(&mut *self.lock());
        drop(entries);
    }
}

impl<T: Clone> ThumbnailCache<T> {
    /// Look up an image and mark it as recently used.
    #[must_use]
    pub fn get(&self, key: ThumbnailKey) -> Option<T> {
        let mut entries = self.lock();
        let index = entries.iter().position(|(k, _)| *k == key)?;
        let entry = entries.remove(index)?;
        let image = entry.1.clone();
        entries.push_back(entry);
        Some(image)
    }
}

/// A thumbnail that may already exist as a host image.
#[derive(Debug)]
#[allow(clippy::large_enum_variant, reason = "short-lived and moved once")]
pub enum Thumbnail<T> {
    /// The cache had it.
    Cached(T),
    /// It was just rendered.
    Rendered {
        /// Where to cache it. `None` for accurate requests.
        key: Option<ThumbnailKey>,
        /// The rendered picture.
        frame: Frame,
    },
}

impl<T: Clone> Thumbnail<T> {
    /// The cached image, or else the one `create` makes from the frame, which
    /// is then remembered in `cache`.
    pub fn import<E>(
        self,
        cache: &ThumbnailCache<T>,
        create: impl FnOnce(Frame) -> Result<T, E>,
    ) -> Result<T, E> {
        match self {
            Self::Cached(image) => Ok(image),
            Self::Rendered { key, frame } => {
                let image = create(frame)?;
                if let Some(key) = key {
                    cache.insert(key, image.clone());
                }
                Ok(image)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use videox_core::{Timestamp, VideoTrackId};

    fn key(offset: u64) -> ThumbnailKey {
        ThumbnailKey {
            video: VideoTrackId::from_index(0),
            pts: Timestamp::ZERO,
            offset,
            size: (1, 1),
        }
    }

    #[test]
    fn evicts_the_least_recently_used_image() {
        let cache = ThumbnailCache::new(2);
        let shared = cache.clone();
        cache.insert(key(1), "a");
        cache.insert(key(2), "b");
        assert_eq!(shared.get(key(1)), Some("a"));
        cache.insert(key(3), "c");
        assert_eq!(shared.get(key(2)), None);
        assert_eq!(shared.get(key(1)), Some("a"));
        cache.insert(key(1), "replaced");
        assert_eq!(shared.get(key(1)), Some("replaced"));
        assert_eq!(shared.get(key(3)), Some("c"));
        cache.clear();
        assert_eq!(shared.get(key(3)), None);
    }

    #[test]
    fn images_drop_outside_the_lock() {
        #[derive(Clone)]
        struct Probe(ThumbnailCache<Probe>);
        impl Drop for Probe {
            fn drop(&mut self) {
                assert!(self.0.entries.try_lock().is_ok());
            }
        }
        let cache = ThumbnailCache::new(1);
        cache.insert(key(1), Probe(cache.clone()));
        cache.insert(key(1), Probe(cache.clone()));
        cache.insert(key(2), Probe(cache.clone()));
        cache.clear();
    }
}
