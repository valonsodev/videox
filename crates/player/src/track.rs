//! Typed track identifiers and discovery helpers for [`MediaInfo`].

use crate::{Error, Kind, MediaInfo, Track};
use std::fmt;

mod sealed {
    pub trait Sealed {}
}

/// A stream index tagged with the kind of track it refers to.
///
/// Implemented by [`VideoTrackId`], [`AudioTrackId`] and [`SubtitleTrackId`].
/// IDs are only meaningful for the source they were discovered in.
pub trait TrackId: sealed::Sealed + Copy + Eq + std::hash::Hash + fmt::Debug {
    /// The container stream kind this ID selects.
    const KIND: Kind;
    /// Wrap a container stream index. Unknown indices are rejected when used.
    #[must_use]
    fn from_index(index: u32) -> Self;
    /// The container stream index.
    #[must_use]
    fn index(self) -> u32;
}

macro_rules! track_id {
    ($(#[$doc:meta])* $name:ident, $kind:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(u32);

        impl $name {
            /// Wrap a container stream index. Unknown indices are rejected when used.
            #[must_use]
            pub const fn from_index(index: u32) -> Self {
                Self(index)
            }
            /// The container stream index, as in [`Track::id`].
            #[must_use]
            pub const fn index(self) -> u32 {
                self.0
            }
            // Native stream indices are i32. Out-of-range IDs fail lookups.
            pub(crate) fn raw(self) -> i32 {
                i32::try_from(self.0).unwrap_or(i32::MAX)
            }
            #[allow(dead_code, reason = "not every kind is read back from native IDs")]
            pub(crate) fn from_raw(index: i32) -> Option<Self> {
                u32::try_from(index).ok().map(Self)
            }
        }
        impl sealed::Sealed for $name {}
        impl TrackId for $name {
            const KIND: Kind = Kind::$kind;
            fn from_index(index: u32) -> Self {
                Self(index)
            }
            fn index(self) -> u32 {
                self.0
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self.0)
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }
        impl From<$name> for u32 {
            fn from(id: $name) -> u32 {
                id.0
            }
        }
        impl TryFrom<&Track> for $name {
            type Error = Error;
            /// Fails with [`Error::TrackKind`] for a track of another kind.
            fn try_from(track: &Track) -> Result<Self, Error> {
                let index = u32::try_from(track.id).map_err(|_| Error::UnknownTrack {
                    kind: track.kind,
                    index: u32::MAX,
                })?;
                if track.kind != Kind::$kind {
                    return Err(Error::TrackKind {
                        expected: Kind::$kind,
                        found: track.kind,
                        index,
                    });
                }
                Ok(Self(index))
            }
        }
    };
}

track_id!(
    /// A video stream. Also identifies adaptive streaming variants.
    VideoTrackId,
    Video
);
track_id!(
    /// An audio stream.
    AudioTrackId,
    Audio
);
track_id!(
    /// An embedded subtitle stream.
    SubtitleTrackId,
    Subtitle
);

/// Typed track discovery for [`MediaInfo`], as returned by
/// [`Player::info`](crate::Player::info) and
/// [`ThumbnailDecoder::open`](crate::thumbnail::ThumbnailDecoder::open).
///
/// ```no_run
/// use wgpu_video::{MediaInfoExt, Player};
///
/// let mut player = Player::open("movie.mkv")?;
/// let english = player
///     .info()
///     .audio_tracks()
///     .find(|(_, track)| track.language == "eng")
///     .map(|(id, _)| id);
/// player.select_audio(english)?;
/// # Ok::<(), wgpu_video::Error>(())
/// ```
pub trait MediaInfoExt {
    /// Tracks of one kind in container order.
    fn tracks_of<T: TrackId>(&self) -> impl Iterator<Item = (T, &Track)>;
    /// Look up the metadata for a typed ID.
    #[must_use]
    fn track<T: TrackId>(&self, id: T) -> Option<&Track>;
    /// Video tracks in container order.
    fn video_tracks(&self) -> impl Iterator<Item = (VideoTrackId, &Track)> {
        self.tracks_of()
    }
    /// Audio tracks in container order.
    fn audio_tracks(&self) -> impl Iterator<Item = (AudioTrackId, &Track)> {
        self.tracks_of()
    }
    /// Embedded subtitle tracks in container order.
    fn subtitle_tracks(&self) -> impl Iterator<Item = (SubtitleTrackId, &Track)> {
        self.tracks_of()
    }
    /// The first track of a kind, as chosen by default when opening a player.
    #[must_use]
    fn first_of<T: TrackId>(&self) -> Option<T> {
        self.tracks_of().next().map(|(id, _)| id)
    }
}

impl MediaInfoExt for MediaInfo {
    fn tracks_of<T: TrackId>(&self) -> impl Iterator<Item = (T, &Track)> {
        self.tracks.iter().filter_map(|t| {
            let index = u32::try_from(t.id).ok()?;
            (t.kind == T::KIND).then(|| (T::from_index(index), t))
        })
    }
    fn track<T: TrackId>(&self, id: T) -> Option<&Track> {
        self.tracks
            .iter()
            .find(|t| t.kind == T::KIND && u32::try_from(t.id).ok() == Some(id.index()))
    }
}

/// The streams decoded by a [`Player`](crate::Player). `None` disables a track.
///
/// ```
/// # use wgpu_video::{Selection, VideoTrackId};
/// let selection = Selection::new(VideoTrackId::from_index(0));
/// assert_eq!(selection.audio, None);
/// let muted = Selection { subtitle: None, ..selection };
/// # let _ = muted;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    /// The decoded video stream. Video cannot be disabled.
    pub video: VideoTrackId,
    /// The audio stream, or `None` for silent playback.
    pub audio: Option<AudioTrackId>,
    /// The embedded subtitle stream, or `None` for no embedded subtitles.
    pub subtitle: Option<SubtitleTrackId>,
}

