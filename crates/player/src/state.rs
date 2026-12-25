//! Playback state owned by the render thread.
//!
//! [`State`] tracks three independent concerns that used to be loose flags:
//! what the user asked for ([`Transport`]), what the presentation clock is
//! anchored to ([`Presentation`]), and how far the video of the current
//! pipeline generation has got ([`Stream`]). [`Clock`] maps wall time to media
//! time. Everything here is pure so transitions can be tested without decoders.

use std::time::Instant;
use videox_core::delta;

/// User intent. A frame step is only pending while paused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Transport {
    #[default]
    Paused,
    /// Paused with one decoded frame requested.
    Stepping,
    Playing,
}

/// What the presentation clock follows in the current pipeline generation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Presentation {
    /// No frame has arrived since the last restart; the clock is frozen at
    /// the restart target.
    #[default]
    Waiting,
    /// Anchored to the first frame and free to follow audio or wall time.
    Ready,
    /// A manual step moved the anchor away from the decoded audio, so seekable
    /// inputs restart at the anchor before resuming.
    Stepped,
}

/// Progress of the current pipeline generation's video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Stream {
    #[default]
    Decoding,
    /// The worker sent the last frame, which may still be queued.
    Exhausted,
    /// The last frame was presented and [`crate::Event::Ended`] was emitted.
    Ended,
}

/// What [`crate::Player::play`] must do to the pipeline before resuming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resume {
    InPlace,
    /// Playback ended; start over from the beginning.
    Rewind,
    /// A step desynchronized audio; restart at the presented position.
    Resync,
}

/// What reaching the end of the queued frames means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Finish {
    /// Keep presenting.
    No,
    /// A live reconfiguration drained the old decoders; start the next ones.
    Drain,
    /// Playback is over.
    End,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct State {
    pub transport: Transport,
    pub presentation: Presentation,
    pub stream: Stream,
}

impl State {
    pub fn running(&self) -> bool {
        self.transport == Transport::Playing
    }
    pub fn ready(&self) -> bool {
        self.presentation != Presentation::Waiting
    }
    /// Whether media time advances with the audio or wall clock.
    pub fn advancing(&self) -> bool {
        self.running() && self.ready()
    }
    /// Whether every frame of this generation was queued.
    pub fn exhausted(&self) -> bool {
        self.stream != Stream::Decoding
    }
    pub fn ended(&self) -> bool {
        self.stream == Stream::Ended
    }
    pub fn step_pending(&self) -> bool {
        self.transport == Transport::Stepping
    }
    /// A new pipeline generation starts. The transport survives, a pending
    /// step does not.
    pub fn restart(&mut self) {
        if self.transport == Transport::Stepping {
            self.transport = Transport::Paused;
        }
        self.presentation = Presentation::Waiting;
        self.stream = Stream::Decoding;
    }
    pub fn resume(&self, seekable: bool) -> Option<Resume> {
        if self.ended() {
            seekable.then_some(Resume::Rewind)
        } else if seekable && self.presentation == Presentation::Stepped {
            Some(Resume::Resync)
        } else {
            Some(Resume::InPlace)
        }
    }
    /// Returns whether the transport changed, i.e. the clock must be re-anchored.
    pub fn play(&mut self) -> bool {
        let changed = !self.running();
        self.transport = Transport::Playing;
        changed
    }
    pub fn pause(&mut self) {
        self.transport = Transport::Paused;
    }
    /// Request one frame. Ignored once playback has ended.
    pub fn step(&mut self) -> bool {
        if self.ended() {
            return false;
        }
        self.transport = Transport::Stepping;
        true
    }
    /// The first frame of a generation arrived. Returns true once per generation.
    pub fn first_frame(&mut self) -> bool {
        let first = self.presentation == Presentation::Waiting;
        if first {
            self.presentation = Presentation::Ready;
        }
        first
    }
    /// The first frame lies before the audio of this generation.
    pub fn stepped_back(&mut self) {
        debug_assert!(self.ready());
        self.presentation = Presentation::Stepped;
    }
    /// A pending step consumed one frame.
    pub fn stepped(&mut self) {
        debug_assert!(self.step_pending());
        self.transport = Transport::Paused;
        self.presentation = Presentation::Stepped;
    }
    /// Every frame of this generation was queued.
    pub fn end_of_video(&mut self) {
        if self.stream == Stream::Decoding {
            self.stream = Stream::Exhausted;
        }
    }
    /// Decide what an empty frame queue means. `video_over` and `audio_over`
    /// tell whether the clock has passed the last picture and the last sample,
    /// `handover` whether a live reconfiguration waits for the old decoders to
    /// empty. Only the video matters then, because the next pipeline continues
    /// the audio.
    pub fn finish(&self, idle: bool, video_over: bool, audio_over: bool, handover: bool) -> Finish {
        if self.stream != Stream::Exhausted || !idle {
            Finish::No
        } else if handover && (video_over || self.step_pending()) {
            Finish::Drain
        } else if (video_over && audio_over) || self.step_pending() {
            Finish::End
        } else {
            Finish::No
        }
    }
    pub fn end(&mut self) {
        self.pause();
        self.stream = Stream::Ended;
    }
}

