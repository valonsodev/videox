//! Signed media time types.

use std::{fmt, time::Duration};

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

fn write_signed(f: &mut fmt::Formatter<'_>, us: i64) -> fmt::Result {
    let sign = if us < 0 { "-" } else { "" };
    let abs = us.unsigned_abs();
    write!(f, "{sign}{}.{:06}s", abs / 1_000_000, abs % 1_000_000)
}

/// A presentation time in microseconds relative to the source origin.
///
/// Timestamps are signed because containers can place pictures before the
/// origin. Durations convert losslessly up to `i64::MAX` microseconds and
/// saturate beyond. Raw frame metadata such as
/// [`FrameLease::pts`](crate::FrameLease) stays in plain microseconds, which
/// you can wrap with [`Timestamp::from_micros`].
///
/// ```
/// use std::time::Duration;
/// use wgpu_video::Timestamp;
///
/// let t = Timestamp::from(Duration::from_millis(1500));
/// assert_eq!(t.as_micros(), 1_500_000);
/// assert_eq!(t.to_string(), "1.500000s");
/// assert_eq!(Timestamp::from_micros(-1).to_duration(), None);
/// ```
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

impl Timestamp {
    /// The source origin.
    pub const ZERO: Self = Self(0);
    /// The latest representable time.
    pub const MAX: Self = Self(i64::MAX);

    /// Microseconds relative to the source origin.
    #[must_use]
    pub const fn from_micros(us: i64) -> Self {
        Self(us)
    }
    /// Milliseconds relative to the source origin, saturating.
    #[must_use]
    pub const fn from_millis(ms: i64) -> Self {
        Self(ms.saturating_mul(1_000))
    }
    /// Seconds relative to the source origin, saturating.
    #[must_use]
    pub const fn from_secs(s: i64) -> Self {
        Self(s.saturating_mul(1_000_000))
    }
    /// Microseconds relative to the source origin.
    #[must_use]
    pub const fn as_micros(self) -> i64 {
        self.0
    }
    /// Seconds relative to the source origin.
    #[must_use]
    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / 1e6
    }
    /// The offset from the origin, or `None` before it.
    #[must_use]
    pub fn to_duration(self) -> Option<Duration> {
        u64::try_from(self.0).ok().map(Duration::from_micros)
    }
    /// The signed distance from `earlier` to `self` in microseconds, saturating.
    #[must_use]
    pub const fn micros_since(self, earlier: Self) -> i64 {
        self.0.saturating_sub(earlier.0)
    }
    /// Add a duration, saturating at [`Timestamp::MAX`].
    #[must_use]
    pub fn saturating_add(self, duration: Duration) -> Self {
        let us = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add_unsigned(us))
    }
    /// Subtract a duration, saturating at `i64::MIN` microseconds.
    #[must_use]
    pub fn saturating_sub(self, duration: Duration) -> Self {
        let us = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        Self(self.0.saturating_sub_unsigned(us))
    }
}

impl From<Duration> for Timestamp {
    /// Saturates at [`Timestamp::MAX`].
    fn from(duration: Duration) -> Self {
        Self(micros(duration))
    }
}

impl TryFrom<Timestamp> for Duration {
    type Error = Timestamp;
    /// Fails, returning the input, for times before the origin.
    fn try_from(t: Timestamp) -> Result<Self, Timestamp> {
        t.to_duration().ok_or(t)
    }
}

impl std::ops::Add<Duration> for Timestamp {
    type Output = Self;
    fn add(self, rhs: Duration) -> Self {
        self.saturating_add(rhs)
    }
}

impl std::ops::Sub<Duration> for Timestamp {
    type Output = Self;
    fn sub(self, rhs: Duration) -> Self {
        self.saturating_sub(rhs)
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Timestamp(")?;
        write_signed(f, self.0)?;
        f.write_str(")")
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_signed(f, self.0)
    }
}

/// A subtitle timing offset. Positive values show cues later, negative earlier.
/// The magnitude is clamped to 24 hours.
///
/// ```
/// use std::time::Duration;
/// use wgpu_video::SubtitleDelay;
///
/// assert_eq!(SubtitleDelay::earlier(Duration::from_millis(250)).as_micros(), -250_000);
/// assert_eq!(SubtitleDelay::from_micros(i64::MIN), SubtitleDelay::MIN);
/// ```
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubtitleDelay(i64);

impl SubtitleDelay {
    const LIMIT: i64 = 86_400_000_000;
    /// No offset.
    pub const ZERO: Self = Self(0);
    /// 24 hours earlier.
    pub const MIN: Self = Self(-Self::LIMIT);
    /// 24 hours later.
    pub const MAX: Self = Self(Self::LIMIT);