impl Selection {
    /// Video only, with audio and subtitles disabled.
    #[must_use]
    pub const fn new(video: VideoTrackId) -> Self {
        Self {
            video,
            audio: None,
            subtitle: None,
        }
    }
    /// Replace the audio stream.
    #[must_use]
    pub const fn with_audio(self, audio: Option<AudioTrackId>) -> Self {
        Self { audio, ..self }
    }
    /// Replace the embedded subtitle stream.
    #[must_use]
    pub const fn with_subtitle(self, subtitle: Option<SubtitleTrackId>) -> Self {
        Self { subtitle, ..self }
    }

    pub(crate) fn validate(&self, info: &MediaInfo) -> Result<(), Error> {
        fn check<T: TrackId>(info: &MediaInfo, id: Option<T>) -> Result<(), Error> {
            match id {
                Some(id) if info.track(id).is_none() => Err(Error::UnknownTrack {
                    kind: T::KIND,
                    index: id.index(),
                }),
                _ => Ok(()),
            }
        }
        check(info, Some(self.video))?;
        check(info, self.audio)?;
        check(info, self.subtitle)
    }

    pub(crate) fn raw(self) -> crate::Tracks {
        crate::Tracks {
            video: self.video.raw(),
            audio: self.audio.map_or(-1, AudioTrackId::raw),
            subtitle: self.subtitle.map_or(-1, SubtitleTrackId::raw),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: i32, kind: Kind) -> Track {
        Track {
            id,
            kind,
            width: 0,
            height: 0,
            sar_num: 0,
            sar_den: 0,
            rotation: 0,
            depth: 0,
            primaries: 0,
            transfer: 0,
            matrix: 0,
            range: 0,
            start: 0,
            duration: 0,
            bitrate: 0,
            codec: String::new(),
            language: String::new(),
            title: String::new(),
        }
    }

    #[test]
    fn discovery_and_conversion() {
        let info = MediaInfo {
            title: String::new(),
            format: String::new(),
            duration: None,
            seekable: true,
            tracks: vec![
                track(0, Kind::Video),
                track(1, Kind::Audio),
                track(2, Kind::Subtitle),
                track(3, Kind::Audio),
            ],
            chapters: vec![],
        };
        let audio: Vec<_> = info.audio_tracks().map(|(id, _)| id).collect();
        assert_eq!(
            audio,
            [AudioTrackId::from_index(1), AudioTrackId::from_index(3)]
        );
        assert_eq!(info.first_of(), Some(VideoTrackId::from_index(0)));
        assert_eq!(info.first_of::<SubtitleTrackId>().unwrap().index(), 2);
        assert!(info.track(VideoTrackId::from_index(1)).is_none());
        assert!(matches!(
            AudioTrackId::try_from(&info.tracks[0]),
            Err(Error::TrackKind {
                expected: Kind::Audio,
                found: Kind::Video,
                index: 0
            })
        ));
        assert_eq!(
            VideoTrackId::try_from(&info.tracks[0]).unwrap(),
            VideoTrackId::from_index(0)
        );
        let selection = Selection::new(VideoTrackId::from_index(0))
            .with_audio(Some(AudioTrackId::from_index(3)));
        assert!(selection.validate(&info).is_ok());
        assert_eq!(selection.raw().audio, 3);
        assert_eq!(selection.raw().subtitle, -1);
        assert!(matches!(
            selection
                .with_subtitle(Some(SubtitleTrackId::from_index(1)))
                .validate(&info),
            Err(Error::UnknownTrack {
                kind: Kind::Subtitle,
                index: 1
            })
        ));
        assert_eq!(VideoTrackId::from_index(u32::MAX).raw(), i32::MAX);
        assert_eq!(
            format!("{:?}", AudioTrackId::from_index(7)),
            "AudioTrackId(7)"
        );
    }
}
