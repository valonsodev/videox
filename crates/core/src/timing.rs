//! Presentation timing prediction and refresh cadence matching.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Host display timing passed to [`Predictor::predict`] and playback frame selection.
#[derive(Clone, Copy, Debug)]
pub struct PresentationTiming {
    /// Host estimate for the next visible refresh, when known.
    pub predicted: Option<Instant>,
    /// Display refresh interval. Defaults to 60 Hz (`16.667 ms`).
    pub refresh: Duration,
}
impl Default for PresentationTiming {
    fn default() -> Self {
        Self {
            predicted: None,
            refresh: Duration::from_nanos(16_666_667),
        }
    }
}
/// Actual display presentation time reported for a previously prepared frame.
#[derive(Clone, Copy, Debug)]
pub struct Feedback {
    /// Frame identifier returned when the frame was prepared.
    pub id: u64,
    /// Monotonic instant when the frame first became visible.
    pub presented: Instant,
}
/// Tracks host presentation latency and compares predicted and actual display times.
#[derive(Default)]
pub struct Predictor {
    latency: Option<Duration>,
    pending: VecDeque<(u64, Instant, Instant, i64)>,
}
/// Signed difference `a - b` in microseconds.
pub fn delta(a: Instant, b: Instant) -> i64 {
    if a >= b {
        a.duration_since(b).as_micros() as i64
    } else {
        -(b.duration_since(a).as_micros() as i64)
    }
}
/// Decide whether a frame at `pts` is due for `target`.
///
/// When `period` and `refresh` differ by at most 1 ms, selects the closest frame
/// with a dead band up to 1.5 ms around the midpoint so clock jitter does not
/// cause alternating repeats and drops. For other ratios, returns `pts <= target`.
pub fn frame_due(pts: i64, target: i64, period: i64, refresh: Duration, replacing: bool) -> bool {
    let us = refresh.as_micros().min(i64::MAX as u128) as i64;
    if period <= 0 || us == 0 || period.abs_diff(us) > 1_000 {
        return pts <= target;
    }
    let tolerance = (us / 10).min(1_500);
    let lead = us / 2 + if replacing { -tolerance } else { tolerance };
    pts.saturating_sub(target) <= lead
}

impl Predictor {
    /// Predict the next presentation instant from host estimates or smoothed latency.
    pub fn predict(&self, now: Instant, t: PresentationTiming) -> Instant {
        t.predicted.filter(|p| *p >= now).unwrap_or_else(|| {
            now.checked_add(self.latency.unwrap_or(t.refresh))
                .unwrap_or(now)
        })
    }
    /// Record a prepared frame so later [`feedback`](Self::feedback) can measure latency.
    pub fn record(&mut self, id: u64, now: Instant, predicted: Instant, skew: i64) {
        if self.pending.len() >= 128 {
            self.pending.pop_front();
        }
        self.pending.push_back((id, now, predicted, skew));
    }
    /// Match presentation feedback to a recorded frame, returning prediction error
    /// and media skew at actual display time in microseconds.
    pub fn feedback(&mut self, f: Feedback) -> Option<(i64, i64)> {
        let i = self.pending.iter().position(|x| x.0 == f.id)?;
        let (_, now, pred, skew) = self.pending.remove(i)?;
        let latency = f.presented.checked_duration_since(now)?;
        if latency > Duration::from_millis(500) {
            return None;
        }
        self.latency = Some(self.latency.map_or(latency, |x| (x * 7 + latency) / 8));
        let error = delta(f.presented, pred);
        Some((error, skew.saturating_add(error)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cadence_handles_rounded_pts_and_clock_jitter() {
        let refresh = Duration::from_micros(16699);
        for skew in [-1100, -300, 0, 300, 1100] {
            assert!(frame_due(17000, 8651 + skew, 17000, refresh, false));
            assert!(!frame_due(17000, 8651 + skew, 17000, refresh, true));
        }
        assert!(frame_due(17000, 11500, 17000, refresh, true));
        assert!(!frame_due(17000, 6000, 17000, refresh, false));
        assert!(!frame_due(42000, 41999, 42000, refresh, false));
        assert!(frame_due(42000, 42000, 42000, refresh, true));
    }
    #[test]
    fn delayed_feedback() {
        let mut p = Predictor::default();
        let now = Instant::now();
        p.record(2, now, now + Duration::from_millis(10), 1500);
        let f = Feedback {
            id: 2,
            presented: now + Duration::from_millis(13),
        };
        assert_eq!(p.feedback(f), Some((3000, 4500)));
        assert_eq!(p.feedback(f), None);
        assert_eq!(delta(p.predict(now, Default::default()), now), 13000);
    }
    #[test]
    fn predict_does_not_overflow_on_extreme_refresh() {
        let p = Predictor::default();
        let now = Instant::now();
        let timing = PresentationTiming {
            predicted: None,
            refresh: Duration::MAX,
        };
        assert_eq!(p.predict(now, timing), now);
        let future = now + Duration::from_millis(5);
        assert_eq!(
            p.predict(
                now,
                PresentationTiming {
                    predicted: Some(future),
                    refresh: Duration::MAX,
                }
            ),
            future
        );
    }
}