    /// Signed microseconds, clamped to [`MIN`](Self::MIN)..=[`MAX`](Self::MAX).
    #[must_use]
    pub const fn from_micros(us: i64) -> Self {
        Self(if us < -Self::LIMIT {
            -Self::LIMIT
        } else if us > Self::LIMIT {
            Self::LIMIT
        } else {
            us
        })
    }
    /// Signed milliseconds, clamped.
    #[must_use]
    pub const fn from_millis(ms: i64) -> Self {
        Self::from_micros(ms.saturating_mul(1_000))
    }
    /// Show cues later by `duration`, clamped.
    #[must_use]
    pub fn later(duration: Duration) -> Self {
        Self::from_micros(micros(duration))
    }
    /// Show cues earlier by `duration`, clamped.
    #[must_use]
    pub fn earlier(duration: Duration) -> Self {
        Self::from_micros(-micros(duration))
    }
    /// Signed microseconds.
    #[must_use]
    pub const fn as_micros(self) -> i64 {
        self.0
    }
}

impl From<Duration> for SubtitleDelay {
    /// Equivalent to [`SubtitleDelay::later`].
    fn from(duration: Duration) -> Self {
        Self::later(duration)
    }
}

impl fmt::Debug for SubtitleDelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SubtitleDelay(")?;
        if self.0 > 0 {
            f.write_str("+")?;
        }
        write_signed(f, self.0)?;
        f.write_str(")")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions_saturate() {
        assert_eq!(Timestamp::from(Duration::MAX), Timestamp::MAX);
        assert_eq!(
            Duration::try_from(Timestamp::from_millis(5)),
            Ok(Duration::from_millis(5))
        );
        assert!(Duration::try_from(Timestamp::from_micros(-5)).is_err());
        assert_eq!(
            format!("{:?}", Timestamp::from_micros(-1_250_000)),
            "Timestamp(-1.250000s)"
        );
        assert_eq!(
            Timestamp::from_secs(1) - Duration::from_secs(2),
            Timestamp::from_secs(-1)
        );
        assert_eq!(
            Timestamp::from_secs(3).micros_since(Timestamp::from_secs(1)),
            2_000_000
        );
        assert_eq!(SubtitleDelay::from_micros(i64::MAX), SubtitleDelay::MAX);
        assert_eq!(SubtitleDelay::earlier(Duration::MAX), SubtitleDelay::MIN);
        assert_eq!(
            format!("{:?}", SubtitleDelay::from_millis(200)),
            "SubtitleDelay(+0.200000s)"
        );
    }

    #[test]
    fn saturating_add_sub_handles_large_durations_and_signs() {
        let min = Timestamp::from_micros(i64::MIN);
        let over_i64_max = Duration::from_micros(i64::MAX as u64 + 1);
        let max_u64_us = Duration::from_micros(u64::MAX);

        // Adding Duration::MAX from negative or i64::MIN timestamps saturates to MAX.
        assert_eq!(min.saturating_add(Duration::MAX), Timestamp::MAX);
        assert_eq!(
            Timestamp::from_micros(-10).saturating_add(Duration::MAX),
            Timestamp::MAX
        );
        assert_eq!(
            Timestamp::ZERO.saturating_add(Duration::MAX),
            Timestamp::MAX
        );
        assert_eq!(Timestamp::MAX.saturating_add(Duration::MAX), Timestamp::MAX);
        // Exact boundary arithmetic across i64::MAX without intermediate truncation.
        assert_eq!(min.saturating_add(over_i64_max), Timestamp::ZERO);
        assert_eq!(min.saturating_add(max_u64_us), Timestamp::MAX);
        assert_eq!(
            Timestamp::from_micros(-10).saturating_add(Duration::from_micros(i64::MAX as u64 + 10)),
            Timestamp::MAX
        );

        // Subtracting Duration::MAX from positive or MAX timestamps saturates to i64::MIN.
        assert_eq!(Timestamp::MAX.saturating_sub(Duration::MAX), min);
        assert_eq!(
            Timestamp::from_micros(10).saturating_sub(Duration::MAX),
            min
        );
        assert_eq!(Timestamp::ZERO.saturating_sub(Duration::MAX), min);
        assert_eq!(min.saturating_sub(Duration::MAX), min);
        // Exact boundary arithmetic across i64::MAX without intermediate truncation.
        assert_eq!(Timestamp::MAX.saturating_sub(max_u64_us), min);
        assert_eq!(
            Timestamp::from_micros(10).saturating_sub(Duration::from_micros(i64::MAX as u64 + 10)),
            Timestamp::from_micros(-i64::MAX)
        );
        assert_eq!(
            Timestamp::from_micros(10).saturating_sub(Duration::from_micros(i64::MAX as u64 + 11)),
            min
        );
    }
}
