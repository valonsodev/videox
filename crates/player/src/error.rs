use crate::{Kind, VideoTrackId};
use std::{fmt, path::PathBuf};

/// Errors returned by [`Player`](crate::Player) and the [`thumbnail`](crate::thumbnail) APIs.
///
/// Media failures reported asynchronously during playback arrive as
/// [`Event::Error`](crate::Event::Error) instead.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The input could not be opened or probed.
    #[error("opening input")]
    Open(#[source] MediaError),
    /// The input has no video stream (or no stream matching the requested track).
    #[error("no video stream")]
    NoVideo,
    /// The operation needs random access, but the input cannot seek.
    #[error("input is not seekable")]
    NotSeekable,
    /// No track of this kind has this index.
    #[error("unknown {kind:?} track {index}")]
    UnknownTrack {
        /// The kind of track that was requested.
        kind: Kind,
        /// The stream index that was requested.
        index: u32,
    },
    /// A track of another kind was converted to a typed track ID.
    #[error("track {index} is a {found:?} track, expected {expected:?}")]
    TrackKind {
        /// Kind required by the typed ID.
        expected: Kind,
        /// Kind reported by the container.
        found: Kind,
        /// Stream index of the track.
        index: u32,
    },
    /// The chapter index is out of range.
    #[error("unknown chapter {0}")]
    UnknownChapter(usize),
    /// The track is not an adaptive streaming variant with a known bitrate.
    #[error("unknown variant {0}")]
    UnknownVariant(VideoTrackId),
    /// Output dimensions must be in `1..=16384`.
    #[error("invalid output dimensions {width}x{height}, each must be in 1..=16384")]
    InvalidSize {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },
    /// HTTP header names must be tokens and neither part may contain CR or LF.
    #[error("invalid HTTP header {0:?}")]
    InvalidHeader(String),
    /// The path cannot be passed to FFmpeg because it is not valid UTF-8.
    #[error("path is not valid UTF-8: {0:?}")]
    InvalidPath(PathBuf),
    /// A thumbnail request was cancelled before it completed.
    #[error("thumbnail request cancelled")]
    Cancelled,
    /// The thumbnail worker thread has exited.
    #[error("thumbnail worker stopped")]
    WorkerStopped,
    /// A worker thread could not be spawned.
    #[error("spawning worker thread")]
    Spawn(#[source] std::io::Error),
    /// Demuxing, decoding or rendering failed.
    #[error(transparent)]
    Media(MediaError),
}

impl Error {
    /// Convert an internal error chain, recovering typed errors raised inside it.
    pub(crate) fn from_internal(error: anyhow::Error) -> Self {
        match error.downcast::<Self>() {
            Ok(error) => error,
            Err(error) => Self::Media(MediaError(error)),
        }
    }

    pub(crate) fn open(error: anyhow::Error) -> Self {
        Self::Open(MediaError(error))
    }

    pub(crate) fn size(width: u32, height: u32) -> Result<(), Self> {
        wgpu_video_native::validate_size(width, height)
            .map_err(|_| Self::InvalidSize { width, height })
    }

    /// Whether this error is a cancelled thumbnail request.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

/// An opaque FFmpeg, GPU or I/O failure. Use `{:#}` or
/// [`source`](std::error::Error::source) to see the full cause chain.
pub struct MediaError(pub(crate) anyhow::Error);

impl MediaError {
    /// Whether FFmpeg rejected damaged media data, as opposed to a fatal failure.
    #[must_use]
    pub fn is_invalid_data(&self) -> bool {
        self.0
            .chain()
            .any(|e| e.is::<wgpu_video_native::InvalidData>())
    }
}

impl fmt::Debug for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            write!(f, "{:#}", self.0)
        } else {
            fmt::Display::fmt(&self.0, f)
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// A fatal failure reported by [`Event::Error`](crate::Event::Error).
///
/// The media error keeps the original cause, including FFmpeg invalid-data errors.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlaybackError {
    /// The worker could not configure or restart playback.
    #[error("starting playback: {0:#}")]
    Setup(#[source] MediaError),
    /// The demuxer failed while reading the source.
    #[error("input: {0:#}")]
    Input(#[source] MediaError),
    /// Video decoding or rendering failed after any available fallback.
    #[error("video: {0:#}")]
    Video(#[source] MediaError),
    /// The demux worker exited before accepting a command.
    #[error("demux worker stopped")]
    WorkerStopped,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_error_preserves_context_and_cause() {
        let cause = anyhow::Error::new(wgpu_video_native::InvalidData).context("frame 7");
        let failure = PlaybackError::Video(MediaError(cause));
        assert_eq!(failure.to_string(), "video: frame 7: invalid media data");
        let PlaybackError::Video(error) = failure else {
            unreachable!()
        };
        assert!(error.is_invalid_data());
    }
}
