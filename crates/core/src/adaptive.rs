//! Adaptive bitrate selection.

use crate::{Variant, VideoTrackId};
use std::time::Duration;

/// Smoothed download throughput estimator in bits per second. Upgrades require
/// three consecutive observations with sufficient buffered duration.
#[derive(Default)]
pub struct Adaptive {
    bps: f64,
    up: usize,
}
impl Adaptive {
    /// Update the smoothed throughput estimate from one completed read window.
    pub fn observe(&mut self, bytes: u64, elapsed: Duration) {
        if elapsed.is_zero() {
            return;
        }
        let sample = bytes as f64 * 8.0 / elapsed.as_secs_f64();
        self.bps = if self.bps == 0.0 {
            sample
        } else {
            self.bps * 0.65 + sample * 0.35
        };
    }
    /// Suggest leaving `current` for another variant, given the buffered
    /// duration. Returns `None` to stay.
    pub fn choose(
        &mut self,
        variants: &[Variant],
        current: VideoTrackId,
        buffer: Duration,
    ) -> Option<VideoTrackId> {
        if self.bps == 0.0 {
            return None;
        }
        let rate = variants.iter().find(|v| v.track == current)?.bitrate;
        let budget = if buffer < Duration::from_millis(150) {
            self.bps * 0.55
        } else {
            self.bps * 0.8
        };
        let next = variants
            .iter()
            .filter(|v| v.bitrate as f64 <= budget)
            .max_by_key(|v| v.bitrate)
            .or_else(|| variants.iter().min_by_key(|v| v.bitrate))?;
        if next.bitrate > rate && buffer >= Duration::from_millis(300) {
            self.up += 1;
        } else {
            self.up = 0;
        }
        if next.bitrate < rate || self.up >= 3 {
            self.up = 0;
            Some(next.track)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_need_three_observations_and_downgrades_are_immediate() {
        let [low, high] = [0, 1].map(VideoTrackId::from_index);
        let variants =
            [(low, 100_000), (high, 1_000_000)].map(|(track, bitrate)| Variant { track, bitrate });
        let s = Duration::from_secs(1);
        let mut a = Adaptive::default();
        assert_eq!(a.choose(&variants, low, s), None, "nothing measured yet");
        a.observe(200_000, s);
        assert_eq!(a.choose(&variants, low, s), None);
        assert_eq!(a.choose(&variants, low, s), None);
        assert_eq!(a.choose(&variants, low, s), Some(high));
        a.observe(1000, s);
        assert_eq!(a.choose(&variants, high, s), Some(low));
    }
}
