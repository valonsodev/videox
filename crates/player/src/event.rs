//! What the player reports back to its host.

use crate::PlaybackError;
use std::collections::VecDeque;
use videox_core::VideoTrackId;
use videox_native::{DecodePath, DecoderKind, RenderCost};

/// Asynchronous notifications. Drain with [`Player::event`](crate::Player::event)
/// after each poll.
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// A recoverable problem, such as a skipped corrupt packet.
    Warning(String),
    /// Playback stopped because of a fatal failure. The failed pipeline stays
    /// paused, and [`Player::play`](crate::Player::play) and
    /// [`Player::step_forward`](crate::Player::step_forward) do nothing until a
    /// new pipeline starts, such as after a seek or reopening the player.
    Error(PlaybackError),
    /// The last frame was presented and all audio played.
    Ended,
    /// The decode path changed.
    DecodePath(DecodePath),
    /// The selected adaptive variant changed.
    QualityChanged(VideoTrackId),
}

/// Cumulative playback counters, reset when the player is created.
#[derive(Default, Debug, Clone)]
#[non_exhaustive]
pub struct PlaybackStats {
    /// Decoder used for the latest frame.
    pub decoder: Option<DecoderKind>,
    /// Decode path of the latest frame.
    pub path: Option<DecodePath>,
    /// Whether the last poll used an audio device clock.
    pub audio_clock: bool,
    /// Number of delivered frames selected while the audio clock was valid.
    pub audio_clock_frames: u64,
    /// Frames returned by [`Player::prepare_frame`](crate::Player::prepare_frame).
    pub frames: u64,
    /// Frames decoded but never presented.
    pub dropped: u64,
    /// Subset of dropped frames skipped before color conversion and composition.
    pub skipped_before_render: u64,
    /// Frames converted and waiting for presentation.
    pub queued: usize,
    /// Total cost of rendering the delivered frames.
    pub cost: RenderCost,
    /// Number of [`Player::report_presented`](crate::Player::report_presented)
    /// calls matched to a frame.
    pub feedback_count: u64,
    /// Latest refresh prediction error in microseconds.
    pub prediction_error_us: Option<i64>,
    /// Latest media time skew at presentation in microseconds.
    pub media_skew_us: Option<i64>,
}

/// Events waiting for the host, bounded in case it never reads them.
#[derive(Default)]
pub(crate) struct EventQueue(VecDeque<Event>);

impl EventQueue {
    const CAPACITY: usize = 256;

    pub fn push(&mut self, event: Event) {
        if self.0.len() >= Self::CAPACITY {
            // Prefer to retain terminal events when a host falls behind.
            let expendable = |e: &Event| !matches!(e, Event::Error(_) | Event::Ended);
            let index = self.0.iter().position(expendable).unwrap_or(0);
            self.0.remove(index);
        }
        self.0.push_back(event);
    }
    pub fn warn(&mut self, message: impl Into<String>) {
        self.push(Event::Warning(message.into()));
    }
    pub fn pop(&mut self) -> Option<Event> {
        self.0.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_queue_keeps_terminal_events() {
        let mut queue = EventQueue::default();
        queue.push(Event::Ended);
        for i in 0..1_000 {
            queue.warn(i.to_string());
        }
        assert_eq!(queue.0.len(), EventQueue::CAPACITY);
        assert!(matches!(queue.pop(), Some(Event::Ended)));
        assert!(matches!(queue.pop(), Some(Event::Warning(w)) if w == "745"));
    }
}
