//! Media types and playback policies shared by the `videox` crates. Nothing here
//! performs I/O or touches FFmpeg, a GPU or an audio device.
//!
//! - [`Timestamp`] and [`SubtitleDelay`] are signed media times.
//! - [`MediaInfo`] describes a source, with one track type per kind.
//! - [`Predictor`] and [`frame_due`] match frames to display refreshes.
//! - [`Adaptive`] picks a streaming [`Variant`] from measured throughput.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod adaptive;
mod media;
mod time;
mod timing;

pub use adaptive::Adaptive;
pub use media::{
    AudioFormat, AudioTrack, AudioTrackId, Chapter, MediaInfo, Selection, SourceColor,
    SubtitleFormat, SubtitleTrack, SubtitleTrackId, Track, TrackKind, Variant, VideoFormat,
    VideoTrack, VideoTrackId,
};
pub use time::{SubtitleDelay, Timestamp};
pub use timing::{Feedback, Predictor, PresentationTiming, delta, frame_due};