/// Maps wall time to media time on the monotonic clock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Clock {
    /// Wall instant and media position (µs) the clock is anchored to.
    pub anchor: (Instant, i64),
    pub speed: f64,
}

impl Clock {
    pub fn new(now: Instant) -> Self {
        Self {
            anchor: (now, 0),
            speed: 1.0,
        }
    }
    pub fn position(&self) -> i64 {
        self.anchor.1
    }
    pub fn set(&mut self, now: Instant, pts: i64) {
        self.anchor = (now, pts);
    }
    /// Keep the position, restart wall time from `now`.
    pub fn rebase(&mut self, now: Instant) {
        self.anchor.0 = now;
    }
    pub fn monotonic(&self, t: Instant) -> i64 {
        self.anchor
            .1
            .saturating_add((delta(t, self.anchor.0) as f64 * self.speed).round() as i64)
            .max(0)
    }
    /// Clamp finite rates to 0.25 through 4.0 and re-anchor at `pts`.
    /// Returns the new speed if it changed.
    pub fn set_speed(&mut self, now: Instant, pts: i64, speed: f64) -> Option<f64> {
        if !speed.is_finite() {
            return None;
        }
        let speed = speed.clamp(0.25, 4.0);
        if (self.speed - speed).abs() < 1e-4 {
            return None;
        }
        self.anchor = (now, pts);
        self.speed = speed;
        Some(speed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ready_paused() -> State {
        let mut s = State::default();
        assert!(s.first_frame());
        s
    }

    #[test]
    fn starts_paused_waiting_and_decoding() {
        let s = State::default();
        assert!(!s.running() && !s.ready() && !s.advancing() && !s.ended());
        assert_eq!(s.resume(true), Some(Resume::InPlace));
    }

    #[test]
    fn first_frame_happens_once_per_generation() {
        let mut s = State::default();
        assert!(s.first_frame());
        assert!(!s.first_frame());
        s.restart();
        assert!(!s.ready());
        assert!(s.first_frame());
    }

    #[test]
    fn play_and_pause_toggle_transport_only() {
        let mut s = State::default();
        assert!(s.play());
        assert!(!s.play(), "playing twice must not re-anchor");
        assert!(s.running() && !s.advancing());
        s.first_frame();
        assert!(s.advancing());
        s.pause();
        assert_eq!(s.presentation, Presentation::Ready);
        assert!(!s.advancing());
    }

    #[test]
    fn restart_keeps_transport_but_drops_step() {
        let mut s = ready_paused();
        s.play();
        s.end_of_video();
        s.restart();
        assert_eq!(
            s,
            State {
                transport: Transport::Playing,
                ..State::default()
            }
        );
        s.step();
        s.restart();
        assert_eq!(s.transport, Transport::Paused);
    }

    #[test]
    fn step_pauses_and_marks_presentation() {
        let mut s = ready_paused();
        s.play();
        assert!(s.step());
        assert!(s.step_pending() && !s.running());
        assert!(s.step());
        s.stepped();
        assert_eq!(s.transport, Transport::Paused);
        assert_eq!(s.presentation, Presentation::Stepped);
        assert!(s.ready());
        // Seekable inputs resync audio before resuming, live ones cannot.
        assert_eq!(s.resume(true), Some(Resume::Resync));
        assert_eq!(s.resume(false), Some(Resume::InPlace));
        // A further step keeps the stepped presentation.
        s.step();
        assert_eq!(s.resume(true), Some(Resume::Resync));
    }

    #[test]
    fn stepping_back_resyncs_the_audio() {
        let mut s = ready_paused();
        s.stepped_back();
        assert!(s.ready() && !s.step_pending());
        assert_eq!(s.resume(true), Some(Resume::Resync));
    }

    #[test]
    fn pause_cancels_pending_step() {
        let mut s = ready_paused();
        s.step();
        s.pause();
        assert!(!s.step_pending());
        assert_eq!(s.presentation, Presentation::Ready);
    }

    #[test]
    fn play_discards_pending_step() {
        let mut s = ready_paused();
        s.step();
        assert!(s.play());
        assert!(!s.step_pending());
    }

    #[test]
    fn the_end_waits_for_the_queue_the_clock_and_the_audio() {
        let mut s = ready_paused();
        s.play();
        let finish = |s: &State, idle, video, audio| s.finish(idle, video, audio, false);
        assert_eq!(finish(&s, true, true, true), Finish::No, "still decoding");
        s.end_of_video();
        assert_eq!(finish(&s, false, true, true), Finish::No, "frames queued");
        assert_eq!(finish(&s, true, false, true), Finish::No, "last frame");
        assert_eq!(finish(&s, true, true, false), Finish::No, "audio tail");
        assert_eq!(finish(&s, true, true, true), Finish::End);
        // The next live pipeline continues the audio.
        assert_eq!(s.finish(true, true, false, true), Finish::Drain);
        assert_eq!(s.finish(true, false, false, true), Finish::No);
        s.end();
        assert!(s.ended() && !s.running());
        assert_eq!(finish(&s, true, true, true), Finish::No, "ends once");
    }

    #[test]
    fn a_pending_step_ends_without_waiting_for_the_clock() {
        let mut s = ready_paused();
        s.end_of_video();
        assert_eq!(s.finish(true, false, false, false), Finish::No);
        s.step();
        assert_eq!(s.finish(true, false, false, false), Finish::End);
    }

    #[test]
    fn ended_is_sticky_until_restart() {
        let mut s = ready_paused();
        s.end_of_video();
        s.end();
        s.end_of_video();
        assert!(s.ended());
        assert!(!s.step());
        assert_eq!(s.resume(true), Some(Resume::Rewind));
        assert_eq!(s.resume(false), None);
        s.restart();
        assert!(!s.ended());
        assert_eq!(s.stream, Stream::Decoding);
    }

    #[test]
    fn ended_wins_over_stepped_on_resume() {
        let mut s = ready_paused();
        s.step();
        s.stepped();
        s.end_of_video();
        s.end();
        assert_eq!(s.resume(true), Some(Resume::Rewind));
        assert_eq!(s.resume(false), None);
    }

    #[test]
    fn end_of_video_before_the_first_frame() {
        let mut s = State::default();
        s.end_of_video();
        assert_eq!(s.finish(true, true, true, false), Finish::End);
        s.end();
        assert!(!s.ready() && s.ended());
    }

    #[test]
    fn clock_scales_and_clamps() {
        let t0 = Instant::now();
        let mut c = Clock::new(t0);
        c.set(t0, 1_000_000);
        assert_eq!(c.monotonic(t0 + Duration::from_millis(500)), 1_500_000);
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(c.set_speed(t1, 2_000_000, 2.0), Some(2.0));
        assert_eq!(c.monotonic(t1 + Duration::from_millis(500)), 3_000_000);
        assert_eq!(c.set_speed(t1, 0, 2.00001), None);
        assert_eq!(c.set_speed(t1, 0, f64::NAN), None);
        assert_eq!(c.set_speed(t1, 0, 100.0), Some(4.0));
        assert_eq!(c.set_speed(t1, 0, 0.0), Some(0.25));
        c.set(t1, 0);
        assert_eq!(c.monotonic(t1), 0);
        // Wall time before the anchor never yields negative media time.
        assert_eq!(c.monotonic(t0), 0);
        // Extreme anchors saturate instead of overflowing.
        c.set(t0, i64::MAX);
        assert_eq!(c.monotonic(t1), i64::MAX);
    }

    #[test]
    fn rebase_keeps_position() {
        let t0 = Instant::now();
        let mut c = Clock::new(t0);
        c.set(t0, 42);
        let t1 = t0 + Duration::from_secs(3);
        c.rebase(t1);
        assert_eq!(c.position(), 42);
        assert_eq!(c.monotonic(t1), 42);
    }
}
